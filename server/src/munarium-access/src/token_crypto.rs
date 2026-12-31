// SPDX-License-Identifier: Apache-2.0
//! The signature code the token library calls: `ring`, the workspace's one
//! cryptography crate.
//!
//! `jsonwebtoken` 10 has no built-in signature code. Its two optional
//! backends are not used: `aws_lc_rs` adds a C library to the static image,
//! and `rust_crypto` adds `rsa`, which has an open advisory
//! (RUSTSEC-2023-0071).
//!
//! The library keeps one provider for the whole process, sets it once, and
//! panics when a token is signed or verified without one. Call [`ready`]
//! before any use of the library.

use jsonwebtoken::crypto::{CryptoProvider, JwkUtils, JwtSigner, JwtVerifier};
use jsonwebtoken::errors::{new_error, ErrorKind, Result};
use jsonwebtoken::signature::{Error as SignatureError, Signer, Verifier};
use jsonwebtoken::{Algorithm, DecodingKey, DecodingKeyKind, EncodingKey};
use ring::{hmac, signature as ring_signature};
use std::sync::OnceLock;

static PROVIDER: CryptoProvider = CryptoProvider {
    signer_factory: signer,
    verifier_factory: verifier,
    // Only used to write key sets and thumbprints, which Server never does.
    jwk_utils: JwkUtils::new_unimplemented(),
};

/// Installs this provider on first use. `false` means another provider was
/// installed earlier in this process; the caller must then refuse the token.
#[must_use]
pub fn ready() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| PROVIDER.install_default().is_ok())
}

struct Hs256(hmac::Key);

impl Signer<Vec<u8>> for Hs256 {
    fn try_sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, SignatureError> {
        Ok(hmac::sign(&self.0, message).as_ref().to_vec())
    }
}

impl JwtSigner for Hs256 {
    fn algorithm(&self) -> Algorithm {
        Algorithm::HS256
    }
}

struct Ed25519(ring_signature::Ed25519KeyPair);

impl Signer<Vec<u8>> for Ed25519 {
    fn try_sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, SignatureError> {
        Ok(self.0.sign(message).as_ref().to_vec())
    }
}

impl JwtSigner for Ed25519 {
    fn algorithm(&self) -> Algorithm {
        Algorithm::EdDSA
    }
}

fn signer(algorithm: &Algorithm, key: &EncodingKey) -> Result<Box<dyn JwtSigner>> {
    match algorithm {
        Algorithm::EdDSA if key.family() == algorithm.family() => {
            let pair = ring_signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(key.inner())
                .map_err(|_| new_error(ErrorKind::InvalidKeyFormat))?;
            Ok(Box::new(Ed25519(pair)))
        }
        Algorithm::HS256 => Ok(Box::new(Hs256(hmac::Key::new(
            hmac::HMAC_SHA256,
            key.try_get_hmac_secret()?,
        )))),
        _ => Err(new_error(ErrorKind::InvalidAlgorithm)),
    }
}

enum Method {
    Hmac(hmac::Algorithm),
    Rsa(&'static ring_signature::RsaParameters),
    PublicKey(&'static dyn ring_signature::VerificationAlgorithm),
}

struct RingVerifier {
    algorithm: Algorithm,
    method: Method,
    key: DecodingKey,
}

impl Verifier<Vec<u8>> for RingVerifier {
    fn verify(
        &self,
        message: &[u8],
        signature: &Vec<u8>,
    ) -> std::result::Result<(), SignatureError> {
        match (&self.method, self.key.kind()) {
            (Method::Hmac(digest), DecodingKeyKind::SecretOrDer(secret)) => {
                hmac::verify(&hmac::Key::new(*digest, secret), message, signature)
            }
            (Method::Rsa(parameters), DecodingKeyKind::RsaModulusExponent { n, e }) => {
                ring_signature::RsaPublicKeyComponents { n, e }
                    .verify(parameters, message, signature)
            }
            (Method::PublicKey(method), DecodingKeyKind::SecretOrDer(key)) => {
                ring_signature::UnparsedPublicKey::new(*method, key).verify(message, signature)
            }
            _ => return Err(SignatureError::new()),
        }
        .map_err(|_| SignatureError::new())
    }
}

impl JwtVerifier for RingVerifier {
    fn algorithm(&self) -> Algorithm {
        self.algorithm
    }
}

fn verifier(algorithm: &Algorithm, key: &DecodingKey) -> Result<Box<dyn JwtVerifier>> {
    if key.family() != algorithm.family() {
        return Err(new_error(ErrorKind::InvalidAlgorithm));
    }
    let method = match algorithm {
        Algorithm::HS256 => Method::Hmac(hmac::HMAC_SHA256),
        Algorithm::RS256 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA256),
        Algorithm::RS384 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA384),
        Algorithm::RS512 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA512),
        Algorithm::PS256 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA256),
        Algorithm::PS384 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA384),
        Algorithm::PS512 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA512),
        Algorithm::ES256 => Method::PublicKey(&ring_signature::ECDSA_P256_SHA256_FIXED),
        Algorithm::ES384 => Method::PublicKey(&ring_signature::ECDSA_P384_SHA384_FIXED),
        Algorithm::EdDSA => Method::PublicKey(&ring_signature::ED25519),
        Algorithm::HS384 | Algorithm::HS512 => return Err(new_error(ErrorKind::InvalidAlgorithm)),
    };
    Ok(Box::new(RingVerifier {
        algorithm: *algorithm,
        method,
        key: key.clone(),
    }))
}
