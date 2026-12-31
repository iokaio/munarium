// SPDX-License-Identifier: Apache-2.0
//! The token library keeps one signature provider for the process. When some
//! other code installed one first, operator tokens are refused; they are not
//! verified by that provider, and nothing panics. This needs a process of
//! its own.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::crypto::{CryptoProvider, JwkUtils, JwtVerifier};
use jsonwebtoken::signature::{Error, Verifier};
use jsonwebtoken::Algorithm;
use munarium_matrix_server::operator::{
    OperatorRefusal, OperatorSettings, OperatorVerifier, StaticKeySource, TokenError,
};
use serde_json::json;
use std::sync::Arc;

/// Accepts every signature.
struct AcceptsAll;

impl Verifier<Vec<u8>> for AcceptsAll {
    fn verify(&self, _: &[u8], _: &Vec<u8>) -> Result<(), Error> {
        Ok(())
    }
}

impl JwtVerifier for AcceptsAll {
    fn algorithm(&self) -> Algorithm {
        Algorithm::EdDSA
    }
}

static OTHER: CryptoProvider = CryptoProvider {
    signer_factory: |_, _| panic!("nothing signs a token here"),
    verifier_factory: |_, _| Ok(Box::new(AcceptsAll)),
    jwk_utils: JwkUtils::new_unimplemented(),
};

#[tokio::test]
async fn tokens_are_refused_when_another_provider_was_installed_first() {
    assert!(OTHER.install_default().is_ok());

    let issuer = "https://issuer.test/v2.0";
    let map = "version: 1\noperators:\n  - match: { subject: \"op\" }\n    tenant: acme\n    matrix: [mgmt]\n";
    let settings = OperatorSettings::new(issuer, "client", None, "map", map).unwrap();
    let keys = serde_json::from_value(json!({"keys":[
        {"kty":"OKP","crv":"Ed25519","kid":"k","x":URL_SAFE_NO_PAD.encode([7u8; 32])}
    ]}))
    .unwrap();
    let verifier = OperatorVerifier::new(settings, Arc::new(StaticKeySource(keys)));

    let wrongly_signed = format!(
        "{}.{}.AAAA",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"EdDSA","kid":"k"}"#),
        URL_SAFE_NO_PAD.encode(
            json!({"iss":issuer,"aud":"client","sub":"op","exp":4102444800u64}).to_string()
        )
    );
    assert_eq!(
        verifier.verify(&wrongly_signed).await.unwrap_err(),
        OperatorRefusal::Token(TokenError::KeysUnavailable)
    );
}
