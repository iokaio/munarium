// SPDX-License-Identifier: Apache-2.0
//! Reads a signed token for Server's two verifiers: capability tokens here
//! and forwarded ID tokens in the console.
//!
//! The library's own header type refuses a header member it does not know
//! unless the value is a string. Issuers may add any member, so the header
//! is read here, the signature is verified over the token as received, and
//! the library then validates the claims.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::errors::{new_error, ErrorKind, Result};
use jsonwebtoken::jwk::{Jwk, KeyAlgorithm};
use jsonwebtoken::{Algorithm, DecodingKey, Header, Validation};
use serde::{de::DeserializeOwned, Deserialize};

/// The registered header members, each refused when it has the wrong type.
/// Other members are ignored, as RFC 7515 section 4 requires.
#[derive(Deserialize)]
struct TokenHeader {
    alg: Algorithm,
    kid: Option<String>,
    #[serde(rename = "typ")]
    _typ: Option<String>,
    #[serde(rename = "cty")]
    _cty: Option<String>,
    #[serde(rename = "jku")]
    _jku: Option<String>,
    jwk: Option<Jwk>,
    #[serde(rename = "x5u")]
    _x5u: Option<String>,
    #[serde(rename = "x5c")]
    _x5c: Option<Vec<String>>,
    #[serde(rename = "x5t")]
    _x5t: Option<String>,
    #[serde(rename = "x5t#S256")]
    _x5t_s256: Option<String>,
}

/// A token split where RFC 7515 splits it, with its header read. Nothing in
/// it is trusted until [`SignedToken::claims`] returns.
pub struct SignedToken<'a> {
    header: TokenHeader,
    signed: &'a str,
    payload: &'a str,
    signature: &'a str,
}

impl<'a> SignedToken<'a> {
    /// `None` when the token does not have three parts or its header is not
    /// one the verifiers can read.
    #[must_use]
    pub fn parse(token: &'a str) -> Option<Self> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.rsplit_once('.')?;
        let header: TokenHeader =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
        if header.jwk.as_ref().is_some_and(names_unknown_algorithm) {
            return None;
        }
        Some(Self {
            header,
            signed,
            payload,
            signature,
        })
    }

    /// The algorithm the header names. The caller must refuse one it does
    /// not accept before it calls [`SignedToken::claims`].
    #[must_use]
    pub fn algorithm(&self) -> Algorithm {
        self.header.alg
    }

    #[must_use]
    pub fn key_id(&self) -> Option<&str> {
        self.header.kid.as_deref()
    }

    /// Verifies the signature over the token as received, then the claims.
    ///
    /// # Errors
    /// The library's reason. Its text can quote the token, so callers must
    /// not show or log it.
    pub fn claims<T: DeserializeOwned>(
        &self,
        key: &DecodingKey,
        mut validation: Validation,
    ) -> Result<T> {
        let alg = self.header.alg;
        if !validation.algorithms.contains(&alg) {
            return Err(new_error(ErrorKind::InvalidAlgorithm));
        }
        if !jsonwebtoken::crypto::verify(self.signature, self.signed.as_bytes(), key, alg)? {
            return Err(new_error(ErrorKind::InvalidSignature));
        }
        // The signature is verified above. The library validates the claims
        // of the same payload under a header it can read; it cannot also
        // verify a signature that covers the original header.
        #[allow(deprecated)]
        validation.insecure_disable_signature_validation();
        let header = serde_json::to_vec(&Header::new(alg))?;
        let readable = format!("{}.{}.", URL_SAFE_NO_PAD.encode(header), self.payload);
        jsonwebtoken::decode(readable, key, &validation).map(|decoded| decoded.claims)
    }
}

/// The library reads an `alg` it does not know as a placeholder. Such a key
/// is not one a verifier can reason about.
#[must_use]
pub fn names_unknown_algorithm(jwk: &Jwk) -> bool {
    jwk.common.key_algorithm == Some(KeyAlgorithm::UNKNOWN_ALGORITHM)
}
