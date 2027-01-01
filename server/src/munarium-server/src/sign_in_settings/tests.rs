// SPDX-License-Identifier: Apache-2.0
//! Which differences between two configurations let more people in.
use super::*;
use crate::config::console_proxy_from_lookup;
use munarium_providers::outbound::OutboundPolicy;
use std::collections::BTreeMap;

const RULES: &str = "
version: 1
approvals: [token.issue, console.sign-in-settings]
roles:
  - {name: unused, permissions: [audit.read]}
  - {name: checker, permissions: [console.sign-in-settings, approvals.read, approval.approve]}
operators:
  - {match: {subject: ' a '}, tenant: t, server: mgmt, matrix: [rw], note: first}
  - {match: {group: g}, tenant: t, server: checker, issuer: 'https://login.example'}
  - {match: {subject: only-matrix}, tenant: t, matrix: [rw]}
";

struct Setup {
    vars: BTreeMap<&'static str, String>,
    rules: String,
    auth: AuthMode,
    idle: u64,
    bootstrap: bool,
    outbound: OutboundPolicy,
}

impl Setup {
    fn proxy() -> Self {
        Self {
            vars: [
                ("MUNARIUM_CONSOLE_AUTH", "proxy"),
                ("MUNARIUM_CONSOLE_OIDC_ISSUER", "https://login.example"),
                ("MUNARIUM_CONSOLE_OIDC_AUDIENCE", "console"),
            ]
            .map(|(k, v)| (k, v.to_owned()))
            .into(),
            rules: RULES.into(),
            auth: AuthMode::Static(vec![
                ("one".into(), "t".into(), StaticRole::Mgmt),
                ("reader".into(), "t".into(), StaticRole::Ro),
            ]),
            idle: 1800,
            bootstrap: false,
            outbound: OutboundPolicy::required(),
        }
    }

    fn with(mut self, key: &'static str, value: &str) -> Self {
        self.vars.insert(key, value.into());
        self
    }

    async fn read(self) -> Settings {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(&path, &self.rules).unwrap();
        let mut sessions = ConsoleSessionSettings::enabled();
        sessions.idle_secs = self.idle;
        let proxy = console_proxy_from_lookup(
            |key| match key {
                "MUNARIUM_CONSOLE_IDENTITY_MAP_FILE" => Some(path.to_str().unwrap().into()),
                key => self.vars.get(key).cloned(),
            },
            &sessions,
            &self.outbound,
        )
        .unwrap();
        let source = Source {
            auth: &self.auth,
            sessions: &sessions,
            proxy: proxy.as_ref(),
            bootstrap: self.bootstrap,
            environment: "live".into(),
        };
        Settings::read(source, Uuid::nil(), "key").await
    }
}

fn tokens(list: &[(&str, &str, StaticRole)]) -> AuthMode {
    AuthMode::Static(
        list.iter()
            .map(|(token, tenant, role)| ((*token).into(), (*tenant).into(), *role))
            .collect(),
    )
}

#[tokio::test]
async fn only_a_wider_configuration_needs_a_decision_before_a_start() {
    use StaticRole::{Mgmt, Ro, Rw};
    let p = Setup::proxy;
    let base = p().read().await;
    for (name, setup) in [
        ("the same", p()),
        (
            "another reader",
            Setup {
                auth: tokens(&[("one", "t", Mgmt), ("new", "t", Ro), ("w", "t", Rw)]),
                ..p()
            },
        ),
        (
            "no management token",
            Setup {
                auth: tokens(&[("reader", "t", Ro)]),
                ..p()
            },
        ),
        (
            "token sign-in off",
            p().with("MUNARIUM_CONSOLE_TOKEN_SIGN_IN", "disabled"),
        ),
        ("shorter sessions", Setup { idle: 600, ..p() }),
        (
            "one more name",
            Setup {
                rules: RULES.replace("[token.issue,", "[token.revoke, token.issue,"),
                ..p()
            },
        ),
        (
            "no operator rules",
            Setup {
                rules: "{version: 1, approvals: [token.issue, console.sign-in-settings]}".into(),
                ..p()
            },
        ),
        (
            "another sign-out address",
            p().with(
                "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL",
                "https://login.example/out",
            ),
        ),
        (
            "other rules, which are compared for each person",
            Setup {
                rules: RULES.replace("subject: ' a '", "subject: b"),
                ..p()
            },
        ),
    ] {
        assert_eq!(
            setup.read().await.wider(&base),
            Vec::<String>::new(),
            "{name}"
        );
    }
    let mut anchors = p();
    let key = rcgen::generate_simple_self_signed(vec!["login.example".into()]).unwrap();
    anchors.outbound = anchors
        .outbound
        .with_bundle_pem(key.cert.pem().as_bytes())
        .unwrap();
    for (reason, setup) in [
        (
            "management token of tenant t",
            Setup {
                auth: tokens(&[("one", "t", Mgmt), ("two", "t", Mgmt)]),
                ..p()
            },
        ),
        (
            "management token of tenant u",
            Setup {
                auth: tokens(&[("one", "u", Mgmt)]),
                ..p()
            },
        ),
        (
            "authentication is disabled",
            Setup {
                auth: AuthMode::Disabled,
                ..p()
            },
        ),
        (
            "first-run token",
            Setup {
                bootstrap: true,
                ..p()
            },
        ),
        ("sessions last longer", Setup { idle: 3600, ..p() }),
        (
            "approvals does not contain token.issue",
            Setup {
                rules: RULES.replace("token.issue, ", ""),
                ..p()
            },
        ),
        (
            "approvals does not contain console.sign-in-settings",
            p().with("MUNARIUM_CONSOLE_AUTH", "token"),
        ),
        (
            "the issuer",
            p().with("MUNARIUM_CONSOLE_OIDC_ISSUER", "https://other.example"),
        ),
        (
            "the audience",
            p().with("MUNARIUM_CONSOLE_OIDC_AUDIENCE", "other"),
        ),
        (
            "the key-set address",
            p().with(
                "MUNARIUM_CONSOLE_OIDC_JWKS_URL",
                "https://login.example/keys",
            ),
        ),
        (
            "the token header",
            p().with("MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER", "x-id-token"),
        ),
        (
            "plain HTTP",
            Setup {
                outbound: OutboundPolicy::plaintext_allowed(),
                ..p()
            },
        ),
        ("another trust anchor", anchors),
    ] {
        let reasons = setup.read().await.wider(&base);
        assert!(
            reasons.len() == 1 && reasons[0].contains(reason)
                // Without the operator file the whole list is missing.
                || reason.contains(KEY) && reasons.iter().any(|r| r.contains(reason)),
            "{reason}: {reasons:?}"
        );
    }
    // Approved settings without token sign-in do not know any token.
    let closed = p()
        .with("MUNARIUM_CONSOLE_TOKEN_SIGN_IN", "disabled")
        .read()
        .await;
    assert!(closed.tokens.is_empty());
    assert_eq!(base.wider(&closed).len(), 1);
    // A removed value means discovery, the default header or a client without
    // a secret. Each is another way to sign in, not one less.
    let named = p()
        .with(
            "MUNARIUM_CONSOLE_OIDC_JWKS_URL",
            "https://login.example/keys",
        )
        .with("MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER", "x-id-token")
        .read()
        .await;
    assert_eq!(base.wider(&named).len(), 2);
    // Another database or environment needs its own decision.
    let mut elsewhere = base.clone();
    elsewhere.installation = Uuid::new_v4();
    assert_eq!(elsewhere.wider(&base).len(), 1);
}

#[tokio::test]
async fn stored_content_has_one_form_and_no_credential() {
    let base = Setup::proxy().read().await;
    let (value, digest) = base.value().unwrap();
    let text = value.to_string();
    assert!(!text.contains("\"one\"") && !text.contains("first") && !text.contains("only-matrix"));
    assert!(!text.contains("unused"));
    let read = Settings::parse(value.clone()).unwrap();
    assert_eq!(read, base);
    assert_eq!(read.value().unwrap().1, digest);
    assert!(read.requires());
    // Notes, Matrix grants, order and repetition do not change the digest.
    let reordered = Setup {
        rules: "
version: 1
approvals: [console.sign-in-settings, token.issue]
roles:
  - {name: checker, permissions: [approval.approve, approvals.read, console.sign-in-settings, approvals.read]}
operators:
  - {match: {group: g}, tenant: t, server: checker, issuer: 'https://login.example'}
  - {match: {subject: a}, tenant: ' t ', server: mgmt}
  - {match: {subject: a}, tenant: t, server: mgmt, note: again}
"
        .into(),
        ..Setup::proxy()
    };
    assert_eq!(reordered.read().await.value().unwrap().1, digest);
    // A name this version does not know is an error, never an empty list.
    for (field, change) in [
        ("approvals", json!(["unknown.action"])),
        ("roles", json!([])),
    ] {
        let mut other = value.clone();
        other["operators"][field] = change;
        assert!(Settings::parse(other).is_err(), "{field}");
    }
    let mut newer = value;
    newer["version"] = json!(2);
    assert!(Settings::parse(newer).is_err());
    assert!(Settings::parse(Value::Null).is_err());
}

#[tokio::test]
async fn the_difference_names_what_changes() {
    let before = Setup::proxy().read().await;
    let after = Setup {
        rules: RULES.replace("server: mgmt", "server: view"),
        ..Setup::proxy()
    }
    .with("MUNARIUM_CONSOLE_OIDC_AUDIENCE", "other")
    .read()
    .await;
    let changes = after.changes(Some(&before));
    for expected in [
        "- audience: console",
        "+ audience: other",
        "\"server\":\"mgmt\"",
        "\"server\":\"view\"",
    ] {
        assert!(
            changes.iter().any(|line| line.contains(expected)),
            "{expected}: {changes:?}"
        );
    }
    assert_eq!(changes.len(), 4);
    assert!(before.changes(Some(&before)).is_empty());
    assert!(before
        .changes(None)
        .iter()
        .all(|line| line.starts_with('+')));
}

#[test]
fn a_person_gets_what_both_contents_give() {
    let map = |rules: Value, roles: Value| {
        Mapping::from_content(
            &json!({"version": 1, "approvals": [], "roles": roles, "operators": rules}),
        )
        .unwrap()
    };
    let rule = |kind: &str, value: &str, tenant: &str, server: &str| json!({"match": {(kind): value}, "issuer": null, "tenant": tenant, "server": server});
    let roles = json!([{"name": "auditor", "permissions": ["audit.read"]},
        {"name": "issuer", "permissions": ["tokens.read", "token.issue", "audit.read"]}]);
    let claims: Claims = serde_json::from_value(
        json!({"iss": "https://login.example", "sub": "a", "groups": ["g"], "iat": 1}),
    )
    .unwrap();
    let approved = map(json!([rule("subject", "a", "t", "auditor")]), roles.clone());
    let role = |present: Value| {
        map(present, roles.clone())
            .resolve_with(Some(&approved), &claims)
            .map(|(ctx, op)| {
                (
                    ctx.tenant_id,
                    op.role.allows_action("token.issue"),
                    op.role.can_read("/admin/audit"),
                )
            })
    };
    // A wider role and an added rule wait. A removed rule works at once.
    for present in [
        json!([rule("subject", "a", "t", "issuer")]),
        json!([rule("subject", "a", "t", "mgmt")]),
        json!([
            rule("subject", "a", "t", "auditor"),
            rule("group", "g", "t", "mgmt")
        ]),
    ] {
        assert_eq!(role(present).unwrap(), ("t".into(), false, true));
    }
    assert_eq!(role(json!([])).err(), Some(MappingRefusal::NotMapped));
    // The same person in another tenant needs a decision.
    assert_eq!(
        role(json!([rule("subject", "a", "u", "auditor")])).err(),
        Some(MappingRefusal::NotApproved)
    );
    // Without a decision the removal of one of two tenants grants neither.
    let two = map(
        json!([
            rule("subject", "a", "t", "auditor"),
            rule("group", "g", "u", "auditor")
        ]),
        roles.clone(),
    );
    let one = map(json!([rule("subject", "a", "t", "auditor")]), roles.clone());
    assert_eq!(
        two.resolve_with(None, &claims).err(),
        Some(MappingRefusal::Ambiguous)
    );
    assert_eq!(
        one.resolve_with(Some(&two), &claims).err(),
        Some(MappingRefusal::NotApproved)
    );
}
