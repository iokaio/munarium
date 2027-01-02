// SPDX-License-Identifier: Apache-2.0
//! One presentation of an issuer assertion authorizes at most one issuance.
//! Only verified, restricted metadata survives the exchange.
use super::*;
use crate::console_oidc::{Claims, Refusal};
use policy::{Policy, Principal, Rule};

type ApiResult<T> = std::result::Result<T, ApiError>;

fn denied() -> KernelError {
    KernelError::Forbidden("no matching application grant authority".into())
}
pub(super) fn proof_error(reason: Refusal) -> ApiError {
    if reason == Refusal::KeysUnavailable {
        return ApiError::Custom(crate::error::CustomError {
            slug: "issuer-keys-unavailable",
            status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
            code: tonic::Code::Unavailable,
            title: "issuer keys unavailable",
            detail: "cannot verify the identity token until the issuer keys are available".into(),
        });
    }
    KernelError::Unauthenticated(format!("identity proof refused ({})", reason.code())).into()
}

fn principal_id(
    tenant: &str,
    app: &str,
    kind: &str,
    issuer: Option<&str>,
    subject: &str,
) -> String {
    let bytes = json!([tenant, app, kind, issuer, subject]).to_string();
    format!("principal-{}", request_hash(bytes.as_bytes()))
}

/// One digest per token: its issuer and ID, or its signed input without one.
pub(super) fn proof_digest(issuer: &str, jti: &Value, raw: &str) -> Result<String> {
    let identity = match jti {
        Value::String(s) if text(s) => json!([issuer, "jti", s]),
        Value::Null => json!([
            issuer,
            "signed",
            raw.rsplit_once('.').ok_or_else(refused)?.0
        ]),
        _ => return Err(refused()),
    };
    Ok(request_hash(identity.to_string().as_bytes()))
}

pub(super) struct Grant<'a> {
    pub kind: &'static str,
    pub uid: String,
    pub subject: String,
    pub issuer: Option<String>,
    pub owner: Option<&'a str>,
    pub proof: Option<String>,
    pub rule: &'a Rule,
    pub policy: &'a Policy,
    claims: Option<Claims>,
}

impl<'a> Grant<'a> {
    pub async fn prepare(
        state: &'a AppState,
        key: &VerifiedKey<'_>,
        request: &GrantRequest,
    ) -> ApiResult<Self> {
        let policy = state
            .grant_policies
            .get()
            .ok_or_else(denied)?
            .get(key.tenant)?;
        let rule = policy.rules.get(&request.rule_id).ok_or_else(denied)?;
        if key.app != rule.application_id || rule.purpose != request.purpose {
            return Err(denied().into());
        }
        let (kind, subject, issuer, owner, proof, claims) = match &rule.principal {
            Principal::User { issuer, .. } => {
                if key.mode.as_deref() != Some("user") {
                    return Err(denied().into());
                }
                let raw = request.identity_token.as_deref().ok_or_else(refused)?;
                let verifier = policy.issuers.get(issuer).ok_or_else(denied)?;
                let c = verifier.verify_grant(raw).await.map_err(proof_error)?;
                if !text(&c.sub) {
                    return Err(refused().into());
                }
                let proof = proof_digest(issuer, &c.jti, raw)?;
                (
                    "user",
                    c.sub.clone(),
                    Some(issuer.clone()),
                    None,
                    Some(proof),
                    Some(c),
                )
            }
            Principal::Service {
                service_id, owner, ..
            } => {
                if key.mode.as_deref() != Some("service") || request.identity_token.is_some() {
                    return Err(denied().into());
                }
                (
                    "service",
                    service_id.clone(),
                    None,
                    Some(owner.as_str()),
                    None,
                    None,
                )
            }
        };
        let mut matches = policy
            .rules
            .values()
            .filter(|r| r.matches(key.app, &request.purpose, claims.as_ref()));
        if matches.next().is_none_or(|r| r.id != rule.id) || matches.next().is_some() {
            return Err(denied().into());
        }
        let uid = principal_id(key.tenant, key.app, kind, issuer.as_deref(), &subject);
        Ok(Self {
            kind,
            uid,
            subject,
            issuer,
            owner,
            proof,
            rule,
            policy,
            claims,
        })
    }

    pub async fn confirm(
        &self,
        tx: &mut PgConnection,
        key: &VerifiedKey<'_>,
        current: &Current,
        rights: &Rights<'_>,
    ) -> ApiResult<i64> {
        let now = munarium_store_pg::application_workloads::policy_time(
            tx,
            key.tenant,
            self.policy.revision,
            &self.policy.digest,
        )
        .await
        .map_err(storage("check_grant_policy"))?;
        let now = now.ok_or_else(denied)?;
        if current.revision != key.revision
            || !self.rule.rights().permits(rights)
            || !policy::read_scopes(rights.scopes)
            || rights.seconds > 900
        {
            return Err(denied().into());
        }
        if let Some(c) = &self.claims {
            c.check_grant_clock(now).map_err(proof_error)?;
        }
        if let Principal::Service {
            review_at,
            suspended,
            ..
        } = &self.rule.principal
        {
            if *suspended {
                return Err(KernelError::Forbidden("service identity suspended".into()).into());
            }
            if now + rights.seconds as i64 > *review_at {
                return Err(
                    KernelError::Forbidden("grant exceeds service review deadline".into()).into(),
                );
            }
        }
        Ok(now)
    }
}

/// The current rule must be the one that admitted the proof. A changed
/// registration or policy ends this grant even if the rights would still fit.
pub(super) fn permits(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    row: &store::Live<Registration>,
    rights: &Rights<'_>,
) -> bool {
    let Some(p) = state
        .grant_policies
        .get()
        .and_then(|p| p.get(&access.tenant_id).ok())
    else {
        return false;
    };
    let Some(rule) = row.grant_rule.as_deref().and_then(|id| p.rules.get(id)) else {
        return false;
    };
    let Some(subject) = row.grant_subject.as_deref() else {
        return false;
    };
    let app = row.application_id.as_str();
    let Some(kind) = row.grant_kind.as_deref() else {
        return false;
    };
    let issuer = row.grant_issuer.as_deref();
    if row.grant_revision != Some(p.revision)
        || row.policy_revision != Some(p.revision)
        || row.policy_digest.as_deref() != Some(p.digest.as_str())
        || row.application_revision != Some(row.current_revision)
        || rule.application_id != app
        || row.grant_purpose.as_deref() != Some(rule.purpose.as_str())
        || !rule.rights().permits(rights)
        || !policy::read_scopes(rights.scopes)
        || access.uid != principal_id(&access.tenant_id, app, kind, issuer, subject)
    {
        return false;
    }
    match (kind, row.registration.grant_kind, &rule.principal) {
        (
            "user",
            Some(GrantKind::User),
            Principal::User {
                issuer: expected,
                subject: selector,
                ..
            },
        ) => issuer == Some(expected.as_str()) && selector.as_ref().is_none_or(|s| s == subject),
        (
            "service",
            Some(GrantKind::Service),
            Principal::Service {
                service_id,
                review_at,
                suspended,
                ..
            },
        ) => !*suspended && service_id == subject && *review_at > row.now_seconds,
        _ => false,
    }
}
