// SPDX-License-Identifier: Apache-2.0
const admin = "/admin";
const path = (slug = "") => slug ? `${admin}/${slug}` : admin;

export function pages(ids) {
  return [
    ["login", path("login?token=1"), { direct: true }],
    ["overview", path()],
    ["needs-attention", path("attention"), { pending: "S-17" }],
    ["traffic", path("traffic")],
    ["traffic-endpoints", path("endpoints")],
    ["usage", path("usage")],
    ["collections", path("collections")],
    ["collection", path(`collections/${ids.collection}`)],
    ["tiered-storage", path("storage")],
    ["build-jobs", path("build-jobs")],
    ["build-job", path(`build-jobs/${ids.job}`)],
    ["sessions", path("sessions")],
    ["session", path(`sessions/${ids.session}`)],
    ["runbooks", path("runbooks")],
    ["runbook", path("runbooks/harbour-handbook")],
    ["shape", path("shapes/harbour-documents%401")],
    ["chronology-rule", path("chronology-rules/harbour-order")],
    ["run", path(`runs/${ids.run}`)],
    ["matrix-status", path("matrix")],
    ["matrix-sources", path("matrix/sources")],
    ["matrix-source", path("matrix/sources/harbour-register")],
    ["matrix-document-sources", path("matrix/document-sources")],
    ["matrix-document-source", path("matrix/document-sources/harbour-notices")],
    ["matrix-jobs", path("matrix/jobs")],
    ["matrix-job", path(`matrix/jobs/${ids.matrixJob}`)],
    ["matrix-journal", path("matrix/journal")],
    ["matrix-verification", path("matrix/verification")],
    ["matrix-mappings", path("matrix/mappings")],
    ["matrix-mapping", path("matrix/mappings/pier-state")],
    ["matrix-registry", path("matrix/registry")],
    ["matrix-asset", path("matrix/registry/contracts/pier-register")],
    ["matrix-author", path("matrix/author"), { pending: "S-12" }],
    ["inference-endpoints", path("inference")],
    ["inference-endpoint", path("inference/harbour-lens")],
    ["inference-probe-review", path("inference/harbour-lens/probe")],
    ["inference-bindings", path("inference/bindings")],
    ["providers", path("providers")],
    ["tokens", path("tokens")],
    ["token-issue", path("tokens/issue")],
    ["token-revoke-review", path(`tokens/${ids.token}/revoke`)],
    ["audit-trail", path("audit")],
    ["console-actions", path("console-actions")],
    ["gate-findings", path("findings")],
    ["mcp", path("mcp")],
    ["console-sessions", path("console-sessions")],
    ["operators", path("operators")],
    ["health", path("health")],
    ["settings-server", path("settings?product=server")],
    ["settings-matrix", path("settings?product=matrix")],
    ["settings-inference", path("settings?product=inference")],
  ];
}

// Follow the action links from the owning page, so the review has the same
// identifiers and parameters an operator would send.
export function reviews(ids) {
  return [
    ["run-approval-review", path(`runs/${ids.run}`), /approv/i],
    ["console-session-revoke-review", path("console-sessions"), /revok/i],
    ["index-activate-review", path(`collections/${ids.collection}`), /activat/i, "S-15"],
    ["inference-enroll-review", path(`collections/${ids.collection}`), /enroll/i, "S-15"],
    ["inference-rollback-review", path(`collections/${ids.rollbackCollection}`), /roll back|rollback/i, "S-15"],
    ["source-sync-review", path("matrix/sources/harbour-register"), /sync/i, "S-11"],
    ["document-sync-review", path("matrix/document-sources/harbour-notices"), /sync/i, "S-11"],
    ["query-document-run-review", path("matrix/document-sources"), /review slice run/i, "S-11"],
    ["document-reset-pass-review", path("matrix/document-sources/harbour-notices"), /reset/i, "S-11"],
    ["denial-acknowledge-review", path("matrix/document-sources"), /acknowledge/i, "S-11"],
    ["contract-verification-review", path("matrix/verification"), 'a[href$="/actions/verify-contract/pier-register"]', "S-11"],
    ["metric-view-verification-review", path("matrix/verification"), 'a[href*="/actions/verify-metric-view/"]', "S-11"],
    ["data-view-verification-review", path("matrix/verification"), 'a[href*="/actions/verify-data-view/"]', "S-11"],
    ["mapping-run-review", path("matrix/mappings/pier-state"), /run mapping/i, "S-11"],
    ["mapping-promote-review", path("matrix/mappings/pier-state"), /promote/i, "S-11"],
    ["mapping-demote-review", path("matrix/mappings/pier-state"), /demote/i, "S-11"],
    ["mapping-rollback-review", path("matrix/mappings/pier-state"), /roll back|rollback/i, "S-11"],
  ];
}

export const plaintextPages = [
  ["plaintext-overview", path(), /TLS terminated upstream/i],
  ["plaintext-needs-attention", path("attention"), /transport|TLS/i, "S-17"],
  ["plaintext-settings", path("settings?product=server"), /plain HTTP, TLS terminated upstream/i],
  ["plaintext-matrix", path("matrix"), /token is forwarded to Matrix without TLS/i],
];

export const sessionRecoveryPages = {
  stale: ["sign-in-refresh", path(), 401, "Your sign-in needs refreshing", false],
  revoked: ["session-revoked", `${admin}/`, 401, "Session revoked"],
  signedOut: ["signed-out", "/", 200, "Signed out"],
};
