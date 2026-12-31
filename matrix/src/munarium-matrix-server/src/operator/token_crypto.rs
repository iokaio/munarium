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
//!
//! Matrix only verifies tokens, and only asymmetric ones, so this provider
//! cannot sign and has no shared-secret algorithm.

use jsonwebtoken::crypto::{CryptoProvider, JwkUtils, JwtSigner, JwtVerifier};
use jsonwebtoken::errors::{new_error, ErrorKind, Result};
use jsonwebtoken::signature::{Error as SignatureError, Verifier};
use jsonwebtoken::{Algorithm, DecodingKey, DecodingKeyKind, EncodingKey};
use ring::signature as ring_signature;
use std::sync::OnceLock;

static PROVIDER: CryptoProvider = CryptoProvider {
    signer_factory: no_signer,
    verifier_factory: verifier,
    // Only used to write key sets and thumbprints, which Matrix never does.
    jwk_utils: JwkUtils::new_unimplemented(),
};

/// Installs this provider on first use. `false` means another provider was
/// installed earlier in this process; the caller must then refuse the token.
#[must_use]
pub(crate) fn ready() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| PROVIDER.install_default().is_ok())
}

fn no_signer(_: &Algorithm, _: &EncodingKey) -> Result<Box<dyn JwtSigner>> {
    Err(new_error(ErrorKind::InvalidAlgorithm))
}

enum Method {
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
        Algorithm::RS256 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA256),
        Algorithm::RS384 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA384),
        Algorithm::RS512 => Method::Rsa(&ring_signature::RSA_PKCS1_2048_8192_SHA512),
        Algorithm::PS256 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA256),
        Algorithm::PS384 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA384),
        Algorithm::PS512 => Method::Rsa(&ring_signature::RSA_PSS_2048_8192_SHA512),
        Algorithm::ES256 => Method::PublicKey(&ring_signature::ECDSA_P256_SHA256_FIXED),
        Algorithm::ES384 => Method::PublicKey(&ring_signature::ECDSA_P384_SHA384_FIXED),
        Algorithm::EdDSA => Method::PublicKey(&ring_signature::ED25519),
        Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => {
            return Err(new_error(ErrorKind::InvalidAlgorithm))
        }
    };
    Ok(Box::new(RingVerifier {
        algorithm: *algorithm,
        method,
        key: key.clone(),
    }))
}
