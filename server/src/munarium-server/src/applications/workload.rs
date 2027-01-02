// SPDX-License-Identifier: Apache-2.0
//! A cloud workload signs in with the identity token of its platform in the
//! place of an application key. Everything after that is the same exchange.
use super::*;
use crate::console_oidc::{claimed_identity, WorkloadToken};
use munarium_store_pg::application_workloads as store;

type ApiResult<T> = std::result::Result<T, ApiError>;

/// What admitted this request, kept for the check under the lock.
pub(super) struct Proof<'a> {
    policy: &'a policy::Policy,
    rule: &'a policy::Workloads,
    token: WorkloadToken,
    digest: String,
}

/// Subjects that a later workload of the same name receives again.
fn reusable(subject: &str) -> bool {
    subject.starts_with("system:serviceaccount:") || subject.starts_with("arn:")
}

/// `None` when the bearer is no token of an issuer configured for this
/// tenant. It is then refused like any other unknown key.
pub(super) async fn read<'a>(
    state: &'a AppState,
    bearer: &str,
    tenant: &'a str,
    app: &'a str,
) -> ApiResult<Option<VerifiedKey<'a>>> {
    let Some(policy) = state.grant_policies.get().and_then(|p| p.get(tenant).ok()) else {
        return Ok(None);
    };
    if policy.workloads.is_empty() {
        return Ok(None);
    }
    let Some((issuer, subject)) = claimed_identity(bearer) else {
        return Ok(None);
    };
    let Some(rule) = policy.workloads.get(&issuer) else {
        return Ok(None);
    };
    // First the signature, for every subject. Nobody can then learn from the
    // answer which identities are bound or in which state they are. The
    // issuer shares its key fetches, so this cannot cause more of them.
    let verified = rule.issuer.verify(bearer, rule.max_age).await;
    let db = pool(state)?;
    let found = store::find(db, tenant, app, &issuer, &subject)
        .await
        .map_err(storage("read_workload"))?;
    let refuse = |event: &'static str| {
        let found = found.as_ref();
        async move {
            let Some(found) = found else { return Ok(()) };
            let workload = found.workload_id.as_deref();
            count_key_refusal(db, tenant, app, found.revision, event, workload).await
        }
    };
    let token = match verified {
        Ok(token) => token,
        Err(reason) => {
            refuse("workload_refused_proof").await?;
            tracing::info!(reason = reason.code(), "workload identity token refused");
            use crate::console_oidc::Refusal;
            return Err(match reason {
                // The caller has not shown that it holds the identity.
                Refusal::Invalid | Refusal::Algorithm | Refusal::UnknownKey => refused().into(),
                reason => grant::proof_error(reason),
            });
        }
    };
    let bound = found
        .as_ref()
        .and_then(|found| Some((found, found.workload_id.clone()?, found.stable_id.clone()?)));
    let Some((found, workload_id, stable_id)) = bound else {
        refuse("exchange_refused_unknown").await?;
        return Err(refused().into());
    };
    if let Err(error) = active(
        found.unbound,
        found.binding_expired,
        &found.state,
        found.expired,
    ) {
        refuse(refusal_event(&error)).await?;
        return Err(rest::promote_auth_error(error));
    }
    let text_claim = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    let same_workload = if rule.stable_id == "sub" {
        subject == stable_id
    } else {
        text_claim(token.claims.pointer(&rule.stable_id)).as_ref() == Some(&stable_id)
    };
    // Some platforms name the client here. An unexpected one is refused.
    let party = text_claim(token.claims.get("azp"));
    let same_party = match &found.authorized_party {
        Some(expected) => party.as_ref() == Some(expected),
        None => token
            .claims
            .get("azp")
            .is_none_or(|azp| azp.is_null() || azp.as_str() == Some(rule.issuer.audience())),
    };
    if !same_workload || !same_party {
        refuse("workload_refused_changed").await?;
        return Err(KernelError::Unauthenticated(
            "identity proof refused (workload_changed)".into(),
        )
        .into());
    }
    let digest = grant::proof_digest(&issuer, &token.claims["jti"], bearer)?;
    Ok(Some(VerifiedKey {
        tenant,
        app,
        key_id: workload_id.into(),
        credential: Credential::Workload(Proof {
            policy,
            rule,
            token,
            digest,
        }),
        mode: found.mode.clone(),
        revision: found.revision,
    }))
}

impl Proof<'_> {
    /// Repeat the checks that time or another replica can have changed. The
    /// caller holds the registration lock.
    pub async fn recheck(
        &self,
        tx: &mut PgConnection,
        tenant: &str,
        workload: &str,
    ) -> ApiResult<(bool, bool)> {
        let binding = store::state(&mut *tx, tenant, workload)
            .await
            .map_err(storage("recheck_workload"))?
            .ok_or_else(refused)?;
        let now = store::policy_time(tx, tenant, self.policy.revision, &self.policy.digest)
            .await
            .map_err(storage("check_workload_policy"))?
            .ok_or_else(|| KernelError::Forbidden("no current workload policy".into()))?;
        self.token
            .check_clock(now, self.rule.max_age)
            .map_err(grant::proof_error)?;
        Ok(binding)
    }

    /// Use up this token. The caller issues in the same transaction.
    pub async fn consume(
        &self,
        tx: &mut PgConnection,
        tenant: &str,
        workload: &str,
    ) -> Result<bool> {
        store::use_proof(
            tx,
            tenant,
            workload,
            &self.digest,
            self.rule.uses,
            self.token.issued_at + policy::MAX_WORKLOAD_AGE,
        )
        .await
        .map_err(storage("use_workload_proof"))
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkloadBinding {
    /// Issuer of the identity token, as in the tenant's workload settings.
    issuer: String,
    /// Exact `sub` of the token. There are no patterns.
    subject: String,
    /// The ID that the platform never gives to a second workload, taken from
    /// the claim that the workload settings name.
    stable_id: String,
    /// The `azp` claim when the platform sets one.
    #[serde(skip_serializing_if = "Option::is_none")]
    authorized_party: Option<String>,
    /// Unix seconds, not later than the review deadline.
    expires_at: i64,
}

impl WorkloadBinding {
    pub(super) fn expires_at(&self) -> i64 {
        self.expires_at
    }

    pub(super) async fn bind(
        &self,
        tx: &mut PgConnection,
        tenant: &str,
        app: &str,
        registration: &Registration,
    ) -> Result<(String, Option<String>)> {
        let fields = [&self.issuer, &self.subject, &self.stable_id];
        if !fields
            .into_iter()
            .chain(&self.authorized_party)
            .all(|s| text(s))
            || self.expires_at <= chrono::Utc::now().timestamp()
            || self.expires_at > registration.expires_at
        {
            return Err(invalid());
        }
        let explain = |why: &str| KernelError::InvalidInput(why.into());
        if self.subject.contains('*') {
            return Err(explain("a workload subject is exact and has no pattern"));
        }
        if self.subject == self.stable_id && reusable(&self.subject) {
            return Err(explain(
                "the platform can give this subject to another workload, so stable_id needs the value of another claim",
            ));
        }
        let workload = id("workload");
        let binding = store::Binding {
            issuer: &self.issuer,
            subject: &self.subject,
            stable_id: &self.stable_id,
            authorized_party: self.authorized_party.as_deref(),
            expires_at: self.expires_at,
        };
        match store::bind(tx, tenant, app, &workload, &binding)
            .await
            .map_err(storage("bind_workload"))?
        {
            store::Bound::Done(replaced) => Ok((workload, replaced)),
            store::Bound::OtherApplication => Err(explain(
                "this workload identity is bound to another application",
            )),
            store::Bound::TooMany => Err(explain("two workloads are already bound")),
        }
    }
}
