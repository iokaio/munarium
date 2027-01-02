// SPDX-License-Identifier: Apache-2.0
//! The shared Server/Matrix operator mapping format and Server's reload policy.

use crate::config::StaticRole;
use crate::console_oidc::Claims;
use crate::dashboard::{ConsoleRole, Operator, SignInKind};
use crate::state::TenantCtx;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::SystemTime;
use tokio::sync::Mutex;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Selector {
    Subject(String),
    Oid(String),
    Group(String),
    Role(String),
}

impl Selector {
    fn parts(&self) -> (&str, &str) {
        match self {
            Self::Subject(value) => ("subject", value),
            Self::Oid(value) => ("oid", value),
            Self::Group(value) => ("group", value),
            Self::Role(value) => ("role", value),
        }
    }

    fn matches(&self, claims: &Claims) -> bool {
        let value = self.parts().1.trim();
        match self {
            Self::Subject(_) => claims.sub == value,
            Self::Oid(_) => claims.oid.as_deref() == Some(value),
            Self::Group(_) => !claims.groups_overage() && claims.groups.iter().any(|g| g == value),
            Self::Role(_) => claims.roles.iter().any(|r| r == value),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(rename = "match")]
    selector: Selector,
    issuer: Option<String>,
    tenant: String,
    server: Option<String>,
    #[serde(skip)]
    grant: Option<ConsoleRole>,
    #[serde(default)]
    matrix: Vec<String>,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleDefinition {
    name: String,
    permissions: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    version: u32,
    #[serde(default)]
    roles: Vec<RoleDefinition>,
    #[serde(default)]
    approvals: Vec<String>,
    #[serde(default)]
    operators: Vec<Rule>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MappingRefusal {
    NotMapped,
    GroupsOverage,
    Ambiguous,
    /// The present file grants access that two people have not approved.
    NotApproved,
    /// The approved content could not be read.
    Unavailable,
}

impl MappingRefusal {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NotMapped => "operator_not_mapped",
            Self::GroupsOverage => "groups_overage",
            Self::Ambiguous => "operator_mapping_ambiguous",
            Self::NotApproved => "operator_not_approved",
            Self::Unavailable => "sign_in_settings_unavailable",
        }
    }
}

impl Mapping {
    fn parse(bytes: &[u8]) -> Option<Self> {
        serde_saphyr::from_str::<Self>(std::str::from_utf8(bytes).ok()?)
            .ok()?
            .checked()
    }

    /// What decides about sign-in, in one order and without notes, Matrix
    /// grants and roles that no rule uses.
    fn content(&self) -> Value {
        let rules: Vec<_> = self
            .operators
            .iter()
            .filter(|r| r.server.is_some())
            .collect();
        let mut operators: Vec<Value> = rules
            .iter()
            .map(|rule| {
                let (kind, value) = rule.selector.parts();
                json!({"match": {(kind): value.trim()}, "issuer": rule.issuer.as_deref().map(str::trim),
                    "tenant": rule.tenant, "server": rule.server})
            })
            .collect();
        operators.sort_by_cached_key(Value::to_string);
        operators.dedup();
        let roles: BTreeMap<_, _> = self
            .roles
            .iter()
            .filter(|role| rules.iter().any(|r| r.server.as_ref() == Some(&role.name)))
            .map(|role| (&role.name, role.permissions.iter().collect::<BTreeSet<_>>()))
            .collect();
        json!({"version": 1, "operators": operators,
            "approvals": self.approvals.iter().collect::<BTreeSet<_>>(),
            "roles": roles.iter().map(|(name, permissions)| json!({"name": name, "permissions": permissions}))
                .collect::<Vec<_>>()})
    }

    pub(crate) fn from_content(content: &Value) -> Option<Self> {
        Self::deserialize(content).ok()?.checked()
    }

    fn checked(self) -> Option<Self> {
        let mut map = self;
        if map.version != 1 {
            return None;
        }
        let mut names = BTreeSet::new();
        for key in &map.approvals {
            if !crate::dashboard::approvals::ACTIONS.contains(&key.as_str()) || !names.insert(key) {
                return None;
            }
        }
        let mut roles = BTreeMap::from([("view", ConsoleRole::View), ("mgmt", ConsoleRole::Mgmt)]);
        for definition in &map.roles {
            let name = definition.name.as_str();
            if name.is_empty()
                || name.trim() != name
                || name.chars().any(char::is_control)
                || matches!(name, "ro" | "rw")
                || roles
                    .insert(name, ConsoleRole::named(&definition.permissions)?)
                    .is_some()
            {
                return None;
            }
        }
        for rule in &mut map.operators {
            if let Some(name) = rule.server.as_deref() {
                rule.grant = Some(*roles.get(name)?);
            }
            rule.tenant = rule.tenant.trim().to_owned();
            if rule.tenant.is_empty()
                || rule.selector.parts().1.trim().is_empty()
                || rule.matrix.iter().any(|r| StaticRole::parse(r).is_none())
            {
                return None;
            }
        }
        Some(map)
    }

    fn grants<'a>(&'a self, claims: &'a Claims) -> impl Iterator<Item = (&'a str, ConsoleRole)> {
        self.operators
            .iter()
            .filter(|rule| {
                rule.issuer
                    .as_deref()
                    .is_none_or(|i| i.trim() == claims.iss)
                    && rule.selector.matches(claims)
            })
            .filter_map(|rule| Some((rule.tenant.as_str(), rule.grant?)))
    }

    /// Whether a rule for this person names the permission. `mgmt` holds
    /// every permission and names none.
    fn names(&self, claims: &Claims, key: &str) -> bool {
        self.grants(claims)
            .any(|(_, role)| matches!(role, ConsoleRole::Custom(_)) && role.allows_action(key))
    }

    /// Both contents must place the person in the same tenant. The person
    /// then has the permissions that both give.
    pub(crate) fn resolve_with(
        &self,
        approved: Option<&Self>,
        claims: &Claims,
    ) -> Result<(TenantCtx, Operator), MappingRefusal> {
        let (mut ctx, mut operator) = self.resolve(claims)?;
        if let Some(approved) = approved {
            let (tenant, before) = approved
                .resolve(claims)
                .map_err(|_| MappingRefusal::NotApproved)?;
            if tenant.tenant_id != ctx.tenant_id {
                return Err(MappingRefusal::NotApproved);
            }
            operator.role = operator.role.intersection(before.role);
            ctx.role = operator.role.server_role();
        }
        Ok((ctx, operator))
    }

    fn resolve(&self, claims: &Claims) -> Result<(TenantCtx, Operator), MappingRefusal> {
        let mut grant: Option<(&str, ConsoleRole)> = None;
        for (rule_tenant, role) in self.grants(claims) {
            grant = Some(match grant {
                Some((tenant, _)) if tenant != rule_tenant => {
                    return Err(MappingRefusal::Ambiguous)
                }
                Some((tenant, current)) => (tenant, current.union(role)),
                None => (rule_tenant, role),
            });
        }
        let (tenant, role) = grant.ok_or(if claims.groups_overage() {
            MappingRefusal::GroupsOverage
        } else {
            MappingRefusal::NotMapped
        })?;
        let ctx = TenantCtx {
            tenant_id: tenant.to_owned(),
            role: role.server_role(),
            disabled_mode: false,
        };
        let display = claims.display();
        let operator = Operator {
            issuer: claims.iss.clone(),
            subject: claims.sub.clone(),
            display,
            role,
            sign_in: SignInKind::Proxy,
        };
        Ok((ctx, operator))
    }
}

#[derive(Debug)]
pub(crate) struct IdentityMap {
    // Deployment policy is fixed at startup. Only operator grants reload.
    pub(crate) approvals: Vec<String>,
    path: PathBuf,
    loaded: Mutex<Loaded>,
}

#[derive(Debug)]
struct Loaded {
    bytes: Vec<u8>,
    modified: Option<SystemTime>,
    map: Mapping,
    reload_failed: bool,
}

const MAX_MAP_BYTES: usize = 1024 * 1024;

impl IdentityMap {
    pub(crate) fn open(path: PathBuf) -> Result<Self, String> {
        use std::io::Read;
        let error = || "MUNARIUM_CONSOLE_IDENTITY_MAP_FILE is unreadable or invalid".to_string();
        let file = std::fs::File::open(&path).map_err(|_| error())?;
        let modified = file.metadata().and_then(|m| m.modified()).ok();
        let mut bytes = Vec::new();
        file.take(MAX_MAP_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error())?;
        let map = Mapping::parse(&bytes)
            .filter(|_| bytes.len() <= MAX_MAP_BYTES)
            .ok_or_else(error)?;
        Ok(Self {
            path,
            approvals: map.approvals.clone(),
            loaded: Mutex::new(Loaded {
                bytes,
                modified,
                map,
                reload_failed: false,
            }),
        })
    }

    async fn refresh(&self) -> tokio::sync::MutexGuard<'_, Loaded> {
        use tokio::io::AsyncReadExt;
        let mut loaded = self.loaded.lock().await;
        let read = async {
            let file = tokio::fs::File::open(&self.path).await.ok()?;
            let modified = file.metadata().await.ok()?.modified().ok();
            let mut bytes = Vec::new();
            file.take(MAX_MAP_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
            (bytes.len() <= MAX_MAP_BYTES).then_some((bytes, modified))
        }
        .await;
        if let Some((bytes, modified)) = read {
            if bytes == loaded.bytes {
                loaded.modified = modified;
                loaded.reload_failed = false;
                return loaded;
            }
            if let Some(map) = Mapping::parse(&bytes) {
                *loaded = Loaded {
                    bytes,
                    modified,
                    map,
                    reload_failed: false,
                };
                return loaded;
            }
        }
        if !loaded.reload_failed {
            tracing::warn!(
                reason = "identity_map_reload_failed",
                "console identity mapping reload failed"
            );
        }
        loaded.reload_failed = true;
        loaded
    }

    pub(crate) async fn resolve(
        &self,
        claims: &Claims,
        approved: Option<&Mapping>,
    ) -> Result<(TenantCtx, Operator), MappingRefusal> {
        self.refresh().await.map.resolve_with(approved, claims)
    }

    /// The part of the present file that decides about sign-in. The list of
    /// approvals is the one this process started with.
    pub(crate) async fn content(&self) -> Value {
        let mut content = self.refresh().await.map.content();
        content["approvals"] = json!(self.approvals.iter().collect::<BTreeSet<_>>());
        content
    }

    pub(crate) async fn allows_approval(
        &self,
        tenant: &str,
        action: &str,
        participants: &[(&Claims, &str)],
        approved: Option<&Mapping>,
    ) -> bool {
        let loaded = self.refresh().await;
        // These settings belong to the whole deployment, so the permission
        // has to be given by name.
        let by_name = |claims: &Claims| {
            action != crate::sign_in_settings::KEY
                || std::iter::once(&loaded.map)
                    .chain(approved)
                    .all(|map| map.names(claims, action))
        };
        !loaded.reload_failed
            && participants.iter().all(|(claims, decision)| {
                by_name(claims)
                    && loaded
                        .map
                        .resolve_with(approved, claims)
                        .is_ok_and(|(ctx, op)| {
                            ctx.tenant_id == tenant
                                && op.role.allows_action(action)
                                && op.role.allows_action(decision)
                        })
            })
    }

    pub(crate) async fn reload_failed(&self) -> bool {
        self.refresh().await.reload_failed
    }

    pub(crate) async fn summary(
        &self,
        tenant: &str,
        approved: Option<&Mapping>,
    ) -> (Option<SystemTime>, bool, Vec<Vec<String>>) {
        let loaded = self.refresh().await;
        let waits = |rule: &Rule| {
            approved.is_some_and(|map| {
                rule.server.is_some()
                    && !map.operators.iter().any(|known| {
                        known.selector.parts()
                            == (rule.selector.parts().0, rule.selector.parts().1.trim())
                            && known.issuer.as_deref() == rule.issuer.as_deref().map(str::trim)
                            && known.tenant == rule.tenant
                            && known
                                .grant
                                .zip(rule.grant)
                                .is_some_and(|(a, b)| a.intersection(b) == b)
                    })
            })
        };
        let rules = loaded
            .map
            .operators
            .iter()
            .filter(|rule| rule.tenant == tenant)
            .map(|rule| {
                let (key, value) = rule.selector.parts();
                vec![
                    format!("{key}: {value}"),
                    rule.issuer.clone().unwrap_or_default(),
                    format!(
                        "{}{}",
                        rule.server.as_deref().unwrap_or_default(),
                        if waits(rule) {
                            " (not fully approved)"
                        } else {
                            ""
                        }
                    ),
                    rule.note.clone().unwrap_or_default(),
                ]
            })
            .collect();
        (loaded.modified, loaded.reload_failed, rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerRole;

    const MAP: &str = r#"
version: 1
operators:
  - match: {subject: local-a}
    tenant: a
    server: view
    matrix: [mgmt]
  - match: {role: writer}
    tenant: a
    server: mgmt
  - match: {oid: stable-b}
    tenant: b
    server: view
  - match: {group: owners}
    tenant: a
    server: mgmt
  - match: {subject: matrix-only}
    tenant: c
    matrix: [rw]
"#;

    fn claims(fields: serde_json::Value) -> Claims {
        let mut fields = fields.as_object().unwrap().clone();
        fields.insert("iss".into(), json!("https://issuer.invalid"));
        fields.entry("sub").or_insert(json!("unmapped"));
        fields.entry("iat").or_insert(json!(1));
        serde_json::from_value(json!(fields)).unwrap()
    }

    const CUSTOM: &str = r#"
version: 1
roles:
  - name: auditor
    permissions: [audit.read]
  - name: issuer
    permissions: [tokens.read, token.issue]
operators:
  - match: {subject: local-a}
    tenant: a
    server: auditor
  - match: {group: issuers}
    tenant: a
    server: issuer
  - match: {oid: other}
    tenant: b
    server: auditor
"#;

    #[test]
    fn custom_roles_load_and_keep_one_tenant() {
        let map = Mapping::parse(CUSTOM.as_bytes()).expect("valid named console roles");
        let (tenant, _) = map
            .resolve(&claims(json!({"sub":"local-a","groups":["issuers"]})))
            .unwrap();
        assert_eq!(tenant.tenant_id, "a");
        assert_eq!(tenant.role, ServerRole::View);
        assert_eq!(
            map.resolve(&claims(json!({"sub":"local-a","oid":"other"})))
                .err(),
            Some(MappingRefusal::Ambiguous)
        );
    }

    #[tokio::test]
    async fn custom_roles_add_subject_group_directory_role_and_oid_grants() {
        let extended = format!(
            "{CUSTOM}
  - match: {{role: desk}}
    tenant: a
    server: analyst
  - match: {{oid: stable}}
    tenant: a
    server: helper
"
        )
        .replace(
            "operators:",
            "  - {name: analyst, permissions: [sessions.read]}
  - {name: helper, permissions: [reviews.read]}
operators:",
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, &extended).unwrap();
        let map = IdentityMap::open(path.clone()).unwrap();
        let fields = claims(
            json!({"sub":"local-a", "groups":["issuers"], "roles":["desk"], "oid":"stable"}),
        );
        let (_, op) = map.resolve(&fields, None).await.unwrap();
        let expected = ConsoleRole::named(
            &[
                "audit.read",
                "tokens.read",
                "token.issue",
                "sessions.read",
                "reviews.read",
            ]
            .map(String::from),
        )
        .unwrap();
        assert_eq!(op.role, expected);
        std::fs::write(&path, extended.replace("audit.read", "unknown.read")).unwrap();
        assert_eq!(map.resolve(&fields, None).await.unwrap().1.role, expected);
        assert!(map.reload_failed().await);
        let mut overage = claims(json!({"sub":"local-a", "groups":["issuers"], "hasgroups":true}));
        assert_eq!(
            map.resolve(&overage, None).await.unwrap().1.role,
            ConsoleRole::named(&["audit.read".to_string()]).unwrap()
        );
        overage.sub = "unmapped".into();
        assert_eq!(
            map.resolve(&overage, None).await.err(),
            Some(MappingRefusal::GroupsOverage)
        );
    }

    #[test]
    fn custom_roles_reject_invalid_configuration_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        for bad in [
            CUSTOM.replace("tokens.read, token.issue", "token.unknown"),
            CUSTOM.replace("tokens.read, token.issue", "unknown.read"),
            CUSTOM.replace("server: issuer", "server: unknown"),
            CUSTOM
                .replace("name: issuer", "name: auditor")
                .replace("server: issuer", "server: auditor"),
            CUSTOM.replace("issuer", "view"),
            CUSTOM.replace("issuer", "mgmt"),
            CUSTOM.replace("issuer", "rw"),
            CUSTOM.replace("issuer", "ro"),
            CUSTOM.replace("audit.read", "' '"),
            CUSTOM.replace("name: issuer", "name: ' '"),
        ] {
            std::fs::write(&path, &bad).unwrap();
            assert!(IdentityMap::open(path.clone()).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn shared_rules_resolve_one_tenant_and_reload_without_losing_last_good_map() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, MAP).unwrap();
        let map = IdentityMap::open(path.clone()).unwrap();
        for (fields, tenant, role) in [
            (json!({"sub":"local-a"}), "a", ConsoleRole::View),
            (
                json!({"sub":"local-a","roles":["writer"]}),
                "a",
                ConsoleRole::Mgmt,
            ),
            (json!({"oid":"stable-b"}), "b", ConsoleRole::View),
            (json!({"groups":["owners"]}), "a", ConsoleRole::Mgmt),
        ] {
            let (ctx, op) = map.resolve(&claims(fields), None).await.unwrap();
            assert_eq!(ctx.tenant_id, tenant);
            assert_eq!(op.role, role);
        }
        for (fields, reason) in [
            (json!({"sub":"matrix-only"}), MappingRefusal::NotMapped),
            (
                json!({"sub":"local-a","oid":"stable-b"}),
                MappingRefusal::Ambiguous,
            ),
            (json!({"hasgroups":true}), MappingRefusal::GroupsOverage),
            (
                json!({"_claim_names":{"groups":"reference"}}),
                MappingRefusal::GroupsOverage,
            ),
        ] {
            assert_eq!(map.resolve(&claims(fields), None).await.err(), Some(reason));
        }
        let operator = claims(json!({"sub":"local-a"}));
        std::fs::write(&path, "version: invalid").unwrap();
        assert!(map.resolve(&operator, None).await.is_ok());
        assert!(map.summary("a", None).await.1);
        std::fs::write(&path, "version: 1").unwrap();
        assert_eq!(
            map.resolve(&operator, None).await.err(),
            Some(MappingRefusal::NotMapped)
        );
        assert!(!map.summary("a", None).await.1);
    }

    #[test]
    fn validation_rejects_extra_matchers_and_invalid_roles() {
        assert!(Mapping::parse(
            MAP.replace("subject: local-a", "subject: local-a, role: writer")
                .as_bytes()
        )
        .is_none());
        assert!(Mapping::parse(MAP.replace("server: mgmt", "server: rw").as_bytes()).is_none());
    }
}
