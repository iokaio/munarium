// SPDX-License-Identifier: Apache-2.0
//! Deployment-local capability keys. Verification never follows token-supplied URLs.
use super::{
    no_provider, refusal, signed_token::SignedToken, token_crypto, AccessClaims, AccessError,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use jsonwebtoken::{encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Default)]
pub struct CapabilityKeys {
    signing: Option<(String, EncodingKey)>,
    verification: BTreeMap<String, DecodingKey>,
}

impl std::fmt::Debug for CapabilityKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CapabilityKeys([redacted])")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    signing: Option<Material>,
    #[serde(default)]
    verification: Vec<Material>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Material {
    kid: String,
    key: String,
}

impl CapabilityKeys {
    /// Read a PKCS#8 signing key and any additional raw verification keys.
    /// Key IDs are unique across the bundle, including the active key.
    pub fn parse(input: &str) -> Result<Self, AccessError> {
        let invalid = || AccessError::Invalid("invalid Ed25519 key configuration".into());
        let bundle: Bundle = serde_json::from_str(input).map_err(|_| invalid())?;
        let mut keys = Self::default();
        let mut add = |kid: &str, raw: &[u8]| {
            if kid.is_empty()
                || kid.len() > 64
                || !kid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || raw.len() != 32
                || keys
                    .verification
                    .insert(kid.to_owned(), DecodingKey::from_ed_der(raw))
                    .is_some()
            {
                return Err(invalid());
            }
            Ok(())
        };
        if let Some(m) = bundle.signing {
            let der = STANDARD.decode(m.key).map_err(|_| invalid())?;
            let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).map_err(|_| invalid())?;
            add(&m.kid, pair.public_key().as_ref())?;
            keys.signing = Some((m.kid, EncodingKey::from_ed_der(&der)));
        }
        for m in bundle.verification {
            add(&m.kid, &STANDARD.decode(m.key).map_err(|_| invalid())?)?;
        }
        if keys.verification.is_empty() {
            return Err(invalid());
        }
        Ok(keys)
    }

    #[must_use]
    pub fn signing_id(&self) -> Option<&str> {
        self.signing.as_ref().map(|(kid, _)| kid.as_str())
    }

    #[must_use]
    pub fn configured(&self) -> bool {
        !self.verification.is_empty()
    }

    pub fn sign(&self, claims: &AccessClaims) -> Result<String, AccessError> {
        if !token_crypto::ready() {
            return Err(no_provider());
        }
        let (kid, key) = self
            .signing
            .as_ref()
            .ok_or_else(|| AccessError::Invalid("no Ed25519 signing key".into()))?;
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(kid.clone());
        encode(&header, claims, key).map_err(|e| refusal(&e))
    }

    pub fn verify(&self, legacy: Option<&[u8]>, token: &str) -> Result<AccessClaims, AccessError> {
        if !token_crypto::ready() {
            return Err(no_provider());
        }
        let invalid = || AccessError::Invalid("invalid capability token".into());
        let signed = SignedToken::parse(token).ok_or_else(invalid)?;
        match signed.algorithm() {
            Algorithm::EdDSA => {
                let key = signed
                    .key_id()
                    .and_then(|id| self.verification.get(id))
                    .ok_or_else(invalid)?;
                let mut validation = Validation::new(Algorithm::EdDSA);
                validation.leeway = 0;
                let claims: AccessClaims =
                    signed.claims(key, validation).map_err(|e| refusal(&e))?;
                if !claims.jti.starts_with("app-")
                    && !claims.jti.starts_with("grant-")
                    && !claims.jti.starts_with("ed-")
                {
                    return Err(invalid());
                }
                Ok(claims)
            }
            Algorithm::HS256 if signed.key_id().is_none() => {
                let claims = super::verify(legacy.ok_or_else(invalid)?, token)?;
                if claims.jti.starts_with("app-")
                    || claims.jti.starts_with("grant-")
                    || claims.jti.starts_with("ed-")
                {
                    return Err(invalid());
                }
                Ok(claims)
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use serde_json::json;

    fn fixture(kid: &str) -> (CapabilityKeys, Vec<u8>) {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
        let input = json!({"signing":{"kid":kid,"key":STANDARD.encode(der.as_ref())}});
        (
            CapabilityKeys::parse(&input.to_string()).unwrap(),
            pair.public_key().as_ref().to_vec(),
        )
    }

    #[test]
    fn grant_ids_require_ed25519() {
        let (keys, _) = fixture("grant-signing");
        let secret = [42; 32];
        let claims = crate::prepare_claims(
            "principal",
            "tenant",
            1,
            vec![],
            vec!["query".into()],
            Some(vec![]),
            None,
            60,
            "grant-test".into(),
        )
        .unwrap();
        let issued = keys.sign(&claims).unwrap();
        let legacy = crate::mint(&secret, &claims).unwrap();
        let outcomes = (
            keys.verify(Some(&secret), &issued).is_ok(),
            keys.verify(Some(&secret), &legacy).is_ok(),
        );
        assert_eq!(outcomes, (true, false));
    }

    #[test]
    fn rollout_and_key_selection() {
        let (old, public) = fixture("before");
        let (mut next, _) = fixture("after");
        let secret = [42; 32];
        let claims = crate::prepare_claims(
            "app",
            "tenant",
            1,
            vec![],
            vec!["query".into()],
            Some(vec![]),
            None,
            60,
            "app-123".into(),
        )
        .unwrap();
        let original = old.sign(&claims).unwrap();
        assert!(
            next.verify(Some(&secret), &original).is_err(),
            "unknown kid"
        );
        assert!(
            crate::verify(&secret, &original).is_err(),
            "HS256-only replica"
        );
        let public_only = CapabilityKeys::parse(
            &json!({"verification":[{"kid":"before","key":STANDARD.encode(&public)}]}).to_string(),
        )
        .unwrap();
        assert!(public_only.sign(&claims).is_err());
        next.verification.extend(public_only.verification);
        let new = next.sign(&claims).unwrap();
        for t in [&original, &new] {
            let verified = next.verify(None, t).unwrap();
            assert_eq!(verified.rb, Some(vec![]));
            assert!(!crate::AccessCtx::from(verified).permits_runbook("support"));
        }
        let mut legacy = claims;
        legacy.jti = "tok-legacy".into();
        let hs = crate::mint(&secret, &legacy).unwrap();
        assert!(next.verify(Some(&secret), &hs).is_ok());
        let wrong = crate::mint(&public, &legacy).unwrap();
        assert!(next.verify(Some(&secret), &wrong).is_err());
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("before".into());
        let keyed = encode(&header, &legacy, &EncodingKey::from_secret(&secret)).unwrap();
        assert!(next.verify(Some(&secret), &keyed).is_err());
        let entry = json!({"kid":"before","key":STANDARD.encode(&public)});
        assert!(CapabilityKeys::parse(&json!({"verification":[entry,entry]}).to_string()).is_err());
        assert!(CapabilityKeys::parse(r#"{"signing":{"kid":"a","key":"invalid"}}"#).is_err());
    }
}
