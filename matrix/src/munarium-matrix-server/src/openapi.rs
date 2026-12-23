// SPDX-License-Identifier: Apache-2.0
//! The OpenAPI document.
//!
//! Hand-assembled from the DTO schemas rather than derived by a macro over the
//! router: the router is role-dependent, and a spec that changes shape with
//! `MUNARIUM_MATRIX_ROLE` would make the CI drift check meaningless. This
//! function describes the FULL surface, which is what a client codes against.

use serde_json::json;

/// The component schemas, derived from the DTOs' `ToSchema` implementations.
///
/// Until 2026-08-29 `components` held only `securitySchemes`: this document
/// described paths and status codes and nothing about the bodies, while the
/// `ToSchema` derives sitting on every DTO went unused. A client could code
/// against the URLs and had to guess the rest.
fn schemas() -> serde_json::Value {
    use utoipa::PartialSchema;
    let mut map = serde_json::Map::new();
    macro_rules! put {
        ($($ty:ty),* $(,)?) => {
            $( map.insert(
                <$ty as utoipa::ToSchema>::name().to_string(),
                serde_json::to_value(<$ty as PartialSchema>::schema()).unwrap_or_default(),
            ); )*
        };
    }
    use crate::document_sources::{AcknowledgeResponse, DocumentPassStatus, ResetPassResponse};
    use crate::rest::ReadyResponse;
    use munarium_matrix_types::dto::*;
    use munarium_matrix_types::validate::Finding;
    put!(
        Problem,
        ProbeResponse,
        IntrospectResponse,
        RolePostureReport,
        PostureCheck,
        TableInfo,
        ColumnInfo,
        ApplyResponse,
        ValidateResponse,
        AssetSummary,
        AssetListResponse,
        JobAccepted,
        ReadyResponse,
        ResetPassResponse,
        AcknowledgeResponse,
        DocumentPassStatus,
        QueryDocumentSlices,
        QueryDocumentSliceStatus,
        DocumentSourceItemStatus,
        DocumentSkipStatus,
        DocumentSkipPage,
        PendingDocumentDenial,
        PendingDocumentDenials,
        JournalEntry,
        JournalListResponse,
        HealthDataResponse,
        VerifyResponse,
        VerifiedQuestionResult,
        SyncRunResponse,
        MappingRunResponse,
        VersionResponse,
        WhoAmIResponse,
        PromotionGates,
        PromoteRequest,
        DecisionRequest,
        ExpectedPromotion,
        ExpectedPromotionRun,
        PromotionStatus,
        MappingRun,
        GateHistory,
        GateHistoryEntry,
        RollbackResponse,
        PlannerAskRequest,
        PlannerAskResponse,
        Finding,
        QueueReport,
        QueueDepthRow,
        ActivityReport,
        ActivityRow,
        RefusalReport,
        RefusalCountRow,
        BudgetReport,
        BudgetLedgerRow,
        SyncRunsReport,
        SyncRunRow,
        CheckpointsReport,
        CheckpointRow,
        VerificationsReport,
        VerificationRow,
        DriftReport,
        DriftedAssetRow,
        JobListResponse,
        JobRow,
        EffectiveConfigResponse,
        EffectiveSetting,
        SecretReferenceStatus,
        AmbientCredential,
    );
    // This field is read from a JSON column that stores the serialized core
    // Refusal. Declare that stored shape, including null when no job refused.
    map.get_mut("QueryDocumentSliceStatus")
        .expect("registered slice status")["properties"]["refusal"] = json!({
        "type": ["object", "null"],
        "required": ["class", "code", "message"],
        "properties": {
            "class": { "type": "string", "enum": ["not_covered", "unavailable", "denied", "incomplete", "invalid", "exhausted"] },
            "code": { "type": "string" },
            "message": { "type": "string" },
            "source_id": { "type": "string" },
            "retry_after_seconds": { "type": "integer", "format": "int64", "minimum": 0 },
            "detail": {}
        }
    });
    serde_json::Value::Object(map)
}

fn json_response(description: &str, schema: &str) -> serde_json::Value {
    json!({
        "description": description,
        "content": { "application/json": { "schema": { "$ref": format!("#/components/schemas/{schema}") } } }
    })
}

fn yaml_response() -> serde_json::Value {
    json!({
        "description": "The applied YAML, verbatim",
        "content": { "text/yaml": { "schema": { "type": "string" } } }
    })
}

fn json_request(schema: &str) -> serde_json::Value {
    json!({ "required": true, "content": { "application/json": {
        "schema": { "$ref": format!("#/components/schemas/{schema}") }
    } } })
}

pub fn document() -> serde_json::Value {
    let mut document = json!({
      "openapi": "3.1.0",
      "info": {
        "title": "munarium-matrix",
        "version": env!("CARGO_PKG_VERSION"),
        "description":
          "The structured-evidence plane. Registers formal data sources, materializes governed \
           record collections, executes verified query contracts, and seals typed evidence into \
           munarium-server. The cross-tree contract with the server is contract/ in iokaio/munarium-matrix."
      },
      "servers": [{ "url": "http://localhost:8180" }],
      "components": {
        "securitySchemes": {
          "bearer": { "type": "http", "scheme": "bearer" }
        },
        "parameters": { "ExpectedTenant": {
          "name": "X-Munarium-Expected-Tenant", "in": "header", "required": false,
          "description": "Requires authenticated credentials. Returns 403 tenant_mismatch for a different tenant or duplicate header, or tenant_unverified when authentication is disabled.",
          "schema": { "type": "string" }
        }, "ExpectedAssetVersion": {
          "name": "X-Munarium-Expected-Asset-Version", "in": "header", "required": false,
          "description": "Latest reviewed version of the kind and name being applied. Send absent for a new asset. Zero is also accepted for absence.",
          "schema": { "oneOf": [
            { "type": "integer", "format": "int32", "minimum": 0 },
            { "type": "string", "enum": ["absent"] }
          ] }
        }, "DecisionReason": {
          "name": "X-Munarium-Decision-Reason", "in": "header", "required": false,
          "description": "Reason recorded on the asset apply journal row.",
          "schema": { "type": "string" }
        }, "DecisionId": {
          "name": "X-Munarium-Decision-Id", "in": "header", "required": false,
          "description": "Operator decision ID stored on the journal row separately from X-Munarium-Request-Id. A decision_id in the request body takes precedence.",
          "schema": { "type": "string" }
        } },
        "schemas": schemas()
      },
      "security": [{ "bearer": [] }],
      "paths": {
        "/healthz": { "get": { "summary": "Liveness", "security": [], "responses": { "200": { "description": "alive" } } } },
        "/readyz":  { "get": { "summary": "Readiness (store probe; 503 while draining)", "security": [], "responses": { "200": json_response("ready", "ReadyResponse"), "503": { "description": "not ready or draining" } } } },
        "/version": { "get": { "summary": "Build, role and contract version; from 1.6.0 the management capabilities this process serves and whether a Server is configured", "security": [], "responses": { "200": { "description": "version", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/VersionResponse" } } } } } } },
        "/openapi.json": { "get": { "summary": "This document", "security": [], "responses": { "200": { "description": "spec" } } } },
        "/docs": { "get": { "summary": "Human landing page", "security": [], "responses": { "200": { "description": "html" } } } },
        "/v1/whoami": { "get": {
          "summary": "What Matrix resolved for this caller: tenant, roles, and the verified operator when X-Munarium-Operator-Token was sent (any authenticated caller, every role)",
          "parameters": [
            { "name": "X-Munarium-Operator-Token", "in": "header", "required": false, "description": "An operator's OIDC ID token, beside the service bearer. Verified only when MUNARIUM_MATRIX_OPERATOR_AUTH=oidc.", "schema": { "type": "string" } },
            { "name": "X-Munarium-Console-Session", "in": "header", "required": false, "description": "Server's console session id in shared-credential mode. Unverified; recorded as via server-console-shared.", "schema": { "type": "string", "maxLength": 128 } }
          ],
          "responses": {
            "200": { "description": "the resolved caller", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/WhoAmIResponse" } } } },
            "400": { "description": "operator_auth_not_configured, or console_session_invalid" },
            "401": { "description": "the service token is missing or invalid, or operator_token_invalid" },
            "403": { "description": "operator_not_mapped, operator_groups_overage, operator_mapping_ambiguous or operator_tenant_mismatch" }
          }
        } },
        "/v1/reports/queues": { "get": { "summary": "Job counts by queue and state, with the oldest job's age (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/QueueReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/activity": { "get": { "summary": "Journal rows by kind in a window, total and refused (control role, mgmt)", "parameters": [{ "name": "hours", "in": "query", "required": false, "description": "Window in hours, 1 to 720; default 24", "schema": { "type": "integer", "minimum": 1, "maximum": 720 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ActivityReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/refusals": { "get": { "summary": "Refusals by code in a window, most frequent first, at most 25 (control role, mgmt)", "parameters": [{ "name": "hours", "in": "query", "required": false, "description": "Window in hours, 1 to 720; default 24", "schema": { "type": "integer", "minimum": 1, "maximum": 720 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/RefusalReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/budgets": { "get": { "summary": "The budget ledger for the current hour window (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/BudgetReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/sync-runs": { "get": { "summary": "Recent sync runs, newest first (control role, mgmt)", "parameters": [{ "name": "source", "in": "query", "required": false, "description": "Source name", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SyncRunsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/checkpoints": { "get": { "summary": "Stored sync checkpoints (control role, mgmt)", "parameters": [{ "name": "source", "in": "query", "required": false, "description": "Source name", "schema": { "type": "string" } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CheckpointsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/verifications": { "get": { "summary": "The latest verification per query contract, metric view and data view (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/VerificationsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/drift": { "get": { "summary": "Assets applied in place from an operator console and not applied again since (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DriftReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/jobs": { "get": { "summary": "Sync, document, query-document and mapping jobs, newest first, one keyset page (control role, mgmt)", "parameters": [{ "name": "queue", "in": "query", "required": false, "schema": { "type": "string", "enum": ["sync", "reconcile"] } }, { "name": "kind", "in": "query", "required": false, "schema": { "type": "string", "enum": ["sync", "document", "query-document", "mapping"] } }, { "name": "state", "in": "query", "required": false, "schema": { "type": "string", "enum": ["queued", "running", "done", "failed", "refused"] } }, { "name": "source", "in": "query", "required": false, "description": "Source, document source, query document or mapping name, with or without @version", "schema": { "type": "string" } }, { "name": "cursor", "in": "query", "required": false, "description": "next_cursor from the previous page", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JobListResponse" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/jobs/{id}": { "get": { "summary": "One job (control role, mgmt). Another tenant's job is the same 404 as a missing one.", "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }], "responses": { "200": { "description": "the job", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JobRow" } } } }, "401": { "description": "no valid token" }, "403": { "description": "management role required" }, "404": { "description": "not found" } } } },
        "/v1/config/effective": { "get": { "summary": "Every setting with its value, default and source; secrets as present or absent only; secret references from this tenant's assets (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/EffectiveConfigResponse" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/healthdata": { "get": {
          "summary": "Per-source health (control role)",
          "responses": {
            "200": json_response("sources", "HealthDataResponse"),
            "403": { "content": { "application/problem+json": {
              "schema": { "$ref": "#/components/schemas/Problem" }
            } } }
          }
        } },
        // One path, one verb, because JSON-RPC puts the method in the body.
        // Describing the individual MCP methods here would be inventing an
        // OpenAPI shape for a protocol that already has its own schema, and
        // the two would drift; `tools/list` is the authoritative description
        // of what this server offers, and it is generated from the assets.
        "/mcp": { "post": { "summary": "MCP (JSON-RPC 2.0): initialize, ping, tools/list, tools/call — pre-declared tools only, no free SQL", "responses": { "200": { "description": "a JSON-RPC response; a refusal rides it as a tool error" } } } },
        "/v1/datasources/{name}/planner/ask": { "post": { "summary": "Ask a conversational planner (Genie) a question; assist returns admitted SQL to run through a contract, evaluation records and admits nothing", "responses": { "200": { "description": "the proposal, its pin, and whether the plan is pinned" }, "422": { "description": "no planner surface, or nothing to admit" } } } },
        "/v1/assets": { "post": { "summary": "Apply any asset kind (YAML; kind sniffed by parsing)", "responses": { "200": json_response("applied", "ApplyResponse"), "422": { "description": "validation findings" } } } },
        "/v1/assets/validate": { "post": { "summary": "Validate without applying — the same validators mxctl uses", "responses": { "200": json_response("findings", "ValidateResponse") } } },
        "/v1/document-sources": {
          "get": { "summary": "List document sources (control role)", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a document source (rw)", "responses": { "200": { "description": "applied" }, "422": { "description": "validation findings" } } }
        },
        "/v1/document-sources/{name}": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "get": { "summary": "Read an applied document source (control role)", "responses": { "200": yaml_response(), "404": { "description": "not found" } } }
        },
        "/v1/document-sources/{name}/sync": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Enqueue document sync (rw)", "responses": { "202": json_response("queued job id", "JobAccepted"), "422": { "description": "connector unavailable in this build" } } }
        },
        "/v1/document-sources/{name}/status": {
          "get": { "summary": "Read a committed document upload and its Matrix provenance (mgmt)",
            "parameters": [
              { "name": "name", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "itemId", "in": "query", "required": true, "schema": { "type": "string" } }
            ],
            "responses": { "200": { "description": "document upload status", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DocumentSourceItemStatus" } } } }, "403": { "description": "management role required" }, "404": { "description": "document upload not found" } }
          }
        },
        "/v1/document-sources/{name}/skips": {
          "get": { "summary": "List current document-source skips (mgmt)",
            "parameters": [
              { "name": "name", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "after", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 100 } }
            ],
            "responses": { "200": { "description": "a page of skipped source items", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DocumentSkipPage" } } } }, "403": { "description": "management role required" } }
          }
        },
        "/v1/document-sources/{name}/pass": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "get": { "summary": "Read the active enumeration identity for a document source (mgmt)", "responses": { "200": json_response("active pass", "DocumentPassStatus") } }
        },
        "/v1/document-sources/{name}/reset-pass": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Reset an active document enumeration pass (mgmt)", "parameters": [
              { "name": "expectedAssetRef", "in": "query", "schema": { "type": "string" } },
              { "name": "expectedEnumerationId", "in": "query", "schema": { "type": "string" } }
            ], "responses": { "200": json_response("asset reference and whether an active pass was reset", "ResetPassResponse"), "403": { "description": "management role required" }, "404": { "description": "document source not found" }, "409": { "description": "stale_review" } } }
        },
        "/v1/document-denials": {
          "get": { "summary": "List pending document denials (mgmt)",
            "parameters": [
              { "name": "after", "in": "query", "schema": { "type": "string" } },
              { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 100 } }
            ],
            "responses": { "200": { "description": "pending denials", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PendingDocumentDenials" } } } } }
          }
        },
        "/v1/document-denials/{id}/acknowledge": {
          "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Acknowledge a document denial applied by the operator (mgmt)", "responses": { "200": json_response("acknowledged", "AcknowledgeResponse"), "404": { "description": "not found" } } }
        },
        "/v1/datasources": {
          "get": { "summary": "List data sources", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a DataSource", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/datasources/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": yaml_response(), "404": { "description": "unknown" } } } },
        "/v1/contracts": {
          "get": { "summary": "List query contracts", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a QueryContract", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/contracts/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": yaml_response() } } },
        "/v1/query-documents": {
          "get": { "summary": "List query documents", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a QueryDocument", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/query-documents/{name}": { "get": { "summary": "The applied query-document YAML", "responses": { "200": yaml_response() } } },
        "/v1/query-documents/{name}/runs": { "post": { "summary": "Enqueue a query-document slice", "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["slice"], "properties": { "slice": { "type": "string", "format": "date" } }, "additionalProperties": false } } } }, "responses": { "200": json_response("queued job id", "JobAccepted"), "400": { "description": "invalid slice or history declaration" } } } },
        "/v1/query-documents/{name}/slices": { "get": { "summary": "List declared slice and publication statuses", "responses": { "200": json_response("slice statuses", "QueryDocumentSlices") } } },
        "/v1/metricviews": {
          "get": { "summary": "List metric-view overlays", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a MetricView", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/metricviews/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": yaml_response() } } },
        "/v1/dataviews": {
          "get": { "summary": "List native data views", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a DataView", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/dataviews/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": yaml_response() } } },
        "/v1/mappings": {
          "get": { "summary": "List claim mappings", "responses": { "200": json_response("assets", "AssetListResponse") } },
          "post": { "summary": "Apply a ClaimMapping", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/mappings/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": yaml_response() } } },
        "/v1/journal": { "get": {
          "summary": "The authenticated tenant's journal (mgmt role on control and all)",
          "parameters": [
            { "name": "kind", "in": "query", "schema": { "type": "string" }, "description": "Exact journal kind." },
            { "name": "source", "in": "query", "schema": { "type": "string" }, "description": "Exact source name or document source reference." },
            { "name": "refusals", "in": "query", "schema": { "type": "boolean", "default": false }, "description": "Return only rows with a refusal code when true." },
            { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 500, "default": 100 }, "description": "Page size. Values outside 1 to 500 are rejected." },
            { "name": "from", "in": "query", "schema": { "type": "string", "format": "date-time" }, "description": "Inclusive lower time bound at microsecond precision." },
            { "name": "to", "in": "query", "schema": { "type": "string", "format": "date-time" }, "description": "Inclusive upper time bound at microsecond precision." },
            { "name": "asset", "in": "query", "schema": { "type": "string" }, "description": "Exact recorded asset_ref, such as crm@1." },
            { "name": "request_id", "in": "query", "schema": { "type": "string" }, "description": "Exact request_id recorded from X-Munarium-Request-Id." },
            { "name": "cursor", "in": "query", "schema": { "type": "string" }, "description": "Opaque next_before returned by the preceding page with the same filters." }
          ],
          "responses": {
            "200": json_response("Journal entries, newest first, with next_before when more entries match.", "JournalListResponse"),
            "400": { "description": "Invalid filter or cursor (management_parameter_invalid)." },
            "401": { "description": "Missing or invalid credentials." },
            "403": { "description": "The caller lacks the mgmt role." }
          }
        } },
        "/v1/datasources/{name}/probe": { "post": { "summary": "Probe a source's reachability now (rw). A refusal is an ANSWER — reachable:false with a typed reason, not a 5xx.", "responses": { "200": { "description": "probe result", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ProbeResponse" } } } }, "404": { "description": "no such source" } } } },
        "/v1/datasources/{name}/introspect": { "post": { "summary": "Prove the role posture and read the schema (rw). Refuses a superuser, owner, or DML-holding role.", "parameters": [{ "name": "draft", "in": "query", "required": false, "description": "Set to contract to include editable QueryContract YAML in draft_contract_yaml.", "schema": { "type": "string", "example": "contract" } }], "responses": { "200": { "description": "posture and schema, with an optional contract draft", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/IntrospectResponse" } } } }, "403": { "description": "the role posture is not permitted" } } } },
        "/v1/datasources/{name}/sync": { "post": { "summary": "Enqueue a sync run, one job per authorization class (control role)", "responses": { "200": json_response("queued job ids", "JobAccepted"), "422": { "description": "the source declares no sync block" } } } },
        "/v1/mappings/{name}/run": { "post": { "summary": "Enqueue a reconcile pass (control role)", "responses": { "200": json_response("queued job id", "JobAccepted") } } },
        "/v1/contracts/{name}/execute": { "post": { "summary": "Execute a verified query contract against a QueryIntent (query role). Returns an EvidenceBlock, or a typed Refusal as problem+json.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "not covered: undeclared parameter, dialect or operation" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/mappings/{name}/promotion": { "get": { "summary": "Where a mapping stands against the promotion gates (control role)", "responses": { "200": json_response("status", "PromotionStatus") } } },
        "/v1/mappings/{name}/gate-history": { "get": { "summary": "Gate values per run over time, against the CURRENT thresholds (control role).", "responses": { "200": { "description": "gate history", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GateHistory" } } } } } } },
        "/v1/mappings/{name}/promote": { "post": { "summary": "Promote a mapping to authoritative under a recorded decision; every gate is checked here (control role, rw)", "requestBody": json_request("PromoteRequest"), "responses": { "200": json_response("promoted", "PromotionStatus"), "409": { "description": "already promoted, or stale_review when expected_run is supplied" }, "422": { "description": "a gate did not clear; the refusal names it and the numbers" } } } },
        "/v1/mappings/{name}/demote": { "post": { "summary": "Stop a mapping writing canon, effective on the next poll (control role, rw)", "requestBody": json_request("DecisionRequest"), "responses": { "200": json_response("demoted", "PromotionStatus"), "409": { "description": "stale_review" }, "422": { "description": "no active promotion" } } } },
        "/v1/mappings/{name}/rollback": { "post": { "summary": "Supersede every claim the mapping proposed with its prior value, under a decision; append-only (control role, rw)", "requestBody": json_request("DecisionRequest"), "responses": { "200": json_response("counts", "RollbackResponse"), "409": { "description": "stale_review" } } } },
        "/v1/contracts/{name}/verify": { "post": { "summary": "Run the contract’s verified questions — its regression suite (query role)", "responses": { "200": json_response("per-question outcomes; `failed` is non-zero when any moved", "VerifyResponse"), "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } },
        "/v1/metricviews/{name}/execute": { "post": { "summary": "Execute a `kind: semantic` QueryIntent against a metric view (query role): MEASURE() SQL compiled from the asset’s closed lists, gated on the fingerprint the last passing verify recorded. Returns an EvidenceBlock, or a typed Refusal as problem+json.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "metric_not_covered, or metric_view_changed / no passing verification on record" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/metricviews/{name}/verify": { "post": { "summary": "Run the metric view’s verified questions under the definition the source reports now, and record that definition’s fingerprint (rw)", "responses": { "200": json_response("per-question outcomes plus `fingerprint`; `failed` is non-zero when any moved", "VerifyResponse"), "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } },
        "/v1/dataviews/{name}/execute": { "post": { "summary": "Execute a `kind: semantic` QueryIntent against a native data view (query role): the declared aggregates over one fact table, gated on the table definition’s verified fingerprint.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "metric_not_covered, or metric_view_changed / no passing verification on record" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/dataviews/{name}/verify": { "post": { "summary": "Run the data view’s verified questions and record the table definition’s fingerprint (rw)", "responses": { "200": json_response("per-question outcomes plus `fingerprint`", "VerifyResponse"), "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } }
      }
    });
    for (path, spec) in document["paths"].as_object_mut().expect("paths object") {
        if path.starts_with("/v1/") || matches!(path.as_str(), "/mcp" | "/healthdata") {
            let spec = spec.as_object_mut().expect("path object");
            let parameters = spec.entry("parameters").or_insert_with(|| json!([]));
            parameters
                .as_array_mut()
                .expect("path parameters")
                .push(json!({ "$ref": "#/components/parameters/ExpectedTenant" }));
            if matches!(
                path.as_str(),
                "/v1/assets"
                    | "/v1/datasources"
                    | "/v1/document-sources"
                    | "/v1/contracts"
                    | "/v1/query-documents"
                    | "/v1/metricviews"
                    | "/v1/dataviews"
                    | "/v1/mappings"
            ) {
                let post = spec.get_mut("post").expect("asset apply operation");
                post["parameters"] = json!([
                    { "$ref": "#/components/parameters/ExpectedAssetVersion" },
                    { "$ref": "#/components/parameters/DecisionReason" }
                ]);
                post["responses"]["200"] = json_response("applied", "ApplyResponse");
                post["responses"]["409"] =
                    json!({ "description": "immutable version conflict or stale_review" });
            }
            if let Some(post) = spec
                .get_mut("post")
                .filter(|_| path != "/v1/assets/validate")
            {
                let parameters = post
                    .as_object_mut()
                    .expect("post operation")
                    .entry("parameters")
                    .or_insert_with(|| json!([]));
                parameters
                    .as_array_mut()
                    .expect("operation parameters")
                    .push(json!({ "$ref": "#/components/parameters/DecisionId" }));
            }
            for method in ["get", "post"] {
                if let Some(op) = spec.get_mut(method) {
                    let status = &mut op["responses"]["403"];
                    let description = status["description"].as_str().map_or_else(
                        || "tenant_mismatch or tenant_unverified".into(),
                        |text| format!("{text}; or tenant_mismatch or tenant_unverified"),
                    );
                    status["description"] = json!(description);
                }
            }
        }
    }
    document
}

#[cfg(test)]
mod tests {
    #[test]
    fn healthdata_documents_expected_tenant_and_problem_response() {
        let doc = super::document();
        let path = &doc["paths"]["/healthdata"];
        assert!(path["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|parameter| { parameter["$ref"] == "#/components/parameters/ExpectedTenant" }));
        let forbidden = &path["get"]["responses"]["403"];
        assert_eq!(
            forbidden["description"],
            "tenant_mismatch or tenant_unverified"
        );
        assert_eq!(
            forbidden["content"]["application/problem+json"]["schema"]["$ref"],
            "#/components/schemas/Problem"
        );
    }

    use super::*;
    use crate::document_sources::{AcknowledgeResponse, ResetPassResponse};
    use crate::rest::ReadyResponse;
    use munarium_matrix_types::dto::*;
    use serde_json::Value;

    fn assert_shape(doc: &Value, schema: &Value, body: &Value, at: &str) {
        if let Some(reference) = schema["$ref"].as_str() {
            let pointer = reference.strip_prefix('#').expect("local schema reference");
            return assert_shape(doc, doc.pointer(pointer).expect(pointer), body, at);
        }
        if schema == &json!({}) {
            return;
        }

        let kind = match body {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_f64() => "number",
            Value::Number(_) => "integer",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        assert!(
            schema["type"] == kind
                || schema["type"]
                    .as_array()
                    .is_some_and(|types| types.contains(&json!(kind))),
            "{at}: expected {kind} in {schema}"
        );
        if let Some(variants) = schema["enum"].as_array() {
            assert!(variants.contains(body), "{at}: invalid enum value {body}");
        }
        if let Some(fields) = body.as_object() {
            if let Some(required) = schema["required"].as_array() {
                for field in required {
                    let field = field.as_str().unwrap();
                    assert!(fields.contains_key(field), "{at}: missing required {field}");
                }
            }
            for (field, value) in fields {
                let property = &schema["properties"][field];
                assert!(property.is_object(), "{at}: undocumented field {field}");
                assert_shape(doc, property, value, &format!("{at}.{field}"));
            }
        }
        if let Some(items) = body.as_array() {
            for item in items {
                assert_shape(doc, &schema["items"], item, &format!("{at}[]"));
            }
        }
    }

    fn wire<T: serde::de::DeserializeOwned + serde::Serialize>(body: Value) -> Value {
        let dto: T = serde_json::from_value(body.clone()).unwrap();
        let serialized = serde_json::to_value(dto).unwrap();
        assert_eq!(serialized, body, "serialized DTO differs from wire fixture");
        serialized
    }

    #[test]
    fn management_schemas_distinguish_omitted_fields_from_required_wire_fields() {
        let doc = document();
        let schemas = &doc["components"]["schemas"];
        for (name, fields) in [
            (
                "ApplyResponse",
                &["asset_ref", "kind", "unchanged", "findings"][..],
            ),
            ("ValidateResponse", &["valid", "findings"]),
            ("Finding", &["code", "path", "message"]),
            (
                "AssetSummary",
                &["asset_ref", "name", "version", "kind", "created_at"],
            ),
            (
                "VerifyResponse",
                &["contract", "passed", "failed", "questions"],
            ),
            ("VerifiedQuestionResult", &["question", "ok", "failures"]),
            (
                "PromotionStatus",
                &["mapping", "mode", "promoted", "authority_scopes"],
            ),
            (
                "PromotionGates",
                &[
                    "identity_precision",
                    "value_conformance",
                    "min_identity_precision",
                    "min_value_conformance",
                    "observations",
                    "run_id",
                ],
            ),
            (
                "MappingRun",
                &[
                    "run_id",
                    "state",
                    "observations",
                    "discrepancies",
                    "ambiguous",
                    "findings_filed",
                    "proposals",
                ],
            ),
            (
                "QueryDocumentSliceStatus",
                &["slice", "job_id", "state", "refusal", "path", "published"],
            ),
            ("ResetPassResponse", &["assetRef", "reset"]),
        ] {
            let required = schemas[name]["required"].as_array().expect(name);
            assert_eq!(required.len(), fields.len(), "{name}: {required:?}");
            for field in fields {
                assert!(
                    required.contains(&json!(field)),
                    "{name}: {field} must be required"
                );
            }
        }
    }

    #[test]
    fn management_schemas_reject_null_for_omitted_fields() {
        let doc = document();
        let schemas = &doc["components"]["schemas"];
        let refusal = &schemas["QueryDocumentSliceStatus"]["properties"]["refusal"];
        for (name, schema, fields) in [
            ("AssetSummary", &schemas["AssetSummary"], &["source"][..]),
            ("Finding", &schemas["Finding"], &["line"]),
            (
                "VerifyResponse",
                &schemas["VerifyResponse"],
                &["fingerprint"],
            ),
            (
                "VerifiedQuestionResult",
                &schemas["VerifiedQuestionResult"],
                &["rows", "logical_result_hash"],
            ),
            (
                "PromotionStatus",
                &schemas["PromotionStatus"],
                &[
                    "promoted_version",
                    "decision_id",
                    "promoted_at",
                    "gates",
                    "latest_run",
                ],
            ),
            ("MappingRun", &schemas["MappingRun"], &["ended_at"]),
            (
                "QueryDocumentSliceStatus.refusal",
                refusal,
                &["source_id", "retry_after_seconds"],
            ),
        ] {
            let required = schema["required"].as_array().expect(name);
            for field in fields {
                assert!(
                    !required.contains(&json!(field)),
                    "{name}.{field} must be optional"
                );
                let property = &schema["properties"][field];
                let definition = match property["$ref"].as_str() {
                    Some(reference) => doc
                        .pointer(reference.strip_prefix('#').expect("local schema reference"))
                        .expect(reference),
                    None => property,
                };
                // Utoipa emits a type array or a oneOf with a null branch for Option.
                assert!(
                    definition["type"]
                        .as_str()
                        .is_some_and(|kind| kind != "null"),
                    "{name}.{field} must have a non-null type: {property}"
                );
            }
        }
        // Refusal.detail can be Some(Value::Null).
        assert!(!refusal["required"]
            .as_array()
            .unwrap()
            .contains(&json!("detail")));
    }

    #[test]
    fn management_success_schemas_match_serialized_responses() {
        let doc = document();
        let check = |method: &str, path: &str, status: &str, body: Value| {
            let schema = &doc["paths"][path][method]["responses"][status]["content"]
                ["application/json"]["schema"];
            assert_shape(&doc, schema, &body, path);
        };
        check("get", "/readyz", "200", json!(ReadyResponse { ok: true }));
        let principal = json!({
            "tenant": "demo", "roles": ["rw"], "operator": true,
            "issuer": "https://issuer.example", "subject": "demo-operator",
            "display_name": "Demo Operator", "actor": "https://issuer.example#demo-operator",
            "via": "server-console", "auth_disabled": false
        });
        let applied = wire::<ApplyResponse>(json!({
            "asset_ref": "demo@1", "kind": "QueryContract", "unchanged": false, "findings": [],
            "principal": principal
        }));
        check("post", "/v1/assets", "200", applied.clone());
        check(
            "post",
            "/v1/assets/validate",
            "200",
            wire::<ValidateResponse>(json!({
                "valid": false,
                "findings": [
                    {"code": "missing_field", "message": "missing name", "path": "metadata.name", "line": 2},
                    {"code": "missing_field", "message": "missing version", "path": "metadata.version"}
                ]
            })),
        );

        let assets = wire::<AssetListResponse>(json!({"assets": [
            {"asset_ref": "demo@1", "name": "demo", "version": 1, "kind": "QueryContract",
             "created_at": "2026-01-01T00:00:00Z", "source": "demo-db"},
            {"asset_ref": "demo-db@1", "name": "demo-db", "version": 1, "kind": "DataSource",
             "created_at": "2026-01-01T00:00:00Z"}
        ]}));
        for kind in [
            "datasources",
            "document-sources",
            "contracts",
            "query-documents",
            "metricviews",
            "dataviews",
            "mappings",
        ] {
            let path = format!("/v1/{kind}");
            check("get", &path, "200", assets.clone());
            check("post", &path, "200", applied.clone());
            let detail = format!("{path}/{{name}}");
            let content = &doc["paths"][&detail]["get"]["responses"]["200"]["content"];
            assert_eq!(content["text/yaml"]["schema"]["type"], "string", "{detail}");
        }

        check(
            "post",
            "/v1/datasources/{name}/probe",
            "200",
            wire::<ProbeResponse>(json!({
                "principal": principal, "source": "demo-db", "reachable": true, "breaker": "closed"
            })),
        );
        check(
            "post",
            "/v1/datasources/{name}/introspect",
            "200",
            wire::<IntrospectResponse>(json!({
                "principal": principal, "source": "demo-db",
                "posture": {"ok": true, "principal": "source-reader", "checks": []},
                "tables": []
            })),
        );

        let verified = wire::<VerifyResponse>(json!({
            "principal": principal, "contract": "demo@1",
            "passed": 1, "failed": 1, "fingerprint": "sha256:abc",
            "questions": [
                {"question": "Count rows", "ok": true, "rows": 1, "logical_result_hash": "sha256:def", "failures": []},
                {"question": "Count orders", "ok": false, "failures": ["unexpected result"]}
            ]
        }));
        for kind in ["contracts", "metricviews", "dataviews"] {
            check(
                "post",
                &format!("/v1/{kind}/{{name}}/verify"),
                "200",
                verified.clone(),
            );
        }
        check(
            "post",
            "/v1/contracts/{name}/verify",
            "200",
            wire::<VerifyResponse>(json!({
                "contract": "demo@1", "passed": 0, "failed": 0, "questions": []
            })),
        );

        let promotion = wire::<PromotionStatus>(json!({
            "mapping": "demo@1", "mode": "authoritative", "promoted": true,
            "promoted_version": 1, "decision_id": "demo-decision", "promoted_at": "2026-01-01T00:00:00Z",
            "authority_scopes": 1,
            "gates": {"identity_precision": 0.98, "value_conformance": 0.99,
                      "min_identity_precision": 0.95, "min_value_conformance": 0.95,
                      "observations": 100, "run_id": null},
            "latest_run": {"run_id": "demo-run", "state": "ok", "observations": 100,
                           "discrepancies": 0, "ambiguous": 0, "findings_filed": 0,
                           "proposals": 1, "ended_at": "2026-01-01T00:00:00Z"}
        }));
        check(
            "get",
            "/v1/mappings/{name}/promotion",
            "200",
            promotion.clone(),
        );
        let mut promotion = promotion;
        promotion["principal"] = principal.clone();
        check(
            "post",
            "/v1/mappings/{name}/promote",
            "200",
            wire::<PromotionStatus>(promotion),
        );
        check(
            "post",
            "/v1/mappings/{name}/demote",
            "200",
            wire::<PromotionStatus>(json!({
                "mapping": "demo@1", "mode": "observe", "promoted": false, "authority_scopes": 0,
                "principal": principal
            })),
        );
        check(
            "post",
            "/v1/mappings/{name}/rollback",
            "200",
            wire::<RollbackResponse>(json!({
                "mapping": "demo@1", "decision_id": "demo-decision", "superseded": 1,
                "skipped_no_prior": 0, "already_rolled_back": 0, "disputed": 0, "principal": principal
            })),
        );

        check(
            "get",
            "/v1/query-documents/{name}/slices",
            "200",
            wire::<crate::query_documents::SliceList>(json!({
                "slices": [
                    {"slice": "2026-01-01", "job_id": null, "state": "not_run",
                     "refusal": null, "path": null, "published": false},
                    {"slice": "2026-01-02", "job_id": "demo-job", "state": "failed", "path": null,
                     "refusal": munarium_matrix_core::Refusal::invalid("query_document_slice_changed", "fixture changed"),
                     "published": false},
                    {"slice": "2026-01-03", "job_id": "demo-job-2", "state": "done",
                     "refusal": null, "path": "reports/demo.md", "published": true}
                ]
            })),
        );
        let job = wire::<JobAccepted>(json!({
            "principal": principal, "accepted": 1, "jobs": ["demo-job"], "detail": "queued"
        }));
        check("post", "/v1/datasources/{name}/sync", "200", job.clone());
        check(
            "post",
            "/v1/document-sources/{name}/sync",
            "202",
            job.clone(),
        );
        check(
            "post",
            "/v1/query-documents/{name}/runs",
            "200",
            job.clone(),
        );
        check("post", "/v1/mappings/{name}/run", "200", job);
        let whoami = serde_json::from_value::<WhoAmIResponse>(principal.clone()).unwrap();
        let reset = json!(ResetPassResponse {
            asset_ref: "demo@1".into(),
            reset: false,
            principal: Some(whoami.clone()),
        });
        assert_eq!(
            reset,
            json!({"assetRef": "demo@1", "reset": false, "principal": principal})
        );
        check(
            "post",
            "/v1/document-sources/{name}/reset-pass",
            "200",
            reset,
        );
        check(
            "post",
            "/v1/document-denials/{id}/acknowledge",
            "200",
            json!(AcknowledgeResponse {
                id: "demo-denial".into(),
                acknowledged: true,
                principal: Some(whoami),
            }),
        );
    }

    #[test]
    fn the_document_is_valid_json_and_names_every_meta_route() {
        let d = super::document();
        for path in ["/healthz", "/readyz", "/version", "/openapi.json", "/docs"] {
            assert!(d["paths"][path].is_object(), "missing {path}");
        }
        // Meta routes are unauthenticated; the rest inherit the bearer scheme.
        assert_eq!(
            d["paths"]["/healthz"]["get"]["security"],
            serde_json::json!([])
        );
        assert!(d["paths"]["/v1/journal"]["get"]["security"].is_null());
    }

    #[test]
    fn journal_describes_filters_and_the_page_response() {
        let d = super::document();
        let get = &d["paths"]["/v1/journal"]["get"];
        let parameters = get["parameters"].as_array().unwrap();
        for name in [
            "kind",
            "source",
            "refusals",
            "limit",
            "from",
            "to",
            "asset",
            "request_id",
            "cursor",
        ] {
            assert!(parameters
                .iter()
                .any(|p| p["name"] == name && p["in"] == "query"));
        }
        assert_eq!(
            get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/JournalListResponse"
        );
        let page = &d["components"]["schemas"]["JournalListResponse"]["properties"];
        assert_eq!(
            page["entries"]["items"]["$ref"],
            "#/components/schemas/JournalEntry"
        );
        assert!(page["next_before"].is_object());
    }

    #[test]
    fn the_document_describes_the_full_surface_not_one_roles_view() {
        // The spec is what a client codes against, so it must name every route
        // the product has — including the ones a given container 404s on.
        let d = super::document();
        for path in [
            "/v1/contracts/{name}/execute",
            "/v1/contracts/{name}/verify",
            "/v1/metricviews/{name}/execute",
            "/v1/metricviews/{name}/verify",
            "/v1/dataviews/{name}/execute",
            "/v1/dataviews/{name}/verify",
            "/v1/datasources/{name}/sync",
            "/v1/mappings/{name}/run",
        ] {
            assert!(
                d["paths"][path]["post"].is_object(),
                "the spec must describe {path} even though only one role serves it"
            );
        }
    }
}

#[cfg(test)]
mod drift {
    fn served_paths() -> Vec<String> {
        // The management reads are mounted from their own module by one
        // merge line in the router.
        [include_str!("rest.rs"), include_str!("management.rs")]
            .concat()
            .split(".route(")
            .skip(1)
            .filter_map(|args| args.trim_start().strip_prefix('"'))
            .filter_map(|path| path.split_once('"').map(|(path, _)| path.to_string()))
            .collect()
    }

    /// Every route the router serves is declared in the OpenAPI document, and
    /// every declared path is served.
    ///
    /// Matrix's CI checked only that the spec PARSED, so
    /// `/v1/mappings/{name}/gate-history` was routed, client-callable and
    /// undeclared for a whole phase, and `/docs` advertised four routes that
    /// answered 404. The server tree has had this check from the start; this is its
    /// twin.
    ///
    /// The router is read from the source rather than introspected, because
    /// axum's `Router` does not expose its paths and a role-dependent router
    /// cannot be walked without standing three of them up.
    #[test]
    fn every_served_route_is_declared_and_every_declared_route_is_served() {
        let served = served_paths();
        assert!(
            served.len() > 15,
            "the route scrape found only {} routes — the parser has drifted from rest.rs",
            served.len()
        );

        let doc = crate::openapi::document();
        let declared: Vec<String> = doc["paths"]
            .as_object()
            .expect("paths is an object")
            .keys()
            .cloned()
            .collect();

        // The ops plane (/metrics) lives on its own listener and is out of
        // this document by design.
        let undeclared: Vec<&String> = served.iter().filter(|r| !declared.contains(r)).collect();
        assert!(
            undeclared.is_empty(),
            "routes served but NOT in openapi.json: {undeclared:?}"
        );

        let unserved: Vec<&String> = declared
            .iter()
            .filter(|d| !served.contains(d) && !d.starts_with("/metrics"))
            .collect();
        assert!(
            unserved.is_empty(),
            "paths declared in openapi.json but NOT served: {unserved:?}"
        );
    }

    /// Every route `/docs` names is one the router actually serves.
    ///
    /// The page advertised `introspect`, `probe`, `/v1/syncs` and
    /// `/v1/reports/*` for months. Two of those now exist; the other two were
    /// never built, and a landing page that sends an operator to a 404 is
    /// worse than one that says less.
    #[test]
    fn the_docs_page_only_names_routes_that_answer() {
        let src = include_str!("rest.rs");
        let served = served_paths();

        // The page writes `/v1/datasources/{name}/introspect|probe|sync` as one
        // token; split the alternation back out before comparing.
        let page = src
            .split("<h1>munarium-matrix</h1>")
            .nth(1)
            .expect("the docs page is inline in this file");
        let page = &page[..page.find("</body>").expect("page end")];

        for raw in page.split("<code>").skip(1) {
            let token = &raw[..raw.find("</code>").expect("closing code tag")];
            if !token.starts_with("/v1/") {
                continue;
            }
            let (base, alts) = match token.rsplit_once('/') {
                Some((b, last)) if last.contains('|') => (b.to_string(), last.split('|').collect()),
                _ => (token.to_string(), vec![]),
            };
            let candidates: Vec<String> = if alts.is_empty() {
                vec![base]
            } else {
                alts.iter().map(|a| format!("{base}/{a}")).collect()
            };
            for c in candidates {
                assert!(
                    served.iter().any(|s| s == &c),
                    "/docs names `{c}`, which no route serves"
                );
            }
        }
    }
}
