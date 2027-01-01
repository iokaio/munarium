// SPDX-License-Identifier: Apache-2.0
//! The shared Server/Matrix operator mapping format and Server's reload policy.

use crate::config::StaticRole;
use crate::console_oidc::Claims;
use crate::dashboard::{ConsoleRole, Operator, SignInKind};
use crate::state::TenantCtx;
use serde::Deserialize;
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
struct Mapping {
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
}

impl MappingRefusal {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NotMapped => "operator_not_mapped",
            Self::GroupsOverage => "groups_overage",
            Self::Ambiguous => "operator_mapping_ambiguous",
        }
    }
}

impl Mapping {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut map: Self = serde_saphyr::from_str(std::str::from_utf8(bytes).ok()?).ok()?;
        if map.version != 1 {
            return None;
        }
        let mut names = std::collections::BTreeSet::new();
        for key in &map.approvals {
            if !crate::dashboard::approvals::ACTIONS.contains(&key.as_str()) || !names.insert(key) {
                return None;
            }
        }
        let mut roles = std::collections::BTreeMap::from([
            ("view", ConsoleRole::View),
            ("mgmt", ConsoleRole::Mgmt),
        ]);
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

    fn resolve(&self, claims: &Claims) -> Result<(TenantCtx, Operator), MappingRefusal> {
        let mut grant: Option<(&str, ConsoleRole)> = None;
        for rule in &self.operators {
            let Some(role) = rule.grant else { continue };
            if rule
                .issuer
                .as_deref()
                .is_some_and(|i| i.trim() != claims.iss)
                || !rule.selector.matches(claims)
            {
                continue;
            }
            grant = Some(match grant {
                Some((tenant, _)) if tenant != rule.tenant => {
                    return Err(MappingRefusal::Ambiguous)
                }
                Some((tenant, current)) => (tenant, current.union(role)),
                None => (rule.tenant.as_str(), role),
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
    ) -> Result<(TenantCtx, Operator), MappingRefusal> {
        self.refresh().await.map.resolve(claims)
    }

    pub(crate) async fn allows_approval(
        &self,
        tenant: &str,
        action: &str,
        participants: &[(&Claims, &str)],
    ) -> bool {
        let loaded = self.refresh().await;
        !loaded.reload_failed
            && participants.iter().all(|(claims, decision)| {
                loaded.map.resolve(claims).is_ok_and(|(ctx, op)| {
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
    ) -> (Option<SystemTime>, bool, Vec<Vec<String>>) {
        let loaded = self.refresh().await;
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
                    rule.server.clone().unwrap_or_default(),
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
    use serde_json::json;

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
        let (_, op) = map.resolve(&fields).await.unwrap();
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
        assert_eq!(map.resolve(&fields).await.unwrap().1.role, expected);
        assert!(map.reload_failed().await);
        let mut overage = claims(json!({"sub":"local-a", "groups":["issuers"], "hasgroups":true}));
        assert_eq!(
            map.resolve(&overage).await.unwrap().1.role,
            ConsoleRole::named(&["audit.read".to_string()]).unwrap()
        );
        overage.sub = "unmapped".into();
        assert_eq!(
            map.resolve(&overage).await.err(),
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
            let (ctx, op) = map.resolve(&claims(fields)).await.unwrap();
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
            assert_eq!(map.resolve(&claims(fields)).await.err(), Some(reason));
        }
        let operator = claims(json!({"sub":"local-a"}));
        std::fs::write(&path, "version: invalid").unwrap();
        assert!(map.resolve(&operator).await.is_ok());
        assert!(map.summary("a").await.1);
        std::fs::write(&path, "version: 1").unwrap();
        assert_eq!(
            map.resolve(&operator).await.err(),
            Some(MappingRefusal::NotMapped)
        );
        assert!(!map.summary("a").await.1);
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
