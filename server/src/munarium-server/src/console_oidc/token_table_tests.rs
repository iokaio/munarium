// SPDX-License-Identifier: Apache-2.0
//! One table of forwarded ID tokens and the answer the verifier gives for
//! each. The tokens are assembled and signed here with `ring`, not with the
//! token library, so the table holds across library versions and can contain
//! headers and claims the library would not write.

use super::tests::serve_keys;
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::signature::{
    EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING,
    ECDSA_P384_SHA384_FIXED_SIGNING,
};
use serde_json::{json, Value};

const ISSUER: &str = "https://issuer.example.test";
const AUDIENCE: &str = "console-test";

const ACCEPTED: &str = "accepted";
const INVALID: &str = "token_invalid";
const EXPIRED: &str = "token_expired";
const UNKNOWN_KEY: &str = "unknown_key";
const UNAVAILABLE: &str = "issuer_keys_unavailable";

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The issuer's signing keys. The RSA keys have no private half here: their
/// tokens are the fixed vectors in [`rsa_token`].
struct Keys {
    ed: Ed25519KeyPair,
    p256: EcdsaKeyPair,
    p384: EcdsaKeyPair,
}

impl Keys {
    fn new() -> Self {
        let rng = ring::rand::SystemRandom::new();
        let ed = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let ec = |alg| {
            let der = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
            EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap()
        };
        Self {
            ed: Ed25519KeyPair::from_pkcs8(ed.as_ref()).unwrap(),
            p256: ec(&ECDSA_P256_SHA256_FIXED_SIGNING),
            p384: ec(&ECDSA_P384_SHA384_FIXED_SIGNING),
        }
    }

    fn ed_jwk(&self, kid: &str, extra: Value) -> Value {
        let x = b64(self.ed.public_key().as_ref());
        merge(json!({"kty":"OKP","crv":"Ed25519","x":x,"kid":kid}), extra)
    }

    fn ec_jwk(&self, kid: &str) -> Value {
        let (key, crv, half) = match kid {
            "p384" => (&self.p384, "P-384", 48),
            _ => (&self.p256, "P-256", 32),
        };
        let point = &key.public_key().as_ref()[1..];
        json!({"kty":"EC","crv":crv,"x":b64(&point[..half]),"y":b64(&point[half..]),"kid":kid})
    }

    fn key_set(&self) -> Vec<Value> {
        vec![
            self.ed_jwk("ed", json!({"alg":"EdDSA","use":"sig"})),
            self.ed_jwk("ed-enc", json!({"use":"enc"})),
            self.ed_jwk("ed-sign-only", json!({"key_ops":["sign"]})),
            self.ed_jwk("ed-declared-es256", json!({"alg":"ES256"})),
            self.ed_jwk("twice", json!({})),
            self.ed_jwk("twice", json!({})),
            self.ec_jwk("p256"),
            self.ec_jwk("p384"),
            json!({"kty":"RSA","n":RSA_2048_N,"e":"AQAB","kid":"rsa","use":"sig"}),
            json!({"kty":"RSA","n":RSA_1024_N,"e":"AQAB","kid":"rsa-1024"}),
        ]
    }

    fn sign(&self, message: &str, kid: &str) -> Vec<u8> {
        let rng = ring::rand::SystemRandom::new();
        match kid {
            "p256" => self
                .p256
                .sign(&rng, message.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec(),
            "p384" => self
                .p384
                .sign(&rng, message.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec(),
            _ => self.ed.sign(message.as_bytes()).as_ref().to_vec(),
        }
    }

    /// Any header and payload text, signed by the key named `signer`.
    fn raw(&self, header: &str, payload: &str, signer: &str) -> String {
        let message = format!("{}.{}", b64(header), b64(payload));
        let signature = b64(self.sign(&message, signer));
        format!("{message}.{signature}")
    }

    fn token(&self, header: Value, claims: Value) -> String {
        self.raw(&header.to_string(), &claims.to_string(), "ed")
    }

    /// The ordinary Ed25519 token with other claims.
    fn claims(&self, claims: Value) -> String {
        self.token(json!({"alg":"EdDSA","kid":"ed"}), claims)
    }

    /// The ordinary claims with another header.
    fn header(&self, header: Value) -> String {
        self.token(header, claims(json!({})))
    }
}

fn merge(mut base: Value, extra: Value) -> Value {
    let Value::Object(extra) = extra else {
        panic!("an object")
    };
    base.as_object_mut().unwrap().extend(extra);
    base
}

fn claims(extra: Value) -> Value {
    merge(
        json!({
            "iss":ISSUER, "aud":AUDIENCE, "sub":"alice",
            "iat":now(), "nbf":now() - 5, "exp":now() + 600
        }),
        extra,
    )
}

fn without(name: &str) -> Value {
    let mut claims = claims(json!({}));
    claims.as_object_mut().unwrap().remove(name);
    claims
}

fn rsa_token(alg: &str, kid: &str, signature: &str) -> String {
    let header = format!(r#"{{"alg":"{alg}","kid":"{kid}"}}"#);
    let payload = r#"{"iss":"https://issuer.example.test","aud":"console-test","sub":"alice","iat":1767225600,"nbf":1767225600,"exp":4102444800}"#;
    format!("{}.{}.{signature}", b64(header), b64(payload))
}

fn verifier(url: String) -> Verifier {
    Verifier::new(
        ISSUER.into(),
        AUDIENCE.into(),
        Some(url),
        &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
    )
    .unwrap()
}

/// Prints every row, then fails with all rows whose answer differs.
async fn check(table: &str, verifier: &Verifier, rows: Vec<(&str, String, &str)>) {
    let mut different = Vec::new();
    for (name, token, expected) in rows {
        let observed = match verifier.verify(&token).await {
            Ok(_) => ACCEPTED,
            Err(refusal) => refusal.code(),
        };
        println!("TABLE|{table}|{name}|{observed}");
        if observed != expected {
            different.push(format!("{name}: expected {expected}, observed {observed}"));
        }
    }
    assert!(different.is_empty(), "\n{}", different.join("\n"));
}

#[tokio::test]
async fn algorithms_keys_and_headers() {
    let keys = Keys::new();
    let (url, _server) = serve_keys(json!({"keys":keys.key_set()})).await;
    let v = verifier(url);
    let payload = claims(json!({})).to_string();
    let ed = |extra: Value| keys.header(merge(json!({"alg":"EdDSA","kid":"ed"}), extra));
    let hmac = |alg: &str, digest, secret: &[u8]| {
        let message = format!(r#"{{"alg":"{alg}","kid":"ed"}}"#);
        let message = format!("{}.{}", b64(message), b64(&payload));
        let key = ring::hmac::Key::new(digest, secret);
        format!(
            "{message}.{}",
            b64(ring::hmac::sign(&key, message.as_bytes()))
        )
    };
    let public_key = keys.ed.public_key().as_ref().to_vec();
    let valid = ed(json!({}));
    let (message, signature) = valid.rsplit_once('.').unwrap();
    let (head, _) = message.split_once('.').unwrap();
    let mut changed_signature = keys.sign(message, "ed");
    changed_signature[10] ^= 1;

    let rows = vec![
        ("EdDSA", valid.clone(), ACCEPTED),
        (
            "ES256",
            keys.raw(r#"{"alg":"ES256","kid":"p256"}"#, &payload, "p256"),
            ACCEPTED,
        ),
        (
            "ES384",
            keys.raw(r#"{"alg":"ES384","kid":"p384"}"#, &payload, "p384"),
            ACCEPTED,
        ),
        ("RS256", rsa_token("RS256", "rsa", RS256), ACCEPTED),
        ("RS384", rsa_token("RS384", "rsa", RS384), ACCEPTED),
        ("RS512", rsa_token("RS512", "rsa", RS512), ACCEPTED),
        ("PS256", rsa_token("PS256", "rsa", PS256), ACCEPTED),
        ("PS384", rsa_token("PS384", "rsa", PS384), ACCEPTED),
        ("PS512", rsa_token("PS512", "rsa", PS512), ACCEPTED),
        (
            "RS256 signature under a PS256 header",
            rsa_token("PS256", "rsa", RS256),
            INVALID,
        ),
        (
            "RS256 with a 1024-bit key",
            rsa_token("RS256", "rsa-1024", RS256_1024),
            INVALID,
        ),
        (
            "alg none, no signature",
            format!("{}.{}.", b64(r#"{"alg":"none","kid":"ed"}"#), b64(&payload)),
            INVALID,
        ),
        (
            "alg none, signed",
            keys.header(json!({"alg":"none","kid":"ed"})),
            INVALID,
        ),
        (
            "HS256 keyed with the public key",
            hmac("HS256", ring::hmac::HMAC_SHA256, &public_key),
            INVALID,
        ),
        (
            "HS512 keyed with the public key",
            hmac("HS512", ring::hmac::HMAC_SHA512, &public_key),
            INVALID,
        ),
        ("alg missing", keys.header(json!({"kid":"ed"})), INVALID),
        ("alg null", ed(json!({"alg":null})), INVALID),
        ("alg in another case", ed(json!({"alg":"eddsa"})), INVALID),
        (
            "alg the library does not know",
            ed(json!({"alg":"ES512"})),
            INVALID,
        ),
        (
            "ES256 header, Ed25519 key",
            keys.header(json!({"alg":"ES256","kid":"ed-enc"})),
            INVALID,
        ),
        (
            "RS256 header, P-256 key",
            keys.header(json!({"alg":"RS256","kid":"p256"})),
            INVALID,
        ),
        (
            "ES256 header, P-384 key",
            keys.raw(r#"{"alg":"ES256","kid":"p384"}"#, &payload, "p256"),
            INVALID,
        ),
        (
            "EdDSA header, RSA key",
            keys.header(json!({"alg":"EdDSA","kid":"rsa"})),
            INVALID,
        ),
        (
            "ES256 signed by another key",
            keys.raw(r#"{"alg":"ES256","kid":"p256"}"#, &payload, "ed"),
            INVALID,
        ),
        (
            "key published for encryption",
            ed(json!({"kid":"ed-enc"})),
            INVALID,
        ),
        (
            "key without the verify operation",
            ed(json!({"kid":"ed-sign-only"})),
            INVALID,
        ),
        (
            "key that declares another algorithm",
            ed(json!({"kid":"ed-declared-es256"})),
            INVALID,
        ),
        ("two keys with one id", ed(json!({"kid":"twice"})), INVALID),
        ("kid missing", keys.header(json!({"alg":"EdDSA"})), INVALID),
        ("kid empty", ed(json!({"kid":""})), INVALID),
        ("kid number", ed(json!({"kid":7})), INVALID),
        ("kid unknown", ed(json!({"kid":"other"})), UNKNOWN_KEY),
        ("typ JWT", ed(json!({"typ":"JWT"})), ACCEPTED),
        ("typ number", ed(json!({"typ":7})), INVALID),
        ("x5c string", ed(json!({"x5c":"certificate"})), INVALID),
        ("jwk not a key", ed(json!({"jwk":{"kty":"none"}})), INVALID),
        (
            "private header member, string",
            ed(json!({"example":"text"})),
            ACCEPTED,
        ),
        (
            "private header member, number",
            ed(json!({"example":7})),
            ACCEPTED,
        ),
        (
            "private header member, object",
            ed(json!({"example":{"a":[1]}})),
            ACCEPTED,
        ),
        (
            "private header member, null",
            ed(json!({"example":null})),
            ACCEPTED,
        ),
        (
            "private header member, boolean",
            ed(json!({"example":true})),
            ACCEPTED,
        ),
        (
            "nonce header member, number",
            ed(json!({"nonce":7})),
            ACCEPTED,
        ),
        ("url header member, number", ed(json!({"url":7})), ACCEPTED),
        ("enc header member, number", ed(json!({"enc":7})), ACCEPTED),
        (
            "alg twice",
            keys.raw(
                r#"{"alg":"EdDSA","alg":"EdDSA","kid":"ed"}"#,
                &payload,
                "ed",
            ),
            INVALID,
        ),
        (
            "kid twice",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed","kid":"ed"}"#, &payload, "ed"),
            INVALID,
        ),
        (
            "header not JSON",
            keys.raw("EdDSA", &payload, "ed"),
            INVALID,
        ),
        (
            "payload not JSON",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed"}"#, "alice", "ed"),
            INVALID,
        ),
        (
            "payload an array",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed"}"#, "[]", "ed"),
            INVALID,
        ),
        (
            "payload changed after signing",
            format!(
                "{head}.{}.{signature}",
                b64(claims(json!({"sub":"bob"})).to_string())
            ),
            INVALID,
        ),
        (
            "signature changed",
            format!("{message}.{}", b64(changed_signature)),
            INVALID,
        ),
        ("signature empty", format!("{message}."), INVALID),
        ("signature padded", format!("{valid}=="), INVALID),
        ("signature not base64url", format!("{message}.*"), INVALID),
        ("two parts", message.to_owned(), INVALID),
        ("four parts", format!("{valid}.{signature}"), INVALID),
        ("trailing space", format!("{valid} "), INVALID),
        ("empty", String::new(), INVALID),
    ];
    check("server console", &v, rows).await;
}

#[tokio::test]
async fn registered_claims() {
    let keys = Keys::new();
    let (url, _server) = serve_keys(json!({"keys":keys.key_set()})).await;
    let v = verifier(url);
    let c = |extra: Value| keys.claims(claims(extra));
    let gone = |name: &str| keys.claims(without(name));
    let twice = |name: &str, value: String| {
        let payload = claims(json!({})).to_string();
        let payload = format!(r#"{{"{name}":{value},{}"#, &payload[1..]);
        keys.raw(r#"{"alg":"EdDSA","kid":"ed"}"#, &payload, "ed")
    };
    let rows = vec![
        ("exp 30 s ago", c(json!({"exp":now() - 30})), ACCEPTED),
        ("exp 120 s ago", c(json!({"exp":now() - 120})), EXPIRED),
        ("exp 0", c(json!({"exp":0})), EXPIRED),
        (
            "exp future with a fraction",
            c(json!({"exp":now() as f64 + 600.5})),
            ACCEPTED,
        ),
        (
            "exp past with a fraction",
            c(json!({"exp":now() as f64 - 600.5})),
            EXPIRED,
        ),
        ("exp missing", gone("exp"), INVALID),
        ("exp null", c(json!({"exp":null})), INVALID),
        (
            "exp string",
            c(json!({"exp":(now() + 600).to_string()})),
            INVALID,
        ),
        ("exp negative", c(json!({"exp":-1})), INVALID),
        ("exp boolean", c(json!({"exp":true})), INVALID),
        ("exp array", c(json!({"exp":[now() + 600]})), INVALID),
        ("exp object", c(json!({"exp":{"at":now() + 600}})), INVALID),
        ("exp above 64 bits", c(json!({"exp":1e30})), INVALID),
        (
            "exp twice",
            twice("exp", (now() + 600).to_string()),
            INVALID,
        ),
        ("nbf missing", gone("nbf"), ACCEPTED),
        ("nbf 0", c(json!({"nbf":0})), ACCEPTED),
        ("nbf in 30 s", c(json!({"nbf":now() + 30})), ACCEPTED),
        ("nbf in 120 s", c(json!({"nbf":now() + 120})), INVALID),
        (
            "nbf past with a fraction",
            c(json!({"nbf":now() as f64 - 5.5})),
            INVALID,
        ),
        ("nbf null", c(json!({"nbf":null})), INVALID),
        (
            "nbf string",
            c(json!({"nbf":(now() - 5).to_string()})),
            INVALID,
        ),
        (
            "nbf future string",
            c(json!({"nbf":(now() + 900).to_string()})),
            INVALID,
        ),
        ("nbf negative", c(json!({"nbf":-1})), INVALID),
        ("nbf boolean", c(json!({"nbf":false})), INVALID),
        ("nbf array", c(json!({"nbf":[now() + 900]})), INVALID),
        ("nbf object", c(json!({"nbf":{}})), INVALID),
        ("nbf above 64 bits", c(json!({"nbf":1e30})), INVALID),
        ("nbf twice", twice("nbf", "0".into()), INVALID),
        ("iss missing", gone("iss"), INVALID),
        ("iss null", c(json!({"iss":null})), INVALID),
        ("iss number", c(json!({"iss":7})), INVALID),
        (
            "iss another issuer",
            c(json!({"iss":"https://other.example.test"})),
            INVALID,
        ),
        (
            "iss with a trailing slash",
            c(json!({"iss":format!("{ISSUER}/")})),
            INVALID,
        ),
        (
            "iss in another case",
            c(json!({"iss":ISSUER.to_uppercase()})),
            INVALID,
        ),
        (
            "iss array with the issuer",
            c(json!({"iss":[ISSUER]})),
            INVALID,
        ),
        ("aud missing", gone("aud"), INVALID),
        ("aud null", c(json!({"aud":null})), INVALID),
        ("aud number", c(json!({"aud":7})), INVALID),
        ("aud another client", c(json!({"aud":"other"})), INVALID),
        (
            "aud longer than the client",
            c(json!({"aud":format!("{AUDIENCE}-2")})),
            INVALID,
        ),
        (
            "aud array with the client",
            c(json!({"aud":["other", AUDIENCE]})),
            ACCEPTED,
        ),
        (
            "aud array without the client",
            c(json!({"aud":["other"]})),
            INVALID,
        ),
        ("aud array empty", c(json!({"aud":[]})), INVALID),
        (
            "aud twice",
            twice("aud", r#""console-test""#.into()),
            INVALID,
        ),
        ("azp the client", c(json!({"azp":AUDIENCE})), ACCEPTED),
        ("azp another client", c(json!({"azp":"other"})), INVALID),
        ("azp null", c(json!({"azp":null})), ACCEPTED),
        ("azp number", c(json!({"azp":7})), INVALID),
        ("sub missing", gone("sub"), INVALID),
        ("sub empty", c(json!({"sub":""})), INVALID),
        ("sub spaces", c(json!({"sub":"  "})), INVALID),
        ("sub null", c(json!({"sub":null})), INVALID),
        ("sub number", c(json!({"sub":7})), INVALID),
        ("iat missing", gone("iat"), INVALID),
        ("iat string", c(json!({"iat":now().to_string()})), INVALID),
        (
            "iat with a fraction",
            c(json!({"iat":now() as f64 - 0.5})),
            INVALID,
        ),
    ];
    check("server console", &v, rows).await;
}

/// A key set is all or nothing: one entry that cannot be understood means no
/// key from it is used, whatever the library makes of the entry.
#[tokio::test]
async fn key_sets() {
    let keys = Keys::new();
    let good = keys.ed_jwk("ed", json!({}));
    let mut different = Vec::new();
    for (name, set, expected) in [
        ("one key", vec![good.clone()], ACCEPTED),
        ("no key", vec![], UNAVAILABLE),
        (
            "beside a key with an unknown alg",
            vec![
                good.clone(),
                keys.ed_jwk("next", json!({"alg":"ML-DSA-65"})),
            ],
            UNAVAILABLE,
        ),
        (
            "beside a key with an unknown kty",
            vec![good.clone(), json!({"kty":"AKP","kid":"next","pub":"AA"})],
            UNAVAILABLE,
        ),
        (
            "beside a key with an unknown use",
            vec![good.clone(), keys.ed_jwk("next", json!({"use":"other"}))],
            ACCEPTED,
        ),
        (
            "beside a key without an id",
            vec![good.clone(), json!({"kty":"OKP","crv":"Ed25519","x":"AA"})],
            ACCEPTED,
        ),
    ] {
        let (url, _server) = serve_keys(json!({"keys":set})).await;
        let observed = match verifier(url).verify(&keys.claims(claims(json!({})))).await {
            Ok(_) => ACCEPTED,
            Err(refusal) => refusal.code(),
        };
        println!("TABLE|server console key set|{name}|{observed}");
        if observed != expected {
            different.push(format!("{name}: expected {expected}, observed {observed}"));
        }
    }
    assert!(different.is_empty(), "\n{}", different.join("\n"));
}

// RSA public keys generated for this table and the signatures made with
// them. The private halves were discarded.
const RSA_2048_N: &str = "wPqLUUWM4Vs7RCWHq82mypfpYZ-PcaTUdgOFOSlmoo_IojnhQdV7Av6aZadCv843oUnK2jh4d6knUg4QMJL80bzJbpU4pq3s9skoWYBK3c8LbaMAr_gmDQ6MG6M6xTLzZKDLLTY_mYf7WOXqszWeVahGN6MclbVyPuChAwqJWrF4FmGYID1MJmjl5YxpOVuuTsGNqKuhrxKGJ3ev4HMsfpJ9zGqXVMEBkh087lGSbNv7VGXhQFLyhesdJQlNDEU8rru8-gv7_nzBRCim28gE_4LRFYzcbGbKI7upB3pxXcKzvIoqBhXvcPq3ykheqRhI59Dpt9H7ZdPILCgVUfKWTQ";
const RS256: &str = "lzn3iT2lwbr6wr0HoK547KOt1Bnfn8mqsmVEsR8lMhD-cbTrXv55CLQ0OKsxJVL0AK-naN-RdVrPRSKR3gMzp5jTE59s4oWFBEHOxyPIelXJuBk0gVfFN6cv8BEYj77ZGmEnXdqnGwFkHzOp9gMsat4Wypp_i6Icf0GAPbLTU6jG7M8d4vYNwSQlK9EO--m2oBs4NGX4aQhwNW-hffdpUfiliGrPsBwxyCmlY1-uLHnRPs3i8Q5kiiBWKO2SYmdlkjop_q3CnB1pCp9tdcQuV-yDluz-cZVYdXJJYPs7bOLxBRfpnp0A9-0xzRgks4JGbnqnfsTLUIkCu3TklLyCuQ";
const RS384: &str = "dootQU8QTKL2uWAt-PpsIvuIfOJ4LG7emYvU793TnXoyBKI-xNRgmbkT4iGAGQFrOo8RIoqVD7AF9Uzgfcq70AaJoE4pUdMP3jNOyyvywgQ3qrrqPQ6E-uaBHEz9BfqkqVHQz6gMhmzAKp9v4gno2KKwwqRUf39FQGkSvQhQHL8YSD-AQQlHX34pmRdBSHoyLSr5fT0-xg133-VKSU6bi-SIUfdEhR0J7BZK_nyqet_5tLICcCksKfHUG5TeXuLY1OuNWn5tgNkVYMKiL-isSlv-H4Y7dTVsdTBlol-Hz7md5qqusquTHpOkOCA6H7AwUUmHRMzAbIpCPftRq9NApg";
const RS512: &str = "rQmHMRBPah8zsakfbY59cuiiXHYjRL-OpFCnF7cqGWG8MuJUWVgNKGb9tD6BHYYfpamW5tMKz4hqRQcia67OOSMdjW97iRTvH5nIknPD_2vVKwbLMu-KhkM8Bdh3alS9wSpFxJo82Nvvn-C9XBL_srSPMzNo6LBNyf8C0ze62q-P8WiBuoz7ApyfOvw0A7Tu2Kop9e0GBQGdnRM0D9ix3CKGrZMK0uo4kEfmCu_F-TZMtvPiJKLOwv7aY5dnwOpph7rwaJsMGb6l5wM48ezDDIO3ccj534yIjhwquHuGs3vCPpOL76Nwq6n58zwzBWABkvAuOZUptiZ-Nfg73ayIqQ";
const PS256: &str = "F0xxdHqJjZgYf3HDwZ7n-MPPLQS6YI3zYg-fIT0UiP_uCWJCZ0gVCd7aQ86Ucb-vVyLbCae-Q1z4vIICyg2-4FCIES6wz6cwh4mttfEyDtTKk0LO3qe4-uHgHY6dr7fuP5bret_Z6VmG1Qzs4n66LHpOpQkIUOObvW2zSmGFDlh_UXi2kW2jotuF0PGtOBux6YgrK4JkkPGpYfAr-VwepgFS4Hn7PUwG49CMqqJngoRy3IkOXQS0m-u1_c6a_iU6Frbsr9J2hQN2k3hjJmbopj9Qd5BjUoluzjBPM4BXF792zjFG0ENRTa92XDiATvG-tNyvSMvePmg6GstoO0T2Sg";
const PS384: &str = "Zhg65Ca_s2aru0Eeqy3rIZpO0VHvmlIM3cqm_0dinjq_2c5yDxLu2Z3XM0ugdyvhVUeRuZSrGEsG_MrxVtRO2A-96ucSE02vdgeNnb3OhlL-5LgBrbou7nFtazkm854oBlxx2LZKGtCx3pqv_ThsFdIfLybS7ebLker2HBIQGpaJXhg7A731ZlyO7dTpYW1h2nBfcBEaiBuHoj2xrUCCNDKY4KyiyfaJb_dPqhBZgecQeyviPAxVOymq9gQPYBAa46oxta61Q5LPHX_7RZovHN37mhQdDTlO_u65lOlKA2GO92vc7giUC49a7M0VSAfFyKY1xV7HLJP0RZ7T8IO85A";
const PS512: &str = "Rqx_lc5SGM6kDIRNAl0y_T4C5RlmdWTo3kgcOpCk71BlDXTuEvQ-AEyOWCBQPJGUmn6TSn92SYbvOWCLzfNELpkJHZ6eB7RS12Pem6Qb0CLPqgtzabDUFzgsV63I8vmKi36zHpcyQHM4sERzrkwakE8a5FYNliPv3pewCEYi3wBmkeXxVLYPo15snoWZ6Qr6jitTUf47JLkM8sRYYHGKdk6JjBK40JhZbeQtY3vZ-oh_3XyyZFpWk9_BjS4pOr3bVx69vYbCSFjMgfAk6Yql2zwcDDxDivhJk-zXnyxDrxrt9pwCPIxzR560mYKHySPfLl7BlM9mSfBNd3JVsIkjWg";
const RSA_1024_N: &str = "lVLe7lxHgZCTxUVPvdX5SaP0v2skuHW1Iq1QexuHY0LbD_Hp6dJUPRALpQKjtov0k3fdofOAhz8ylViymdY30XBwr8Fzqp-NhL_VgRJi6wep4I8zZTbKWG3ZLgAghQjEyCweaQBWhCHuhJc5j63LWZyYUmVqs57H-YDK0pmxIk8";
const RS256_1024: &str = "FuJzLu5cvJ_OeHmXQ3Pw7Jd2F0JMOaV7s1XqOlU8mnDmnHRENorkfTZaQ7VpAaBKUZ4CGlBGxZYncahvdm6ZjCncUymCojSFfcdKlJ90hn_BNkrj6v2B4-9Yb5V2BUhRKIoU5z7Y30ZwVG662xtiUUpcDbH-sDopTrqtdXhKqVI";
