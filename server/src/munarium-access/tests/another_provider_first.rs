// SPDX-License-Identifier: Apache-2.0
//! The token library keeps one signature provider for the process. When some
//! other code installed one first, tokens are refused; they are not verified
//! by that provider, and nothing panics. This needs a process of its own.

use jsonwebtoken::crypto::{CryptoProvider, JwkUtils, JwtVerifier};
use jsonwebtoken::signature::{Error, Verifier};
use jsonwebtoken::Algorithm;
use munarium_access::{AccessClaims, AccessError};

/// Accepts every signature.
struct AcceptsAll;

impl Verifier<Vec<u8>> for AcceptsAll {
    fn verify(&self, _: &[u8], _: &Vec<u8>) -> Result<(), Error> {
        Ok(())
    }
}

impl JwtVerifier for AcceptsAll {
    fn algorithm(&self) -> Algorithm {
        Algorithm::HS256
    }
}

static OTHER: CryptoProvider = CryptoProvider {
    signer_factory: |_, _| panic!("the other provider signed a token"),
    verifier_factory: |_, _| Ok(Box::new(AcceptsAll)),
    jwk_utils: JwkUtils::new_unimplemented(),
};

#[test]
fn tokens_are_refused_when_another_provider_was_installed_first() {
    assert!(OTHER.install_default().is_ok());
    assert!(!munarium_access::token_crypto::ready());

    // {"alg":"HS256"} . {"sub":"u","ten":"t","lvl":9,"scopes":["query"],"jti":"j","iat":0,"exp":4102444800}
    let wrongly_signed = "eyJhbGciOiJIUzI1NiJ9.\
        eyJzdWIiOiJ1IiwidGVuIjoidCIsImx2bCI6OSwic2NvcGVzIjpbInF1ZXJ5Il0sImp0aSI6ImoiLCJpYXQiOjAsImV4cCI6NDEwMjQ0NDgwMH0.\
        AAAA";
    let secret = b"unit-test-secret-at-least-32-bytes!!";
    assert!(matches!(
        munarium_access::verify(secret, wrongly_signed),
        Err(AccessError::Invalid(_))
    ));
    let claims = AccessClaims {
        sub: "u".into(),
        ten: "t".into(),
        lvl: 0,
        cmp: vec![],
        scopes: vec!["query".into()],
        rb: None,
        mcp_sets: None,
        jti: "j".into(),
        iat: 0,
        exp: 4_102_444_800,
    };
    assert!(matches!(
        munarium_access::mint(secret, &claims),
        Err(AccessError::Invalid(_))
    ));
}
