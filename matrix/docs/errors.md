# The refusal registry

**G7: Matrix answers with a typed refusal instead of a degraded answer or a
generic connector error.** This is the vocabulary.

The normative definition is
[`contract/refusal.schema.json`](../contract/refusal.schema.json), which is
vendored into the server tree. This document explains it and lists what a
deployment can actually meet.

## Two fields, and only one of them is closed

```json
{
  "contract_version": "0.1.0",
  "class": "exhausted",
  "code": "budget_exceeded",
  "message": "source 'crm' has 0 of 2 unit(s) left this hour and this execution needs 1",
  "retry_after_seconds": 1800
}
```

**`class` is CLOSED and is what a consumer switches on.** Six values, and they
will not grow without a contract MAJOR.

**`code` is OPEN and is what an operator reads.** A consumer that meets a code
it does not know **must fall back to the class**. That rule is what lets Matrix
add a precise code — `cdc_slot_wrong_plugin`, say — without breaking a caller
written before it existed.

Getting this backwards is the mistake the design is shaped to prevent: a client
that switches on `code` breaks on every new adapter, and a client that only
logs `class` throws away everything an operator needs.

## The six classes

| Class | What it means | Retry? | HTTP |
|---|---|---|---|
| `not_covered` | This layer cannot answer this question **at all**. Not a state — a shape. | No | 422 |
| `unavailable` | The source or a dependency is down. | Yes | 503 |
| `denied` | Policy said no. | Not without a different principal | 403 |
| `incomplete` | Something came back, but it cannot support a completeness or exactness claim. The server may still show it, **labelled**. | Sometimes | 200 |
| `invalid` | The intent was malformed or contradicts the contract. A bug, not a state. | No | 400 |
| `exhausted` | A budget, row cap, byte cap or deadline stopped it. | Yes, later | 429 |

`incomplete` answering **200** is deliberate and is the one row worth pausing
on. An incomplete result is a real answer — rows that came back, honestly
labelled as not covering everything — and turning it into an error would throw
away evidence a reader can use, while turning it into a silent success would be
the exact failure G4 exists to prevent.

`retry_after_seconds` is present when the service can say *when*. A caller
pacing an `exhausted` refusal should not have to guess.

### Operator CLI outcomes

`mxctl` prints request failures and REST problem details to stderr and exits
with status 1. For a completed probe that reports an unreachable source, the
JSON result goes to stdout and the exit status is also 1. Validation findings
that invalidate a draft and failed verification questions use status 3.
See the [operator command table](ops/runbooks.md#operate-matrix-when-server-is-unavailable).

## The codes

Codes are grouped by the operation that can produce them. The repository's
coverage test checks that refusal constructors in the workspace name codes
listed here.

### Shape and policy

| Code | Class | Meaning, and what to do |
|---|---|---|
| `not_covered` | not_covered | The generic form. A contract, view or collection cannot answer this. For Cosmos, cross-partition aggregation is not supported; pin every partition-key component in the query or derive a total over the sealed cells. Cross-partition `ORDER BY` is also unsupported by the direct gateway path. |
| `contract_not_found` | not_covered | No asset by that name in this tenant's registry. Check `mxctl list`. |
| `adapter_not_available` | not_covered | This build has no registered adapter or document connector for the kind named by the asset. See the [adapter support matrix](adapters/build-matrix.md) and [document connector registration](adapters/document-sources.md#registration-in-15). |
| `policy_denied` | denied | The authorization class does not permit this read. |
| `policy_delegation_unavailable` | denied | The selected authorization class or its credential cannot be used for the operation. Check the source's class declaration and adapter support. |
| `class_selection_ambiguous` | denied | Two or more authorization classes share the highest access level, so there is no single class to read under. Interactive mode B compares the classes the session dominates; contract and view verification compare every class the source declares. Nothing is executed and no budget is spent. The message names the tied classes and the level. Explicit class selection is not available in this release: give the classes distinct access levels, or declare them on separate DataSources. See [how a class is chosen](guides/mode-b-query.md#how-a-class-is-chosen). |
| `sync_destination_not_isolated` | denied | Matrix cannot verify separate destinations for a multi-class sync. Give each class its own destination, or split the source. |
| `too_many_classes` | invalid | A collection carries exactly one class; this asset asked for several. |
| `required_evidence_not_permitted` | denied | The session cannot see evidence the answer would need. |
| `egress_denied` | denied | The host is not in the source's allowlist. Default-deny is working. |
| `credential_unresolved` | invalid | `credentialRef` names a secret the deployment does not provide. |
| `asset_invalid` | invalid | The asset does not satisfy its own grammar. Validation says which rule. |
| `invalid_asset` | invalid | A document-source request or response failed validation. Check the connector configuration, pagination state and documented response shape. |
| `invalid_config` | invalid | The adapter's connection block is unusable — a missing host, a scheme where a bare name belongs. |
| `decision_required` | invalid | A promotion, demotion or rollback needs the operator's decision id. |
| `stale_review` | invalid | HTTP 409. The reviewed promotion, promotion run, document pass or asset version changed or is absent. Read the current state before confirming again. |

### Execution

| Code | Class | Meaning, and what to do |
|---|---|---|
| `source_unavailable` | unavailable | The source could not be reached, or a peer this role needs is unset. |
| `source_stale` | incomplete | The result is older than the freshness bound the profile set. |
| `deadline_exceeded` | exhausted | The intent's deadline passed. Raise it, or narrow the question. |
| `budget_exceeded` | exhausted | `budgetPerHour` is spent for this source. `retry_after_seconds` says when. |
| `rate_limited` | exhausted | The engine pushed back. |
| `result_too_large` | exhausted | A result exceeds its row or byte budget, or a document-source cursor exceeds 65,536 UTF-8 bytes. |
| `result_truncated` | incomplete | Rows came back, and they are not all of them. **Never equal to a complete result** — the logical hash differs by construction. Cosmos also refuses an aggregate when direct execution reports continuation or distribution; narrow the partition query or derive a total over sealed cells. |
| `partial_result` | incomplete | Some part of a multi-part read did not complete. |
| `statement_refused` | invalid | The compiler's allowlist walk refused the statement. |
| `schema_drift` | invalid | The source's schema is not the one the contract was verified against. Spends budget: the ENGINE rejected it, so the source was reached. |
| `snapshot_expired` | unavailable | The snapshot the read pinned is gone. Re-read. |
| `seal_failed` | invalid | Matrix refused an oversized inline seal or Server rejected the request. The message names the [inline limit](guides/mode-b-query.md#raising-the-inline-seal-limit) or gives the Server's reason. |
| `result_not_identifiable` | invalid | The result declares neither key columns nor a total ordering, so it cannot be sealed at all. |
| `query_document_history_required` | invalid | Bind Date parameters to the slice for current captures without preserved history. For past slices, declare preserved history and use `effectiveTimeFields` to name an effective-time field in `reads.columns` for each source. Bound each table alias directly to a slice-bound Date parameter and use the [historical filter allowlist](guides/query-documents.md#historical-slices) in reviewed and compiled statements. A past-slice statement must also follow the guide's [text rules](guides/query-documents.md#historical-slices), in the reviewed and the compiled statement. Comments are refused in every form (`--`, `/* */`, `#`), and those markers are refused anywhere, including inside a string. Quoting: a string is a plain single-quoted literal with no prefix, dollar quoting or embedded quote; a quoted identifier uses double quotes for PostgreSQL and DynamoDB PartiQL or backticks for MySQL, and SQL Server and Cosmos use bare identifiers. Numbers are digits with an optional decimal fraction; hexadecimal and exponent forms are refused. Grammar: filters accept comparisons, `AND`, parentheses, `IS NULL`, `IS NOT NULL` and `IN` with a literal list; `OR`, `BETWEEN`, `CASE`, `LIKE`, functions, arithmetic, subqueries, set operations, `HAVING` and outer or cross joins are refused, as are backslashes, brackets, semicolons and non-ASCII text outside string literals. A capture for the current date keeps the ordinary contract rules. |
| `query_document_future_slice` | invalid | A query-document slice is in the future. Run it on or after the slice date. |
| `query_document_slice_changed` | invalid | A slice path is already reserved for a different result. Preserve it and choose a new document name for a revised capture. |

### Semantic views

| Code | Class | Meaning, and what to do |
|---|---|---|
| `metric_not_covered` | not_covered | A measure, dimension or filter outside the asset's closed lists — or an adapter with no semantic layer. |
| `metric_view_changed` | not_covered | The source's definition moved since it was verified. **Verify it again before it executes.** Spends budget: the definition was read to compare. |

### Materialization and the change feed

| Code | Class | Meaning, and what to do |
|---|---|---|
| `sync_not_covered` | not_covered | The adapter cannot materialize in the mode asked for. |
| `checkpoint_gap` | incomplete | The checkpoint is behind what the source can still replay. Resnapshot. |
| `cdc_checkpoint_gap` | incomplete | The Delta/WAL position is no longer available. The worker resnapshots rather than report coverage it lacks. |
| `cdc_class_credentials_not_supported` | invalid | PostgreSQL CDC does not support class-specific credentials. Use source-native authorization or another sync mode. |
| `cdc_slot_missing` | not_covered | No replication slot. The message carries the statement that creates one — Matrix will not create it, because a slot retains WAL until something consumes it and creating one implicitly would make Matrix the author of a full disk. |
| `cdc_slot_wrong_plugin` | invalid | The slot decodes with `test_decoding`, which **bypasses RLS and column privileges entirely**. Only `pgoutput` with a publication is accepted. |
| `cdc_role_lacks_replication` | denied | The principal cannot read the stream. |
| `cdc_publication_missing` | not_covered | No publication carries this table. |
| `cdc_publication_projection_mismatch` | invalid | The publication's column list does not match what the mapping projects. |
| `cdc_publication_bypasses_row_policy` | denied | The publication has no row filter on a row-secured table, so the feed would carry rows the reader cannot see. |
| `cdc_unchanged_toast` | incomplete | An unchanged TOASTed value is not in the stream; the record cannot be rendered whole. |
| `cdc_truncate_not_covered` | not_covered | `TRUNCATE` has no per-row representation. |
| `cdc_stream_malformed`, `cdc_unsupported_message` | unavailable / not_covered | The decoder met something it will not guess at. |

### Reconciliation

| Code | Class | Meaning, and what to do |
|---|---|---|
| `identity_ambiguous` | not_covered | Two rows in one scope resolve to one ledger subject. **Ambiguity never merges.** |
| `ledger_volume_exceeded` | exhausted | The pass would exceed the mapping's declared finding or proposal ceiling. Refused **before it writes anything** — a dry pass counts first. |
| `batch_unserializable` | invalid | The observation batch could not be rendered. |

### Adapter configuration and wiring

Raised before a source is reached — a deployment that is not wired, rather than
a source that misbehaved.

| Code | Class | Meaning, and what to do |
|---|---|---|
| `missing_credential` | invalid | The source declares no `credentialRef`, and there is no ambient credential to fall back to **by design**. |
| `databricks_host_unset`, `databricks_client_id_unset`, `databricks_auth_unknown` | invalid | **Enterprise adapter.** The Databricks connection block is incomplete or names an auth kind that build does not implement. A core build never reaches these: it refuses the adapter first, with `adapter_not_available`. |
| `landing_root_unset` | invalid | A `file` landing source with no root configured. |
| `missing_manifest` | not_covered | A landing export with no manifest — there is nothing to state coverage from. |
| `registry_corrupt` | invalid | Stored asset bytes do not parse. Something wrote to the registry underneath the service. |
| `wrong_kind` | invalid | The asset named is not of the kind the route expects. |
| `empty_statement` | invalid | A contract compiled to nothing. |
| `http_client` | unavailable | An outbound HTTP client could not be constructed. |

### Decoding and typing

| Code | Class | Meaning, and what to do |
|---|---|---|
| `unmapped_type` | not_covered | A source type canon@1 does not model. Refused **by name** rather than guessed — a value under a type nothing downstream can verify is worse than no value. |
| `decimal_without_scale` | invalid | An exact decimal with no declared scale has no canonical form. |
| `row_width_mismatch` | invalid | A row's cell count disagrees with the declared schema. |
| `decode_failed`, `response_unreadable` | unavailable | The engine's bytes could not be read as this build expects. |
| `transport` | unavailable | The request did not complete. |

### Engine state

| Code | Class | Meaning, and what to do |
|---|---|---|
| `statement_timeout` | unavailable | The statement did not finish inside the deadline. It is cancelled best-effort, because a warehouse keeps billing a statement nobody is waiting for. |
| `statement_unidentified` | unavailable | The engine reported a pending statement with no id, so it cannot be polled. |
| `still_running`, `unknown_state` | unavailable | The engine reported a state this build does not treat as terminal. |
| `snapshot_isolation_unavailable` | not_covered | SQL Server: a consistent view was asked for and the database does not offer one, so no snapshot marker may be claimed. |
| `token_malformed` | unavailable | An auth response did not carry a usable token. |

### Change feeds

| Code | Class | Meaning, and what to do |
|---|---|---|
| `cdf_not_enabled_or_supported` | not_covered | **Enterprise adapter.** The table has no change feed. Materializing by watermark instead is refused, because a watermark read cannot see a delete. |
| `delta_version_expired` | not_covered | **Enterprise adapter.** The pinned source version is past the platform's retention window. |
| `cdf_checkpoint_gap` | incomplete | The pinned version is no longer available; the worker resnapshots rather than report coverage it lacks. Emitted by the Postgres logical-replication path in this repository. |

### Promotion

| Code | Class | Meaning, and what to do |
|---|---|---|
| `promotion_gate_identity` | not_covered | Identity precision is below the configured minimum. The message carries both numbers and the run. |
| `promotion_gate_conformance` | not_covered | Value conformance is below the configured minimum, likewise. |
| `subject_template_unfillable` | invalid | A mapping's `subjectTemplate` has a placeholder the row cannot fill. |

### Conversational planners

| Code | Class | Meaning, and what to do |
|---|---|---|
| `genie_asset_not_allowed` | denied | The proposal named a trusted asset outside the allowlist, generated SQL where none is admitted, or a space this source does not declare. |
| `genie_plan_unpinned` | not_covered | **A label, not a failure.** The sealed bytes are replayable; the decision that produced the query is not, because no vendor API exposes a space's configuration. |
| `planner_mode_unknown` | invalid | Mode must be `assist` or `evaluation`. |
| `question_required` | invalid | Asking a model surface nothing costs money and answers nothing. |
| `genie_http`, `genie_malformed`, `genie_timeout`, `genie_unreachable`, `genie_failed` | unavailable | **Enterprise adapter.** The planner transport did not answer usefully. The policy half — `genie_asset_not_allowed`, `genie_plan_unpinned` — is core and is emitted by this repository. |

### Operator identity

These answer a `/v1` request that carries `X-Munarium-Operator-Token`, the
header Server's console uses to act for a signed-in operator, or
`X-Munarium-Console-Session` (1.6.0). The problem's `type` ends in the code
with `-` for `_`, and the body carries the typed refusal. The 403 messages
name no subject, group, tenant or rule. See
[operator identity](security/operator-identity.md).

| Code | Class | HTTP | Meaning, and what to do |
|---|---|---|---|
| `operator_token_invalid` | denied | 401 | The operator token did not verify: malformed or over 64 KiB, a symmetric or unknown algorithm, a key that does not fit the algorithm (an RSA header against an EC key, for example), wrong issuer or audience, an `azp` other than the audience, expired or not yet valid beyond 60 s of skew, an `exp` that is missing or not a number, an `nbf` that is present but not a number, bad signature, unknown key id, or the issuer's keys could not be fetched. The detail names the reason, never the token. Matrix does not fall back to the service token's role. A proxy with no `--cookie-refresh` keeps forwarding an expired token; sign in again. |
| `operator_not_mapped` | denied | 403 | The token verified, but no rule in `MUNARIUM_MATRIX_OPERATOR_MAP_FILE` grants this identity a Matrix role. Add a rule with a `matrix:` list. |
| `operator_groups_overage` | denied | 403 | The token verified, but the identity provider replaced its `groups` claim with a reference (`_claim_names`, or Entra's `hasgroups`), so no group rule can match. Matrix never follows the reference. Map application roles (`role:`) or groups assigned to the application. |
| `operator_mapping_ambiguous` | denied | 403 | Rules grant the identity roles in more than one tenant. Matrix refuses rather than choose by file order. |
| `tenant_mismatch` | denied | 403 | `X-Munarium-Expected-Tenant` differs from the credential's tenant or was sent more than once. gRPC returns `PERMISSION_DENIED` with the same code. |
| `tenant_unverified` | denied | 403 | The request included `X-Munarium-Expected-Tenant` while authentication was disabled. gRPC returns `PERMISSION_DENIED` with the same code. |
| `operator_tenant_mismatch` | denied | 403 | The operator's mapped tenant is not the service token's tenant. Fix the service token Server uses, or the rule's `tenant`. |
| `operator_auth_not_configured` | invalid | 400 | The request carries an operator token, but `MUNARIUM_MATRIX_OPERATOR_AUTH` is not `oidc`. The token is refused rather than ignored. |
| `console_session_invalid` | invalid | 400 | `X-Munarium-Console-Session` is not one value of 1 to 128 letters, digits, `.`, `_`, `:` or `-`. The header is a label only: a valid value grants and removes nothing, and this refusal is the only way it changes an answer. |

`operator_not_mapped` and `operator_tenant_mismatch` are separate codes on
purpose, as the 1.6.0 console plan specifies. Both go only to a caller that
already holds a valid Matrix service token, which in this path is Server.
The distinction tells Server's operator which of two different fixes
applies (a missing rule, or a service token for the wrong tenant). Neither
body names the subject, the tenant or the rule, so the code reveals only
that the identity is mapped somewhere, and only to a service-token holder.

A missing or wrong service token is still `401 unauthenticated`, checked
before the operator token, and a role check is still `403 forbidden`.

### Management reads

These answer the 1.6.0 management reads in the
[REST reference](api/rest.md#management--control-mgmt): the reports,
`/v1/jobs` and `/v1/config/effective`.

| Code | Class | HTTP | Meaning, and what to do |
|---|---|---|---|
| `management_parameter_invalid` | invalid | 400 | A query parameter is outside what the route accepts. Examples include a non-integer or out-of-range report `hours` or job `limit`, an unknown job `queue`, `kind` or `state`, a `source` with invalid characters, an invalid `cursor`, and a malformed or reversed journal time range. Start paging again from the first page after a cursor refusal. |

### Document sync and asset errors

Document connector failures use the shared refusal classes and codes.

| Connector failure | Matrix refusal |
|---|---|
| Vendor access denied, scope or egress check failed, or Confluence grant requires re-bootstrap | `policy_denied` |
| Service or transport unavailable, including throttling | `source_unavailable`. Throttling includes `retry_after_seconds`, rounded up and capped at 900 seconds. |
| Invalid connector configuration, cursor, request or vendor response | `invalid_asset` |
| File, page or cursor exceeds a byte limit | `result_too_large` |
| Unsupported media, an empty file, or a temporary file | `not_covered` |
| Listed version cannot be pinned | `source_stale` |

An item-level skip is recorded in the sync journal instead of failing the job
when the connector or worker can safely proceed. Skip reasons such as
`unsupported_media`, `too_large`, `empty`, `temporary`, `unavailable`,
`out_of_scope` and `version_changed` describe individual items. Folder skips
are also available through the source skips endpoint. `deleted`, `moved` and
`acl_removed` are pending denial event reasons.
See the [worker and operator workflow](adapters/document-sources.md#sync-and-apply-pending-denials).

Apply errors can return an `asset-invalid` HTTP problem with status `400`
for malformed YAML or `422` with a list of validation findings. Validate
returns `200` with `valid: false` and findings for either case. The findings
describe field errors, including invalid connector settings, missing secret
references, scope or class bindings and egress configuration. A conflicting
immutable version or Confluence grant key change returns `409` with the
`conflict` problem. See [REST asset operations](api/rest.md#registry--control).

| Validation finding | Field or correction |
|---|---|
| `document-source.max-bytes` | Set `spec.maxBytes` to 1–67,108,864. |
| `document-source.scope`, `document-source.glob`, `document-source.media-types` | Declare the vendor scope ID, supported path patterns and concrete media types. |
| `document-source.path-prefix` | Use a relative `scope.pathPrefix` of at most 1,024 UTF-8 bytes. Exclude `evidence`, paths starting with `evidence/`, colons, backslashes, NUL bytes and empty, `.` or `..` segments. |
| `document-source.egress` | List exact hosts or IP addresses without ports. |
| `document-source.connection`, `document-source.credential-ref` | Use non-secret settings and name credentials by reference. |
| `document-source.acl-mapping`, `document-source.source-class` | Declare one source class or map proven grants as required by the connector. |
| `document-source.targets` | Give each Server target a distinct credential, principal and disjoint relative `pathPrefix` of at most 900 UTF-8 bytes. The same reserved paths and character rules apply as for `scope.pathPrefix`. |
| `document-source.confluence` | Check the Confluence site, space, identity, auth mode, credential references and required hosts. |
| `document-source.folder` | Use a relative folder path, an empty host allowlist and credential list, a derived scope ID, and a configured source class; see the [folder configuration](adapters/local-folder.md#source-configuration). |
| `datasource.cosmos-no-database`, `datasource.cosmos-no-origin` | Declare the database and the account or emulator origin for the selected auth mode. |
| `datasource.dynamodb-scan` | Check the region and supported scan declaration, including the typed attributes, sync mode and watermark options. |

## Refusals in the journal

From 1.6.0 every refused write leaves a journal row with
`outcome = refused`, its class and its code, wherever the refusal was
raised: before the operation started (a source or contract that is not
registered, an asset that fails validation, an execute refused before the
budget step on REST, gRPC or MCP) as well as after. `GET /v1/journal?refusals=true` returns those
rows. A refusal that names an asset includes its registry kind as
`asset_kind` when Matrix can identify it. See [the journal](api/rest.md#audit--mgmt).

A typed refusal keeps the class and code above. Four HTTP problems that are
not typed refusals are journaled under their slug, with a class taken from
their status:

| Journal code | Class | When |
|---|---|---|
| `forbidden` | denied | A role check refused the caller (`403`, or gRPC `PERMISSION_DENIED`): `rw` for a write, `mgmt` for a management read or document-source administration. The row is filed under the caller's tenant and names the caller in `actor`. |
| `asset_invalid` | invalid | `POST /v1/assets` with invalid YAML or an invalid `X-Munarium-Expected-Asset-Version` (`400`), or an asset that fails validation (`422`). |
| `not_found` | not_covered | A document source or denial that does not exist (`404`). |
| `conflict` | invalid | An apply that conflicts with an immutable version (`409`). |

Authentication and expected-tenant refusals occur before Matrix has an
authorized caller and produce no journal row. REST and MCP count them in
`munarium_matrix_auth_refused_total`, labelled by status. A `5xx` without a
typed refusal is journaled with `outcome = failed` and no code, so the
refusals filter leaves it out.

A refused or failed sync, document-sync, query-document or mapping job keeps
the refusal's code and message in the job's `error_code` and `error_message`
columns, and its `run_id` names only the run it opened, if any. Before 1.6.0
the message was stored as the run id. Migration 0018 moves those messages to
`error_message`, without a code, because none was recorded. Each refused job
and every reconcile pass is also journaled, with `via = scheduler`, as
`sync`, `document_sync`, `query_document_run` or `reconcile`.

## Which refusals spend budget

A refusal that reached the source spends its unit; one that never left the
process does not. The predicate is `rest::source_was_touched`, and it is a
**policy** question rather than a formatting one:

- `invalid`, `not_covered` and `denied` are raised by the compiler, the binder
  or the policy check — before any statement exists — so the units go back.
- `unavailable`, `incomplete` and `exhausted` can only be known by *trying*, so
  the units are kept.
- Three codes override their class because the ENGINE answered:
  `schema_drift`, `deadline_exceeded` and `metric_view_changed`.

Refunding everything would let a caller hammer a source for free with requests
that always fail late. Keeping everything would charge for typos.

## Keeping this document honest

`munarium-matrix-core` carries a test that every code named in a
`Refusal` constructor or literal `Refusal::new` or `Refusal::invalid` call
appears in this file. Run `cargo test -p munarium-matrix-core
the_errors_registry_matches_the_vocabulary` to check coverage.
