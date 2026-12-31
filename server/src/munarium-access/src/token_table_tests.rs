// SPDX-License-Identifier: Apache-2.0
//! One table of capability tokens and the answer [`verify`] gives for each.
//! The tokens are assembled and signed here with `ring`, not with the token
//! library, so the table holds across library versions and can contain
//! headers and claims the library would not write.

use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::hmac;
use serde_json::{json, Value};

const SECRET: &[u8] = b"unit-test-secret-at-least-32-bytes!!";
const HEADER: &str = r#"{"typ":"JWT","alg":"HS256"}"#;

const ACCEPTED: &str = "accepted";
const INVALID: &str = "invalid";
const EXPIRED: &str = "expired";

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn signed(digest: hmac::Algorithm, secret: &[u8], header: &str, payload: &str) -> String {
    let message = format!("{}.{}", b64(header), b64(payload));
    let signature = hmac::sign(&hmac::Key::new(digest, secret), message.as_bytes());
    format!("{message}.{}", b64(signature))
}

fn claims(extra: Value) -> Value {
    let mut claims = json!({
        "sub":"user-1", "ten":"tenant-a", "lvl":2, "cmp":["eng"], "scopes":["query"],
        "jti":"tok-1", "iat":now(), "exp":now() + 600
    });
    let Value::Object(extra) = extra else {
        panic!("an object")
    };
    claims.as_object_mut().unwrap().extend(extra);
    claims
}

#[test]
fn capability_tokens() {
    let c = |extra: Value| {
        signed(
            hmac::HMAC_SHA256,
            SECRET,
            HEADER,
            &claims(extra).to_string(),
        )
    };
    let h = |header: &str| {
        signed(
            hmac::HMAC_SHA256,
            SECRET,
            header,
            &claims(json!({})).to_string(),
        )
    };
    let gone = |name: &str| {
        let mut claims = claims(json!({}));
        claims.as_object_mut().unwrap().remove(name);
        signed(hmac::HMAC_SHA256, SECRET, HEADER, &claims.to_string())
    };
    let payload = claims(json!({})).to_string();
    let valid = c(json!({}));
    let (message, signature) = valid.rsplit_once('.').unwrap();

    let rows = vec![
        ("HS256", valid.clone(), ACCEPTED),
        (
            "another secret",
            signed(
                hmac::HMAC_SHA256,
                b"another secret of 32 bytes or more",
                HEADER,
                &payload,
            ),
            INVALID,
        ),
        (
            "HS384, same secret",
            signed(hmac::HMAC_SHA384, SECRET, r#"{"alg":"HS384"}"#, &payload),
            INVALID,
        ),
        (
            "HS512, same secret",
            signed(hmac::HMAC_SHA512, SECRET, r#"{"alg":"HS512"}"#, &payload),
            INVALID,
        ),
        (
            "alg none, no signature",
            format!("{}.{}.", b64(r#"{"alg":"none"}"#), b64(&payload)),
            INVALID,
        ),
        ("alg none, signed", h(r#"{"alg":"none"}"#), INVALID),
        ("RS256 header", h(r#"{"alg":"RS256"}"#), INVALID),
        ("EdDSA header", h(r#"{"alg":"EdDSA"}"#), INVALID),
        ("alg missing", h(r#"{"typ":"JWT"}"#), INVALID),
        ("header without typ", h(r#"{"alg":"HS256"}"#), ACCEPTED),
        (
            "private header member, string",
            h(r#"{"alg":"HS256","example":"text"}"#),
            ACCEPTED,
        ),
        (
            "private header member, number",
            h(r#"{"alg":"HS256","example":1}"#),
            ACCEPTED,
        ),
        (
            "private header member, object",
            h(r#"{"alg":"HS256","example":{"a":1}}"#),
            ACCEPTED,
        ),
        ("kid number", h(r#"{"alg":"HS256","kid":1}"#), INVALID),
        ("signature empty", format!("{message}."), INVALID),
        (
            "signature shortened",
            format!("{message}.{}", &signature[..20]),
            INVALID,
        ),
        ("signature padded", format!("{valid}="), INVALID),
        (
            "payload changed after signing",
            {
                let (head, _) = message.split_once('.').unwrap();
                format!(
                    "{head}.{}.{signature}",
                    b64(claims(json!({"lvl":99})).to_string())
                )
            },
            INVALID,
        ),
        ("two parts", message.to_owned(), INVALID),
        ("empty", String::new(), INVALID),
        ("exp 10 s ago", c(json!({"exp":now() - 10})), ACCEPTED),
        ("exp 60 s ago", c(json!({"exp":now() - 60})), EXPIRED),
        ("exp missing", gone("exp"), INVALID),
        ("exp null", c(json!({"exp":null})), INVALID),
        (
            "exp string",
            c(json!({"exp":(now() + 600).to_string()})),
            INVALID,
        ),
        (
            "exp with a fraction",
            c(json!({"exp":now() as f64 + 600.5})),
            INVALID,
        ),
        ("exp negative", c(json!({"exp":-1})), INVALID),
        // Server never writes `nbf`; a capability token is valid from issue.
        ("nbf in the future", c(json!({"nbf":now() + 900})), ACCEPTED),
        ("nbf string", c(json!({"nbf":"later"})), ACCEPTED),
        // This verifier names no audience, so a token for one is not for it.
        ("aud present", c(json!({"aud":"munarium"})), INVALID),
        ("aud empty array", c(json!({"aud":[]})), INVALID),
        (
            "iss present",
            c(json!({"iss":"https://issuer.example.test"})),
            ACCEPTED,
        ),
        ("sub missing", gone("sub"), INVALID),
        ("lvl string", c(json!({"lvl":"2"})), INVALID),
        ("jti missing", gone("jti"), INVALID),
        ("iat missing", gone("iat"), INVALID),
    ];
    let mut different = Vec::new();
    for (name, token, expected) in rows {
        let observed = match verify(SECRET, &token) {
            Ok(_) => ACCEPTED,
            Err(AccessError::Expired) => EXPIRED,
            Err(AccessError::Invalid(_)) => INVALID,
        };
        println!("TABLE|server capability|{name}|{observed}");
        if observed != expected {
            different.push(format!("{name}: expected {expected}, observed {observed}"));
        }
    }
    assert!(different.is_empty(), "\n{}", different.join("\n"));
}

/// A refusal says what kind of thing was wrong, and never quotes the token.
#[test]
fn a_refusal_does_not_quote_the_token() {
    const MARK: &str = "quoted-value";
    for (header, extra) in [
        (HEADER, json!({"scopes":MARK})),
        (HEADER, json!({"lvl":MARK})),
        (r#"{"alg":"quoted-value"}"#, json!({})),
        (r#"{"alg":"HS256","typ":{"quoted-value":1}}"#, json!({})),
    ] {
        let payload = claims(extra).to_string();
        let token = signed(hmac::HMAC_SHA256, SECRET, header, &payload);
        let error = verify(SECRET, &token).unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(MARK), "{text}");
        }
    }
}
