// SPDX-License-Identifier: Apache-2.0
//! Validated issuer mappings and service identities. Replicas share the active
//! revision. Reading local policy alone is never sufficient to issue or use.
use super::*;
use crate::console_oidc::{Claims, Verifier, WorkloadIssuer};
use munarium_providers::outbound::OutboundPolicy;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tenant {
    tenant: String,
    revision: i64,
    rules: Vec<Value>,
    #[serde(default)]
    workloads: Vec<WorkloadRule>,
}

/// One issuer whose tokens can take the place of an application key. The
/// binding of a workload to an application is a separate management action.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadRule {
    issuer: String,
    /// Must contain the installation ID of this database.
    audience: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    jwks_url: Option<String>,
    /// `sub`, or a JSON pointer to a signed claim that is never given to a
    /// second workload.
    stable_id: String,
    #[serde(default = "ten_minutes")]
    max_age_secs: i64,
    #[serde(default = "one")]
    uses_per_token: i32,
}
/// No setting accepts an older token. Used proofs are kept for as long.
pub(super) const MAX_WORKLOAD_AGE: i64 = 3600;
fn ten_minutes() -> i64 {
    600
}
fn one() -> i32 {
    1
}

impl WorkloadRule {
    fn valid(&self) -> bool {
        // The caller of the AWS token service chooses `request_tags`.
        let chosen_by_caller = self.stable_id.split('/').any(|part| part == "request_tags");
        text(&self.audience)
            && text(&self.stable_id)
            && (self.stable_id == "sub" || self.stable_id.starts_with('/'))
            && !chosen_by_caller
            && (60..=MAX_WORKLOAD_AGE).contains(&self.max_age_secs)
            && (1..=5).contains(&self.uses_per_token)
    }
}

pub(super) struct Workloads {
    pub issuer: Arc<WorkloadIssuer>,
    pub stable_id: String,
    pub max_age: i64,
    pub uses: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    pub id: String,
    pub application_id: String,
    pub purpose: String,
    scopes: Vec<String>,
    access_level: i32,
    compartments: Vec<String>,
    runbooks: Vec<String>,
    max_ttl_secs: u64,
    pub principal: Principal,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Principal {
    User {
        issuer: String,
        audience: String,
        jwks_url: Option<String>,
        subject: Option<String>,
        group: Option<String>,
    },
    Service {
        service_id: String,
        owner: String,
        review_at: i64,
        suspended: bool,
    },
}

pub(super) fn read_scopes(scopes: &[String]) -> bool {
    !scopes.is_empty()
        && !munarium_access::requires_named_person(scopes)
        && scopes.iter().all(|s| {
            matches!(
                s.as_str(),
                munarium_access::SCOPE_QUERY | munarium_access::SCOPE_EVIDENCE_READ
            )
        })
}

impl Rule {
    pub fn rights(&self) -> Rights<'_> {
        Rights {
            scopes: &self.scopes,
            level: self.access_level,
            compartments: &self.compartments,
            runbooks: &self.runbooks,
            seconds: self.max_ttl_secs,
        }
    }
    pub fn matches(&self, app: &str, purpose: &str, claims: Option<&Claims>) -> bool {
        self.application_id == app
            && self.purpose == purpose
            && match (&self.principal, claims) {
                (
                    Principal::User {
                        issuer,
                        subject,
                        group,
                        ..
                    },
                    Some(c),
                ) => {
                    &c.iss == issuer
                        && (subject.as_ref() == Some(&c.sub)
                            || group
                                .as_ref()
                                .is_some_and(|g| !c.groups_overage() && c.groups.contains(g)))
                }
                (Principal::Service { .. }, None) => true,
                _ => false,
            }
    }
}

pub(super) struct Policy {
    pub revision: i64,
    pub digest: String,
    pub rules: BTreeMap<String, Rule>,
    pub issuers: BTreeMap<String, Verifier>,
    pub workloads: BTreeMap<String, Workloads>,
}

#[derive(Default)]
pub(crate) struct Policies(BTreeMap<String, Policy>);

type ConfigResult<T> = std::result::Result<T, String>;
fn label(value: &str) -> &str {
    if value.len() <= 100
        && !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        value
    } else {
        "<invalid>"
    }
}

impl Policies {
    pub(crate) fn load(outbound: &OutboundPolicy) -> ConfigResult<Option<Self>> {
        let Some(path) = std::env::var_os("MUNARIUM_GRANT_POLICY_FILE") else {
            return Ok(None);
        };
        let source =
            std::fs::read_to_string(path).map_err(|_| "cannot read MUNARIUM_GRANT_POLICY_FILE")?;
        Self::parse(&source, outbound).map(Some)
    }

    pub(crate) fn parse(source: &str, outbound: &OutboundPolicy) -> ConfigResult<Self> {
        let tenants: Vec<Tenant> =
            serde_json::from_str(source).map_err(|_| "invalid MUNARIUM_GRANT_POLICY_FILE")?;
        let mut policies = Self::default();
        let mut bindings = BTreeMap::new();
        let mut workload_audiences = BTreeSet::new();
        for t in tenants {
            let tenant = label(&t.tenant);
            let diagnostic = crate::logging::tenant(tenant).unwrap_or_else(|| "<redacted>".into());
            if tenant == "<invalid>" || t.revision <= 0 || policies.0.contains_key(tenant) {
                return Err(format!(
                    "invalid or repeated grant policy for tenant {diagnostic}"
                ));
            }
            let mut policy = Policy {
                revision: t.revision,
                // A file without workloads keeps the digest it always had.
                digest: request_hash(
                    &if t.workloads.is_empty() {
                        serde_json::to_vec(&t.rules)
                    } else {
                        serde_json::to_vec(&json!({"rules":t.rules,"workloads":t.workloads}))
                    }
                    .map_err(|_| "invalid grant rules")?,
                ),
                rules: BTreeMap::new(),
                issuers: BTreeMap::new(),
                workloads: BTreeMap::new(),
            };
            for (i, value) in t.rules.into_iter().enumerate() {
                let id = label(value["id"].as_str().unwrap_or(""));
                let error =
                    format!("invalid grant policy for tenant {diagnostic}, rule {id} at index {i}");
                if id == "<invalid>" || policy.rules.contains_key(id) {
                    return Err(error);
                }
                let rule: Rule = serde_json::from_value(value).map_err(|_| error.clone())?;
                if !text(&rule.application_id)
                    || !text(&rule.purpose)
                    || !read_scopes(&rule.scopes)
                    || rule.access_level < 0
                    || !(1..=900).contains(&rule.max_ttl_secs)
                    || !rule
                        .compartments
                        .iter()
                        .chain(&rule.runbooks)
                        .all(|s| text(s))
                {
                    return Err(error);
                }
                match &rule.principal {
                    Principal::User {
                        issuer,
                        audience,
                        jwks_url,
                        subject,
                        group,
                    } => {
                        if !text(audience)
                            || subject.is_some() == group.is_some()
                            || !subject.as_ref().or(group.as_ref()).is_some_and(|s| text(s))
                        {
                            return Err(error);
                        }
                        let binding = bindings
                            .entry((issuer.clone(), audience.clone()))
                            .or_insert_with(|| (t.tenant.clone(), jwks_url.clone()));
                        if binding.0 != t.tenant || &binding.1 != jwks_url {
                            return Err(error);
                        }
                        if let Some(v) = policy.issuers.get(issuer) {
                            if v.audience != *audience {
                                return Err(error);
                            }
                        } else {
                            let v = Verifier::new(
                                issuer.clone(),
                                audience.clone(),
                                jwks_url.clone(),
                                outbound,
                            )
                            .map_err(|_| error.clone())?;
                            v.require_secure_transport().map_err(|_| error.clone())?;
                            policy.issuers.insert(issuer.clone(), v);
                        }
                    }
                    Principal::Service {
                        service_id,
                        owner,
                        review_at,
                        ..
                    } => {
                        if !text(service_id)
                            || !text(owner)
                            || service_id == owner
                            || service_id == &rule.application_id
                            || chrono::DateTime::from_timestamp(*review_at, 0).is_none()
                        {
                            return Err(error);
                        }
                    }
                }
                policy.rules.insert(rule.id.clone(), rule);
            }
            for (i, w) in t.workloads.into_iter().enumerate() {
                let error = format!("invalid workload issuer for tenant {diagnostic} at index {i}");
                let audience = (w.issuer.clone(), w.audience.clone());
                if !w.valid()
                    || policy.workloads.contains_key(&w.issuer)
                    || !workload_audiences.insert(audience)
                {
                    return Err(error);
                }
                let verifier = Verifier::new(w.issuer.clone(), w.audience, w.jwks_url, outbound)
                    .map_err(|_| error.clone())?;
                verifier.require_secure_transport().map_err(|_| error)?;
                policy.workloads.insert(
                    w.issuer,
                    Workloads {
                        issuer: WorkloadIssuer::new(verifier),
                        stable_id: w.stable_id,
                        max_age: w.max_age_secs,
                        uses: w.uses_per_token,
                    },
                );
            }
            policies.0.insert(t.tenant, policy);
        }
        // A token for a person must never pass for a workload, or the reverse.
        if let Some((_, audience)) = workload_audiences.iter().find(|a| bindings.contains_key(a)) {
            return Err(format!(
                "audience {} is used for people and for workloads",
                label(audience)
            ));
        }
        Ok(policies)
    }

    pub(crate) async fn activate(&self, db: &sqlx::PgPool) -> Result<()> {
        let mut tx = db.begin().await.map_err(storage("begin_policy"))?;
        if self.0.values().any(|p| !p.workloads.is_empty()) {
            // Two databases cannot see each other's used tokens. An audience
            // that names this one cannot belong to another installation.
            let installation = munarium_store_pg::application_workloads::installation(&mut *tx)
                .await
                .map_err(storage("read_installation"))?
                .to_string();
            for (tenant, p) in &self.0 {
                if let Some(issuer) = p
                    .workloads
                    .values()
                    .position(|w| !w.issuer.audience().contains(&installation))
                {
                    return Err(KernelError::InvalidInput(format!(
                        "workload issuer {issuer} (in alphabetical order) of tenant {} needs an audience that contains the installation ID {installation}",
                        crate::logging::tenant(tenant).as_deref().unwrap_or("<redacted>")
                    )));
                }
            }
        }
        for (tenant, p) in &self.0 {
            let changed=sqlx::query("INSERT INTO application_grant_policies(tenant_id,revision,digest)
                VALUES($1,$2,$3) ON CONFLICT (tenant_id) DO UPDATE SET revision=EXCLUDED.revision,digest=EXCLUDED.digest
                WHERE application_grant_policies.revision < EXCLUDED.revision
                   OR (application_grant_policies.revision=EXCLUDED.revision AND application_grant_policies.digest=EXCLUDED.digest)")
                .bind(tenant).bind(p.revision).bind(&p.digest).execute(&mut *tx).await.map_err(storage("activate_policy"))?;
            if changed.rows_affected() != 1 {
                return Err(KernelError::InvalidInput(format!(
                    "stale or inconsistent grant policy for tenant {}",
                    crate::logging::tenant(tenant)
                        .as_deref()
                        .unwrap_or("<redacted>")
                )));
            }
        }
        tx.commit().await.map_err(storage("commit_policy"))
    }

    pub(super) fn get(&self, tenant: &str) -> Result<&Policy> {
        self.0
            .get(tenant)
            .ok_or_else(|| KernelError::Forbidden("no current grant policy".into()))
    }
}
