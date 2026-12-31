// SPDX-License-Identifier: Apache-2.0
//! One table of operator tokens and the answer the verifier gives for each.
//! The tokens are assembled and signed here with `ring`, not with the token
//! library, so the table holds across library versions and can contain
//! headers and claims the library would not write.

use super::test_issuer::{settings, AUDIENCE, ISSUER};
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::signature::{
    EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING,
    ECDSA_P384_SHA384_FIXED_SIGNING,
};
use serde_json::{json, Value};

const ACCEPTED: &str = "accepted";
const MALFORMED: &str = "malformed";
const ALGORITHM: &str = "unsupported algorithm";
const MISMATCH: &str = "the key does not fit the algorithm";
const NO_KEY_ID: &str = "no key id";
const UNKNOWN_KEY: &str = "unknown key id";
const UNAVAILABLE: &str = "issuer keys unavailable";
const SIGNATURE: &str = "bad signature";
const EXPIRED: &str = "expired";
const NOT_YET: &str = "not yet valid";
const ISSUER_REASON: &str = "wrong issuer";
const AUDIENCE_REASON: &str = "wrong audience";
const PARTY: &str = "wrong authorized party";
const MISSING: &str = "missing claim";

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
            "iss":ISSUER, "aud":AUDIENCE, "sub":"op-admin",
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
    let payload = r#"{"iss":"https://issuer.test/tenant-guid/v2.0","aud":"matrix-test-client","sub":"op-admin","iat":1767225600,"nbf":1767225600,"exp":4102444800}"#;
    format!("{}.{}.{signature}", b64(header), b64(payload))
}

fn verifier(keys: Vec<Value>) -> OperatorVerifier {
    let set = serde_json::from_value(json!({"keys":keys})).unwrap();
    OperatorVerifier::new(settings(), Arc::new(StaticKeySource(set)))
}

fn answer(result: Result<Operator, OperatorRefusal>) -> &'static str {
    match result {
        Ok(_) => ACCEPTED,
        Err(OperatorRefusal::Token(reason)) => reason.as_str(),
        Err(other) => panic!("the mapping refused a token of the table: {other:?}"),
    }
}

/// Prints every row, then fails with all rows whose answer differs.
async fn check(verifier: &OperatorVerifier, rows: Vec<(&str, String, &str)>) {
    let mut different = Vec::new();
    for (name, token, expected) in rows {
        let observed = answer(verifier.verify(&token).await);
        println!("TABLE|matrix operator|{name}|{observed}");
        if observed != expected {
            different.push(format!("{name}: expected {expected}, observed {observed}"));
        }
    }
    assert!(different.is_empty(), "\n{}", different.join("\n"));
}

#[tokio::test]
async fn algorithms_keys_and_headers() {
    let keys = Keys::new();
    let v = verifier(keys.key_set());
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
            SIGNATURE,
        ),
        (
            "RS256 with a 1024-bit key",
            rsa_token("RS256", "rsa-1024", RS256_1024),
            SIGNATURE,
        ),
        (
            "alg none, no signature",
            format!("{}.{}.", b64(r#"{"alg":"none","kid":"ed"}"#), b64(&payload)),
            MALFORMED,
        ),
        (
            "alg none, signed",
            keys.header(json!({"alg":"none","kid":"ed"})),
            MALFORMED,
        ),
        (
            "HS256 keyed with the public key",
            hmac("HS256", ring::hmac::HMAC_SHA256, &public_key),
            ALGORITHM,
        ),
        (
            "HS512 keyed with the public key",
            hmac("HS512", ring::hmac::HMAC_SHA512, &public_key),
            ALGORITHM,
        ),
        ("alg missing", keys.header(json!({"kid":"ed"})), MALFORMED),
        ("alg null", ed(json!({"alg":null})), MALFORMED),
        ("alg in another case", ed(json!({"alg":"eddsa"})), MALFORMED),
        (
            "alg the library does not know",
            ed(json!({"alg":"ES512"})),
            MALFORMED,
        ),
        (
            "ES256 header, Ed25519 key",
            keys.header(json!({"alg":"ES256","kid":"ed-enc"})),
            UNKNOWN_KEY,
        ),
        (
            "RS256 header, P-256 key",
            keys.header(json!({"alg":"RS256","kid":"p256"})),
            MISMATCH,
        ),
        (
            "ES256 header, P-384 key",
            keys.raw(r#"{"alg":"ES256","kid":"p384"}"#, &payload, "p256"),
            MISMATCH,
        ),
        (
            "EdDSA header, RSA key",
            keys.header(json!({"alg":"EdDSA","kid":"rsa"})),
            MISMATCH,
        ),
        (
            "ES256 signed by another key",
            keys.raw(r#"{"alg":"ES256","kid":"p256"}"#, &payload, "ed"),
            SIGNATURE,
        ),
        (
            "key published for encryption",
            ed(json!({"kid":"ed-enc"})),
            UNKNOWN_KEY,
        ),
        (
            "key without the verify operation",
            ed(json!({"kid":"ed-sign-only"})),
            ACCEPTED,
        ),
        (
            "key that declares another algorithm",
            ed(json!({"kid":"ed-declared-es256"})),
            ALGORITHM,
        ),
        ("two keys with one id", ed(json!({"kid":"twice"})), ACCEPTED),
        (
            "kid missing",
            keys.header(json!({"alg":"EdDSA"})),
            NO_KEY_ID,
        ),
        ("kid empty", ed(json!({"kid":""})), UNKNOWN_KEY),
        ("kid number", ed(json!({"kid":7})), MALFORMED),
        ("kid unknown", ed(json!({"kid":"other"})), UNKNOWN_KEY),
        ("typ JWT", ed(json!({"typ":"JWT"})), ACCEPTED),
        ("typ number", ed(json!({"typ":7})), MALFORMED),
        ("x5c string", ed(json!({"x5c":"certificate"})), MALFORMED),
        (
            "jwk not a key",
            ed(json!({"jwk":{"kty":"none"}})),
            MALFORMED,
        ),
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
            MALFORMED,
        ),
        (
            "kid twice",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed","kid":"ed"}"#, &payload, "ed"),
            MALFORMED,
        ),
        (
            "header not JSON",
            keys.raw("EdDSA", &payload, "ed"),
            MALFORMED,
        ),
        (
            "payload not JSON",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed"}"#, "alice", "ed"),
            MALFORMED,
        ),
        (
            "payload an array",
            keys.raw(r#"{"alg":"EdDSA","kid":"ed"}"#, "[]", "ed"),
            MALFORMED,
        ),
        (
            "payload changed after signing",
            format!(
                "{head}.{}.{signature}",
                b64(claims(json!({"sub":"op-viewer"})).to_string())
            ),
            SIGNATURE,
        ),
        (
            "signature changed",
            format!("{message}.{}", b64(changed_signature)),
            SIGNATURE,
        ),
        ("signature empty", format!("{message}."), SIGNATURE),
        ("signature padded", format!("{valid}=="), MALFORMED),
        ("signature not base64url", format!("{message}.*"), MALFORMED),
        ("two parts", message.to_owned(), MALFORMED),
        ("four parts", format!("{valid}.{signature}"), MALFORMED),
        ("trailing space", format!("{valid} "), MALFORMED),
        ("empty", String::new(), MALFORMED),
    ];
    check(&v, rows).await;
}

#[tokio::test]
async fn registered_claims() {
    let keys = Keys::new();
    let v = verifier(keys.key_set());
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
        ("exp missing", gone("exp"), MISSING),
        ("exp null", c(json!({"exp":null})), MISSING),
        (
            "exp string",
            c(json!({"exp":(now() + 600).to_string()})),
            MISSING,
        ),
        ("exp negative", c(json!({"exp":-1})), MISSING),
        ("exp boolean", c(json!({"exp":true})), MISSING),
        ("exp array", c(json!({"exp":[now() + 600]})), MALFORMED),
        (
            "exp object",
            c(json!({"exp":{"at":now() + 600}})),
            MALFORMED,
        ),
        ("exp above 64 bits", c(json!({"exp":1e30})), MISSING),
        (
            "exp twice",
            twice("exp", (now() + 600).to_string()),
            MALFORMED,
        ),
        ("nbf missing", gone("nbf"), ACCEPTED),
        ("nbf 0", c(json!({"nbf":0})), ACCEPTED),
        ("nbf in 30 s", c(json!({"nbf":now() + 30})), ACCEPTED),
        ("nbf in 120 s", c(json!({"nbf":now() + 120})), NOT_YET),
        (
            "nbf past with a fraction",
            c(json!({"nbf":now() as f64 - 5.5})),
            ACCEPTED,
        ),
        ("nbf null", c(json!({"nbf":null})), MALFORMED),
        (
            "nbf string",
            c(json!({"nbf":(now() - 5).to_string()})),
            MALFORMED,
        ),
        (
            "nbf future string",
            c(json!({"nbf":(now() + 900).to_string()})),
            MALFORMED,
        ),
        ("nbf negative", c(json!({"nbf":-1})), MALFORMED),
        ("nbf boolean", c(json!({"nbf":false})), MALFORMED),
        ("nbf array", c(json!({"nbf":[now() + 900]})), MALFORMED),
        ("nbf object", c(json!({"nbf":{}})), MALFORMED),
        ("nbf above 64 bits", c(json!({"nbf":1e30})), MALFORMED),
        ("nbf twice", twice("nbf", "0".into()), MALFORMED),
        ("iss missing", gone("iss"), MISSING),
        ("iss null", c(json!({"iss":null})), MISSING),
        ("iss number", c(json!({"iss":7})), MISSING),
        (
            "iss another issuer",
            c(json!({"iss":"https://other.example.test"})),
            ISSUER_REASON,
        ),
        (
            "iss with a trailing slash",
            c(json!({"iss":format!("{ISSUER}/")})),
            ISSUER_REASON,
        ),
        (
            "iss in another case",
            c(json!({"iss":ISSUER.to_uppercase()})),
            ISSUER_REASON,
        ),
        (
            "iss array with the issuer",
            c(json!({"iss":[ISSUER]})),
            ACCEPTED,
        ),
        ("aud missing", gone("aud"), MISSING),
        ("aud null", c(json!({"aud":null})), MISSING),
        ("aud number", c(json!({"aud":7})), MISSING),
        (
            "aud another client",
            c(json!({"aud":"other"})),
            AUDIENCE_REASON,
        ),
        (
            "aud longer than the client",
            c(json!({"aud":format!("{AUDIENCE}-2")})),
            AUDIENCE_REASON,
        ),
        (
            "aud array with the client",
            c(json!({"aud":["other", AUDIENCE]})),
            ACCEPTED,
        ),
        (
            "aud array without the client",
            c(json!({"aud":["other"]})),
            AUDIENCE_REASON,
        ),
        ("aud array empty", c(json!({"aud":[]})), AUDIENCE_REASON),
        (
            "aud twice",
            twice("aud", r#""matrix-test-client""#.into()),
            MALFORMED,
        ),
        ("azp the client", c(json!({"azp":AUDIENCE})), ACCEPTED),
        ("azp another client", c(json!({"azp":"other"})), PARTY),
        ("azp null", c(json!({"azp":null})), PARTY),
        ("azp number", c(json!({"azp":7})), PARTY),
        ("sub missing", gone("sub"), MISSING),
        ("sub empty", c(json!({"sub":""})), MISSING),
        ("sub spaces", c(json!({"sub":"  "})), MISSING),
        ("sub null", c(json!({"sub":null})), MISSING),
        ("sub number", c(json!({"sub":7})), MISSING),
        ("iat missing", gone("iat"), ACCEPTED),
        ("iat string", c(json!({"iat":now().to_string()})), ACCEPTED),
        (
            "iat with a fraction",
            c(json!({"iat":now() as f64 - 0.5})),
            ACCEPTED,
        ),
    ];
    check(&v, rows).await;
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
        let v = OperatorVerifier::new(settings(), Arc::new(Document(json!({"keys":set}))));
        let observed = answer(v.verify(&keys.claims(claims(json!({})))).await);
        println!("TABLE|matrix operator key set|{name}|{observed}");
        if observed != expected {
            different.push(format!("{name}: expected {expected}, observed {observed}"));
        }
    }
    assert!(different.is_empty(), "\n{}", different.join("\n"));
}

/// A key document read the way [`HttpKeySource`] reads one.
struct Document(Value);

#[async_trait::async_trait]
impl KeySource for Document {
    async fn fetch(&self) -> Result<JwkSet, String> {
        serde_json::from_value(self.0.clone()).map_err(|_| "issuer keys: not a JWK set".into())
    }
}

// RSA public keys generated for this table and the signatures made with
// them. The private halves were discarded.
const RSA_2048_N: &str = "q0iOlacgS198uMJpLvkMf5wEcs-EM6I5rLvEy6_Rn_44uiEUluAar997bfakFWEjSuv2Tyf9e2gxDRrZ-RZIwNgXNzHFN79T-4PbiDP-qY-55KpREX9Nno9pehHpI_uW81edJFeOWJTOLG99bHNF881qg_WRA7RmO2JEcOTJkZsBGcqOaAvmDm_SX8e8lA2y8Eb-4JAppSe1ODUzUwh69XN4SOk6ZKdKvkKfR2WlqclsjTP1pv_iMFF5EvrXlRxKVNTdEUoGad6JO7SYk08h7jpW6TlPZa9YhzwXTK2ClkBtTRB4gqWKd0N-odJwVwt-lQF_wAya-kxrNanNo70bTw";
const RS256: &str = "g1rf4cwGYLizAYD16vcKVq92BADgZVJ2ZfFu0IypIkcJPuy5AafztOHJ5i3RgUxN_htMmUWabbiXZWhdoHQd9xVHzvtz2eOyb5l_j59is6V0Hrzn0fOilQd_25iOxgwdFLJWqbGhgj4_2dw2RwNTsAM73vk8zyJg9Or5cS1EcR-luFSGdI30SwrqA8lhtNhajWR9dhkQYA2-2KRjJhizP1HKKuePQnaoyZO97NRgTh-PmsuN5MUQmJWmTMubSHCqY0DnH7UeS8dsvuNW4O7DEBCbCkYNl6qx3_3WcCdTJ9sn2ij4YHxtgqXdOrYq_1hrBbZ6yS20KpI9Go7Bs45E9g";
const RS384: &str = "MyFTleKy2T9joEYboR2bUgJrQc14K7-pEZxD1T5zJ6n710ByDEaxhZfcVG2pzZ5HTwF7nTzT6454UCOeAEZwRIlwteJ0hsyQUN0Bt-nzRFY34n7XlSv7vIsWl8GnC_2CByEeijb6okP7qkpzwNMeBZwwX7NR2VYpbEkIjBLMrp9YmEiJietVY-eWoy5PuEC88jt7S8n7uCca6vfNYKaSzrS9WP4VYSKgRYVLa-b0ylh2LljaJ_rJwp5TnOGtDUQFmw53l2PluyUVCbwoW033qWGIhrHg1C81hK5ElwD_Jfl_PxrBACeURLD0QUAmqtGzeSTSkSPk4YDMvSysXevbtw";
const RS512: &str = "EQBr0a9vOkBVyJ97Sov4z8Ipz9qlJBFkmaWGWgSk7z7Fb3Eeu0OwqzLY0vk7xL01tKOH9pPxYm0ltHGJdh7c3XvOz-QgZwV-1wFziJ-IS43NEHItSuRUpjNjLRctV0yrbOVEv0jLmMOdXBXj7qLGHwboeeq98JhB5rpXn4j_dgg3Ryi06zR-6Yah-cnjekFIQhXtLiXaPIdI0LhP4fm6pWM_jc-o49gJazhIIxrXC1jj4rnNhieZMyHVajyT8r5cKf8MAQtockZXIPpf-cheh6Kh934ztTNJaBJiuE4ZJRqMWzIUe7Uu9T97zx8PKtj7hDVg1EhBMDn_li_ecUVdKA";
const PS256: &str = "eZsy-ZrIX4ZOnUVua5RzKdZ2wOs1M1J8djq1-JUnQYqbVbiOA-eeAKi-rXMG0ipGWFkR948hBUWRXNDzbjIxXLXkEGYBf7i9nc5bNrTIhQLLUC2_aCc-68IxgO28wBHE0zt8TJrOf_4uzm8rduhHBJ3Y27AAG8238ABt8OcWMWWxCGH8MyjHRxopW9l4c0SolLYHUwW8iRRuzAm4hzu3X36Hft7Xc4qV-T3sdssbXXw1Iuj_bXwYE05x6kkSW5kqmJl0s9fDhatK7L4pOkV_eRQrAExD-SsM1E4r_vCeINfvpfk5z2aIgqxCPPr5ffuEYFwUi4hHDRo3PQjU4HkgTQ";
const PS384: &str = "CjNR8Ru8Dl_KPR0fYglQo5r4wOnOoOk1qwXHg4QjGYKlyZjxRJuA0iecMQjkiJB8UFlVkk25VLCcwxtDR4Na1oBNmCxNfLjJ4P6SwLru1hCZJsEONbClnZ4otywFkCLvaHph5otz7DLp3lTPrltVSQSjdOBpyn4NhhRAhae3NBk8eVTU7sSMAVTNhqlltILyPIGHTJ69X8NoD8QFxXNaWq2NU1NOfqfJiwkcvaiGqBKclOs7_iWLzoZzVYTHN4SAI_pTxOyfPzO24-ud2-DDAN4KNaT4rBAipEdmpDKp1LC9q5wqQZnQKX2IF4Qf1b3PK12ZIIRF8SejnTqUE4ZSfQ";
const PS512: &str = "D_URLxdSvh2h34BgWzIEmWKMCY98ehXBs9tSvrRb9Fsu4zrzrJmQj6qPMNwkzQgtUjglElk81l7q3GDW0f-0mL3xVsWsfLFL0mTXOBKdHutM4O6f_Jp2JnA05oxF2-lleHFpE9u_P4iuNnU5SdzFhXsfu9kykzLQYSAVo7OhNqUXxN6iAnvZ-0-IoYaEZlKHr5LvnxadrmLboJnq6_kEPstn_wF2eOZpVqa6nPeLNqpxRlobDlimi3JyHAVohmvYDHWjTNW94huWDau5Ah3Kcqe5pM8bORHT51xq4E-jExXwDNwGy1g1WDxftXqfkJSpPT9xhoGekAsI4FQ3NHu4rA";
const RSA_1024_N: &str = "xgdSoYjayakFAPxFwiPhiMN5eqck3UrcPky_CXDEGQhjQ2LQbRpgdEM2EoVWZbMCzN_ZKjBwbP4bm0JxSCQX1frN0BhFroeO9MRn6920Wqyi0_QGpYtswhJq4iuA-xRFmIiu-HJlPXlKC-7D4TvSp4VbhQPQ9GJWbe7p2mWVUKM";
const RS256_1024: &str = "h0Nq0c19CGeFNkT0VrXs0BJ14Gqh2ERwacrEuxHpDjSN0_o__yUbGIrlRVmHxXWvNeky9xpWpG7H4SOk4f4bQajfk4n9v7StBuPM6c3BKS1SQk6SqB0O4GG5yyxufUnW77K7uOY541nUYIt974pA_fzARWuPBkuiBFkDavLSAN8";
