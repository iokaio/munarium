// SPDX-License-Identifier: Apache-2.0
//! The rights of the person who started an evaluation, read again before
//! each question, also by another Server and after a sign-out.
use crate::{
    console_oidc::Claims,
    console_sessions,
    dashboard::{approvals, AdminCtx, SignInKind},
    state::AppState,
};
use axum::http::HeaderMap;
use munarium_store_pg::evaluations as store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Starting an evaluation. It needs the right to issue tokens as well, because
/// the questions have the reach of a token with the chosen caller.
pub(crate) const START: &str = "evaluation.start";
const ISSUE: &str = "token.issue";

/// What decides about the rights. It is stored with the run and holds neither
/// a name nor a credential.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Starter {
    /// The claims that the operator mapping reads.
    Person { claims: Value },
    /// A salted digest of the management credential.
    Credential { salt: String, digest: String },
}

pub(crate) enum Denied {
    /// The rights could not be read now.
    Unavailable,
    Right(String),
}

fn denied(reason: &str) -> Denied {
    Denied::Right(reason.into())
}

impl Starter {
    /// The person behind this request, or why nobody can start a run with it.
    pub(crate) async fn of(
        state: &AppState,
        headers: &HeaderMap,
        admin: &AdminCtx,
    ) -> Result<Self, Denied> {
        if admin.bootstrap {
            return Err(denied(
                "the first sign-in credential cannot start an evaluation",
            ));
        }
        let pool = state.pg_pool().ok_or(Denied::Unavailable)?;
        let tenant = &admin.tenant.tenant_id;
        let session = async {
            match &admin.session {
                Some(id) => store::sign_in(pool, tenant, id)
                    .await
                    .map_err(|_| Denied::Unavailable),
                None => Ok(None),
            }
        };
        let Some(operator) = &admin.operator else {
            if let Some((digest, _)) = session.await? {
                let salt = admin.session.clone().unwrap_or_default();
                return Ok(Self::Credential { salt, digest });
            }
            let salt = uuid::Uuid::new_v4().simple().to_string();
            let credential = crate::dashboard::admin_credential(state, headers);
            let digest = console_sessions::bound_digest(&admin.tenant, &salt, &credential);
            return Ok(Self::Credential { salt, digest });
        };
        let proxy = state.console.proxy.as_ref().ok_or(Denied::Unavailable)?;
        let mut claims = if operator.sign_in == SignInKind::Oidc {
            session.await?.and_then(|(_, claims)| claims)
        } else {
            match &admin.operator_token {
                Some(token) => proxy
                    .verifier
                    .verify(token.expose())
                    .await
                    .ok()
                    .map(|claims| claims.mapping_inputs(&proxy.verifier.audience)),
                None => None,
            }
        }
        .ok_or_else(|| denied("the sign-in names no person"))?;
        if let Some(claims) = claims.as_object_mut() {
            claims.remove("name");
        }
        Ok(Self::Person { claims })
    }

    /// Whether the person still holds both rights in this tenant.
    pub(crate) async fn check(&self, state: &AppState, tenant: &str) -> Result<(), Denied> {
        if approvals::listed(state, ISSUE) {
            return Err(denied(
                "this deployment requires two people to issue a token, so no evaluation can run",
            ));
        }
        let lost = || denied("the person who started the run no longer has the rights for it");
        match self {
            Self::Credential { salt, digest } => {
                console_sessions::current_authority(state, salt, digest)
                    .filter(|ctx| ctx.tenant_id == tenant)
                    .filter(|ctx| ctx.disabled_mode || ctx.role == crate::config::ServerRole::Mgmt)
                    .map(drop)
                    .ok_or_else(lost)
            }
            Self::Person { claims } => {
                let proxy = state.console.proxy.as_ref().ok_or_else(lost)?;
                if claims["aud"] != proxy.verifier.audience
                    || claims["iss"] != proxy.verifier.issuer
                {
                    return Err(lost());
                }
                let claims: Claims = serde_json::from_value(claims.clone()).map_err(|_| lost())?;
                let (ctx, operator) = crate::sign_in_settings::resolve(state, proxy, &claims)
                    .await
                    .map_err(|refusal| match refusal {
                        crate::console_identity::MappingRefusal::Unavailable => Denied::Unavailable,
                        _ => lost(),
                    })?;
                if ctx.tenant_id == tenant
                    && operator.role.allows_action(START)
                    && operator.role.allows_action(ISSUE)
                {
                    Ok(())
                } else {
                    Err(lost())
                }
            }
        }
    }
}
