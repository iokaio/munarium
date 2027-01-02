// SPDX-License-Identifier: Apache-2.0
//! Console permissions are local to a request. No permission bits are
//! persisted or translated into API credentials.

use super::{AdminCtx, ConsoleRole};
use axum::extract::{MatchedPath, Request};

struct Area {
    read: &'static str,
    routes: &'static [&'static str],
    actions: &'static [&'static str],
}

const AREAS: &[Area] = &[
    Area {
        read: "approvals.read",
        routes: &["/admin/approvals", "/admin/approvals/{id}"],
        actions: &[
            "approval.file",
            "approval.approve",
            "approval.decline",
            "source.retention.deny",
            "source.retention.erase",
            "index.promote",
            "shape.index.activate",
            "application.register",
            "application.replace",
            "application.set-state",
            "application.issue-key",
            "application.revoke-key",
            crate::sign_in_settings::KEY,
        ],
    },
    Area {
        read: "overview.read",
        routes: &["/admin", "/admin/", "/admin/attention"],
        actions: &[],
    },
    Area {
        read: "traffic.read",
        routes: &["/admin/traffic", "/admin/endpoints", "/admin/usage"],
        actions: &[],
    },
    Area {
        read: "platform.read",
        routes: &["/admin/health", "/admin/settings"],
        actions: &[],
    },
    Area {
        read: "reviews.read",
        routes: &["/admin/reviews", "/admin/reviews/{id}"],
        actions: &["review.change"],
    },
    Area {
        read: "runbooks.read",
        routes: &[
            "/admin/runbooks",
            "/admin/runbooks/{name}",
            "/admin/shapes/{shape_ref}",
            "/admin/chronology-rules/{name}",
            "/admin/runs/{run_id}",
            "/admin/runs/{run_id}/steps/{ordinal}/approve",
            "/admin/runs/{run_id}/steps/{ordinal}/approve/confirm",
        ],
        actions: &["run.step.approve"],
    },
    Area {
        read: "evaluations.read",
        routes: &[
            "/admin/evaluations",
            "/admin/evaluations/new",
            "/admin/evaluations/{id}",
            "/admin/evaluations/{id}/{operation}",
        ],
        actions: &["evaluation.start", "evaluation.stop", "evaluation.delete"],
    },
    Area {
        read: "retrieval.read",
        routes: &[
            "/admin/collections",
            "/admin/storage",
            "/admin/build-jobs",
            "/admin/build-jobs/{job_id}",
            "/admin/collections/{id}",
            "/admin/collections/{id}/actions/{operation}",
        ],
        actions: &[
            "collection.index.activate",
            "inference.enroll",
            "inference.rollback",
        ],
    },
    Area {
        read: "sessions.read",
        routes: &["/admin/sessions", "/admin/sessions/{id}"],
        actions: &[],
    },
    Area {
        read: "tokens.read",
        routes: &[
            "/admin/tokens",
            "/admin/tokens/issue",
            "/admin/tokens/{jti}/revoke",
            "/admin/tokens/{jti}/revoke/confirm",
        ],
        actions: &["token.issue", "token.revoke"],
    },
    Area {
        read: "audit.read",
        routes: &["/admin/audit", "/admin/findings", "/admin/console-actions"],
        actions: &[],
    },
    Area {
        read: "console-sessions.read",
        routes: &[
            "/admin/console-sessions",
            "/admin/console-sessions/{session_id}/revoke",
            "/admin/console-sessions/{session_id}/revoke/confirm",
        ],
        actions: &["console-session.revoke"],
    },
    Area {
        read: "mcp.read",
        routes: &["/admin/mcp", "/admin/mcp/whole-table-reads"],
        actions: &[],
    },
    Area {
        read: "tool-sets.read",
        routes: &[
            "/admin/mcp/tool-sets",
            "/admin/mcp/tool-sets/preview",
            "/admin/mcp/tool-sets/review",
            "/admin/mcp/tool-sets/confirm",
            "/admin/mcp/tool-sets/history/{name}",
        ],
        actions: &[
            "mcp.tool-set.preview",
            "mcp.tool-set.create",
            "mcp.tool-set.update",
            "mcp.tool-set.enable",
            "mcp.tool-set.disable",
            "mcp.tool-set.retire",
        ],
    },
    Area {
        read: "matrix.read",
        routes: &[
            "/admin/matrix",
            "/admin/matrix/sources",
            "/admin/matrix/sources/{name}",
            "/admin/matrix/document-sources",
            "/admin/matrix/document-sources/{name}",
            "/admin/matrix/jobs",
            "/admin/matrix/jobs/{id}",
            "/admin/matrix/journal",
            "/admin/matrix/verification",
            "/admin/matrix/mappings",
            "/admin/matrix/registry",
            "/admin/matrix/mappings/{name}",
            "/admin/matrix/actions/{action}/{target}",
            "/admin/matrix/registry/{kind}/{name}",
            "/admin/matrix/author",
            "/admin/matrix/author/export",
            "/admin/matrix/author/apply",
        ],
        actions: &[
            "matrix.source.probe",
            "matrix.source.introspect",
            "matrix.source.sync",
            "matrix.docsource.sync",
            "matrix.querydoc.run",
            "matrix.docsource.reset-pass",
            "matrix.denial.acknowledge",
            "matrix.verify",
            "matrix.mapping.run",
            "matrix.mapping.promote",
            "matrix.mapping.demote",
            "matrix.mapping.rollback",
            "matrix.asset.validate",
            "matrix.asset.export",
            "matrix.asset.apply",
        ],
    },
    Area {
        read: "inference.read",
        routes: &[
            "/admin/providers",
            "/admin/inference",
            "/admin/inference/bindings",
            "/admin/inference/{name}",
            "/admin/inference/{name}/check",
            "/admin/inference/{name}/probe",
        ],
        actions: &["inference.check", "inference.probe"],
    },
    Area {
        read: "operators.read",
        routes: &["/admin/operators"],
        actions: &[],
    },
];

fn area(path: &str) -> Option<&'static Area> {
    AREAS.iter().find(|a| a.routes.contains(&path))
}

// A route can dispatch more than one action. Check the exact operation
// again after decoding the typed form or path, before running it.
fn post_actions(path: &str) -> Option<&'static [&'static str]> {
    Some(match path {
        "/admin/approvals" => area(path)?.actions,
        "/admin/approvals/{id}" => &["approval.approve", "approval.decline"],
        "/admin/reviews/{id}" => &["review.change"],
        "/admin/evaluations/new" => &["evaluation.start"],
        "/admin/evaluations/{id}/{operation}" => area(path)?.actions,
        "/admin/tokens/issue" => &["token.issue"],
        "/admin/tokens/{jti}/revoke" | "/admin/tokens/{jti}/revoke/confirm" => &["token.revoke"],
        "/admin/console-sessions/{session_id}/revoke/confirm" => &["console-session.revoke"],
        "/admin/runs/{run_id}/steps/{ordinal}/approve" | super::runbooks::APPROVE_CONFIRM_ROUTE => {
            &["run.step.approve"]
        }
        "/admin/collections/{id}/actions/{operation}" => area(path)?.actions,
        "/admin/inference/{name}/check" => &["inference.check"],
        "/admin/inference/{name}/probe" => &["inference.probe"],
        "/admin/mcp/tool-sets/preview" => &["mcp.tool-set.preview"],
        "/admin/mcp/tool-sets/confirm" => &[
            "mcp.tool-set.create",
            "mcp.tool-set.update",
            "mcp.tool-set.enable",
            "mcp.tool-set.disable",
            "mcp.tool-set.retire",
        ],
        "/admin/matrix/actions/{action}/{target}" => area(path)?.actions,
        "/admin/matrix/author" => &["matrix.source.introspect", "matrix.asset.validate"],
        "/admin/matrix/author/export" => &["matrix.asset.export"],
        "/admin/matrix/author/apply" => &["matrix.asset.apply"],
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Permissions {
    bits: u128,
    writable: bool,
}

impl Permissions {
    fn bit(key: &str) -> Option<u128> {
        let index = AREAS
            .iter()
            .flat_map(|a| std::iter::once(a.read).chain(a.actions.iter().copied()))
            .position(|name| name == key)?;
        1u128.checked_shl(index as u32)
    }

    fn has(self, key: &str) -> bool {
        Self::bit(key).is_some_and(|bit| self.bits & bit != 0)
    }

    fn add(&mut self, key: &str) -> Option<()> {
        self.bits |= Self::bit(key)?;
        Some(())
    }
}

impl ConsoleRole {
    pub(crate) fn allows_action(self, key: &str) -> bool {
        match self {
            Self::Mgmt => true,
            Self::View => false,
            Self::Custom(set) => AREAS
                .iter()
                .any(|a| a.actions.contains(&key) && set.has(a.read) && set.has(key)),
        }
    }

    pub(crate) fn named(names: &[String]) -> Option<Self> {
        let mut set = Permissions::default();
        for key in names {
            set.add(key)?;
        }
        Some(Self::Custom(set))
    }

    pub(crate) fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Mgmt, _) | (_, Self::Mgmt) => Self::Mgmt,
            (Self::View, Self::View) => Self::View,
            (Self::Custom(mut set), Self::View) | (Self::View, Self::Custom(mut set)) => {
                for a in AREAS {
                    set.bits |= Permissions::bit(a.read).unwrap_or_default();
                }
                Self::Custom(set)
            }
            (Self::Custom(mut a), Self::Custom(b)) => {
                a.bits |= b.bits;
                Self::Custom(a)
            }
        }
    }

    /// The permissions that both roles give.
    pub(crate) fn intersection(self, other: Self) -> Self {
        match (self, other) {
            (Self::Mgmt, role) | (role, Self::Mgmt) => role,
            (Self::View, Self::View) => Self::View,
            (Self::Custom(mut set), Self::View) | (Self::View, Self::Custom(mut set)) => {
                let reads = AREAS
                    .iter()
                    .filter_map(|a| Permissions::bit(a.read))
                    .fold(0, |bits, bit| bits | bit);
                set.bits &= reads;
                Self::Custom(set)
            }
            (Self::Custom(mut a), Self::Custom(b)) => {
                a.bits &= b.bits;
                Self::Custom(a)
            }
        }
    }

    pub(crate) fn server_role(self) -> crate::config::ServerRole {
        match self {
            Self::Mgmt => crate::config::ServerRole::Mgmt,
            Self::View | Self::Custom(_) => crate::config::ServerRole::View,
        }
    }

    pub(super) fn read_only(self) -> bool {
        match self {
            Self::Mgmt => false,
            Self::View => true,
            Self::Custom(set) => !set.writable,
        }
    }

    pub(crate) fn can_read(self, path: &str) -> bool {
        match self {
            Self::Custom(set) => area(path).is_some_and(|a| set.has(a.read)),
            Self::View | Self::Mgmt => true,
        }
    }

    pub(super) fn authorize(&mut self, request: &Request) -> bool {
        let Self::Custom(set) = self else { return true };
        let Some(path) = request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str)
        else {
            return false;
        };
        if matches!(path, "/admin/login" | "/admin/logout") {
            return true;
        }
        let Some(a) = area(path) else { return false };
        if !set.has(a.read) {
            return false;
        }
        let post = post_actions(path);
        set.writable = post.unwrap_or(a.actions).iter().any(|key| set.has(key));
        match request.method().as_str() {
            "GET" | "HEAD" => true,
            "POST" => post.is_some() && set.writable,
            _ => false,
        }
    }
}

impl AdminCtx {
    pub(crate) fn custom_action_allowed(&self, key: &str) -> bool {
        match self.operator.as_ref().map(|op| op.role) {
            Some(role @ ConsoleRole::Custom(_)) => !self.view_only && role.allows_action(key),
            _ => true,
        }
    }

    pub(super) fn can_read(&self, path: &str) -> bool {
        self.operator
            .as_ref()
            .is_none_or(|op| op.role.can_read(path))
    }
}

#[cfg(test)]
pub(crate) fn classified_action(key: &str) -> bool {
    matches!(
        key,
        "sign-in" | "sign-out" | "sign-in.refused" | "mcp.tool-set.change"
    ) || AREAS.iter().any(|a| a.actions.contains(&key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[tokio::test]
    async fn custom_roles_empty_list_opens_without_granting_any_page() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        std::fs::write(
            &path,
            "version: 1
roles:
  - {name: empty, permissions: []}
operators:
  - {match: {subject: observer}, tenant: example, server: empty}
",
        )
        .unwrap();
        let map = crate::console_identity::IdentityMap::open(path).unwrap();
        let claims = serde_json::from_value(serde_json::json!({
            "iss": "https://issuer.invalid", "sub": "observer", "iat": 1
        }))
        .unwrap();
        let (_, operator) = map.resolve(&claims, None).await.unwrap();
        for path in AREAS.iter().flat_map(|area| area.routes) {
            assert!(!operator.role.can_read(path), "{path}");
        }
    }

    #[test]
    fn every_console_page_and_action_has_a_documented_permission() {
        let guide = include_str!("../../../../docs/guides/console-proxy-sign-on.md");
        let mut routes = BTreeSet::new();
        let mut actions = BTreeSet::new();
        for row in include_str!("../../../../docs/ops/quota-routes.tsv").lines() {
            let fields = row.split('\t').collect::<Vec<_>>();
            if fields[0] != "console" {
                continue;
            }
            let (method, path) = (fields[1], fields[2]);
            if matches!(
                (method, path),
                ("GET", "/" | "/admin/login" | "/admin/oidc/callback")
                    | ("POST", "/admin/login" | "/admin/logout")
            ) {
                continue;
            }
            let a = area(path).unwrap_or_else(|| panic!("unclassified page {path}"));
            routes.insert(path);
            match method {
                "GET" => (),
                "POST" => {
                    let keys =
                        post_actions(path).unwrap_or_else(|| panic!("unclassified action {path}"));
                    assert!(!keys.is_empty());
                    for key in keys {
                        assert!(a.actions.contains(key), "{path} {key}");
                        actions.insert(*key);
                    }
                }
                _ => panic!("unclassified method {method} {path}"),
            }
        }
        let mut names = BTreeSet::new();
        for a in AREAS {
            for path in a.routes {
                assert!(routes.remove(path), "duplicate or unregistered page {path}");
            }
            for action in a.actions {
                assert!(actions.remove(action), "unreachable action {action}");
            }
            for name in std::iter::once(a.read).chain(a.actions.iter().copied()) {
                assert!(names.insert(name), "duplicate permission {name}");
                assert!(Permissions::bit(name).is_some(), "cannot represent {name}");
                assert!(
                    guide.contains(&format!("`{name}`")),
                    "undocumented permission {name}"
                );
            }
        }
        for page in super::super::NAV.iter().flat_map(|group| group.pages) {
            assert!(area(page.href).is_some(), "{}", page.href);
        }
    }
}
