<!-- SPDX-License-Identifier: Apache-2.0 -->
# Code Mode: the exception for agent-written code

**Status: accepted by the maintainer, 27 December 2026.** The maintainer accepted the exception and the recommendations for the [open items](#what-stays-open) the maintainer decides. Items that wait for evidence, or name another decider, stay open. This is the decision record that the [Code Mode page](../../../docs/roadmap/codemode.md#work-units) calls CM1 and the [release plan](../../../docs/roadmap/PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets) calls 1.7.0-B1. On 1 January 2027 the maintainer moved the large profile into the same release as the standard profile. The implementation notes and examples were also updated.

Statements about the current code were checked at revision `68271eb`. Limits, program rules and the sandbox design stay on the [Code Mode page](../../../docs/roadmap/codemode.md). This record owns the exception, the scope, the tool set and the result contract.

## The decision requested

Accept one exception to the MCP tool rules: a single tool, `compute_evidence`, may take a short JavaScript function written by an agent and run it over one sealed evidence table. The exception holds only while the program is contained and its result is marked `derived`.

Accepting this record also accepts the recommendation for each [open item](#what-stays-open) the maintainer decides, unless the maintainer changes it. Items that wait for evidence, or name another decider, stay open until then.

## The exception

**The rule.** The [tool-set design](../../../docs/roadmap/core.md#design) says: "A tool never takes a route, a method or a free-form query language." `compute_evidence` departs from the last part, because its `program` argument is source code.

**What it covers.** Only the `program` argument of `compute_evidence` in `run` mode. It is not a precedent for another tool, for SQL, or for Matrix, whose tools still take only declared parameters. A second tool that takes code needs its own record.

**What still applies.** Every other rule in the [MCP design](mcp-analysis.md#3-design-rules) and the [tool-set rules](../../../docs/roadmap/core.md#rules-every-set-keeps). In particular, the caller's own authority is checked on every call, the catalog is compiled, the invocation is recorded before anything runs, and tool names, descriptions and schemas contain no tenant data.

**The conditions.** Both must hold for every run:

1. **Containment.** The program runs once in the [separate compute worker](../../../docs/roadmap/codemode.md#the-sandbox), never in Server. It receives one table and returns one JSON value. It has no tools, network, file system, clock, randomness or credentials. All four sandbox layers and the limits are in force.
2. **Marking.** Every result carries `derived: true` and the rest of the [result contract](#the-result-contract). Server releases it only after the record of the completed run is saved.

**Why accept it.** Reading 100,000 rows takes 500 calls at today's 200 rows a page, and each call [reads the whole table again](../../src/munarium-server/src/evidence_api.rs). Every row also passes through the model, which then has to count.

| Alternative | Why it is not enough alone |
|---|---|
| Larger pages (UX11) | Ships first and solves small tables. Rows of a large table still pass through the model. |
| Reviewed [Matrix queries](../../../matrix/docs/guides/mode-b-query.md) | Preferred whenever one answers the question. Each question needs a query written and reviewed beforehand. |
| [Typed filters and counts](../../../docs/roadmap/application-apis.md#bounded-evidence-reads) | Safer than code, and the fallback if real questions turn out to be simple. They cover only the operations chosen in advance. |

The cost is a new service that runs code nobody has reviewed, a review of its containment, and results that nobody has checked for meaning.

## Scope

### What a program may do

It may read every row and column of one sealed CSV table that the caller may already read (see [D20](#results-and-records-before-170-a5)), compute with the [language features listed](../../../docs/roadmap/codemode.md#run), and return one JSON value within the output limit. That value may contain rows, so Code Mode does not hide rows from a caller.

It may not reach another table, tool, connector, session or earlier run. It may not write, seal, publish or ingest anything. It may not import code, build code from text, or wait for anything outside the function.

### Five controls

The installation must enable MCP and configure a worker. Each tenant controls a separate switch across all its sets. The switch starts off on installation and on the upgrade that introduces it. Later upgrades keep the operator's choice. An upgrade never adds scopes to a credential. All five controls apply to both `describe` and `run`.

| # | Control | Who holds it | In the code today |
|---:|---|---|---|
| 1 | The MCP endpoint is enabled and a compute worker is configured | Operator | `MUNARIUM_MCP` exists and is [off by default](../../src/munarium-server/src/mcp.rs). The worker setting is new (1.7.0-B3) |
| 2 | The tenant's `compute_evidence` switch is on. Turning it off blocks the tool in all that tenant's sets | Tenant operator | Stored with the tool sets, checked on each call and at release |
| 3 | A tool set containing the tool is enabled, and the credential may enter it | Operator and token issuer | The set claim must name the set. Without a claim the credential can enter only `research` |
| 4 | The credential has the scopes `mcp`, `evidence_read` and `evidence_code` | Token issuer | The first two exist. `evidence_code` is new, and issuance [refuses unknown scopes](../../src/munarium-access/src/lib.rs) |
| 5 | The caller may read this evidence: tenant, access level, compartments and retention | Access rules | Exists for `get_evidence` in [`resolve_readable`](../../src/munarium-server/src/evidence_api.rs) |

Controls 1 to 4 decide whether the tool is listed. A listing has no evidence ID. Control 5 can therefore refuse only a call. Server checks all five at the call and rechecks the switch, set, credential and evidence before release. A configured but unreachable worker leaves the tool listed. A run returns `compute-unavailable`.

Like every MCP tool, `compute_evidence` needs PostgreSQL. On the memory store, Server [refuses every tool call](../ops/mcp.md#enabling-it).

### Outside the standard profile

- Tables over 100,000 rows or 32 MiB. The large profile has separate limits in the same release.
- Parquet evidence, and more than one table in a program.
- Computing over rows the caller cannot read.
- A REST or gRPC route, and any helper in a client library. The tool is available over MCP only.
- Sealing or storing a result. Server keeps its digest, not its value.
- TypeScript compilation, packages and hosted execution.

## The tool set

- **The built-in `evidence` set** holds `get_evidence` and `compute_evidence` at `POST /mcp/evidence`. It starts disabled. Enabling this set and turning on the tenant switch are separate decisions.
- **Existing sets do not change.** `research` stays at `POST /mcp` with its six tools, including `get_evidence`. It cannot contain `compute_evidence`. A token without a set claim may enter `research` only.
- **Operator-defined sets** may include `compute_evidence`. The switch and the scopes still apply there.
- **The new scope is `evidence_code`.** It grants nothing by itself and nothing on a native route. No static token and no existing scope implies it.
- **A listing follows the token.** With access to the enabled `evidence` set, a token with only `mcp` and `evidence_read` sees `get_evidence`.

The set shares its name with the existing `evidence` scope, which allows a service to seal evidence. A reader of this set needs `evidence_read`, not `evidence`. The operator guide must say so.

## The result contract

The [Code Mode page](../../../docs/roadmap/codemode.md#results) shows the full replies. A successful `run` returns:

| Field | Meaning |
|---|---|
| `profile`, `mode` | `codemode-v1` and `run` |
| `derived` | Always `true` |
| `result` | The JSON value the program returned, at most 32 KiB |
| `rows` | The number of rows the worker parsed |
| `coverage` | What the manifest says about gaps: `truncated`, `rows_excluded`, `denied_columns` and `masked`. See [D19](#results-and-records-before-170-a5) |
| `evidence_id`, `artifact_hash` | The table that was read |
| `program_sha256` | SHA-256 of the program's UTF-8 bytes exactly as received |
| `result_sha256` | SHA-256 of the result in the canonical form set by [D21](#results-and-records-before-170-a5) |
| `worker` | A digest that identifies the worker version. See [D7](#the-worker-before-170-b2-and-170-b3) |
| `invocation_id` | The audit record of this run |

An absent `rows_excluded` is returned as `null`, never as `0`: it means unknown, not none. When the manifest has no redaction block, `denied_columns` and `masked` are `null` too. A table whose manifest says it was cut short is refused, so `truncated` is always `false` in a successful run.

`describe` returns no `derived` marking, because it computes nothing. It reads the manifest, never the table, and says whether the table can be computed over. A row count that differs from the manifest can only be found by `run`.

After Server commits a `run` invocation, every exit requires one completion record, including refusal, failure, cancellation and a decision to withhold the result. It records the outcome and available digests, worker version and resource use. Only a released result has a result digest. Server withholds the result if it cannot commit the completion. A crash can leave an invocation without a completion. The ordinary [MCP outcome](../../src/munarium-server/src/mcp_store.rs) alone cannot guarantee this ordering.

The evidence access log uses `compute` for a run and `manifest` for a description. The [access kind](../../src/munarium-store-pg/migrations/0023_evidence.sql) is free text. If Server sent the program and the evidence is still committed at completion, it stores the program text in a separate protected table (see [D2](#from-the-roadmap) and [D27](#results-and-records-before-170-a5)). The audit record identifies content by digest. Never log a program, row, result or credential.

`compute_evidence` takes no operation key. Server authorizes every `run` again and never retries it on its own. Like `get_evidence`, the tool has `idempotentHint: true`. Every admitted run still creates a new record.

A failure is an MCP tool error with a problem type and never carries a partial result. Text from the program can contain row values, so the message counts as output and is limited to 1 KiB.

**A successful result** identifies the sealed bytes, the program and the worker version. Server checked the caller's access and recorded the worker's report. The worker enforces containment. Its host counts the records and places the CSV bytes and record offsets in guest memory before execution. The guest decodes rows on demand. A fresh process with pipes for input and output runs each program. It cannot open files and no file passes data between runs.

Successful runs with identical bytes, program, limits and worker version give the same result digest. Cancellation, deadlines and service failures can interrupt a run.

**A caller may not conclude** that:

- the program answers the question, or that anyone reviewed it;
- the program used every row or its arithmetic was exact (JavaScript `Number()` can round decimal fractions and large integers, changing a sum's last digits);
- the user approved the program or the choice of table;
- the value describes the live source, or rows that were excluded or masked before sealing;
- row order means anything, unless the manifest identifies rows by position;
- the value is sealed evidence, a ledger claim or a governed figure. It cannot supply a number for a [governed report](../../../docs/roadmap/reporting.md#principles) or a [certified answer](../../../docs/roadmap/learning.md#l5-certified-answers).

Server returns the marking but cannot make a client display it. The [accuracy evaluation](../../../docs/roadmap/codemode.md#acceptance-tests) has to check how real clients present it.

## What stays open

D1 to D4 are the roadmap's own [open decisions](../../../docs/roadmap/codemode.md#open-decisions). The rest are points it leaves unsettled, or states in a way the current code does not support.

### From the roadmap

| # | Question | Who decides, and when | Recommendation |
|---|---|---|---|
| D1 | Which QuickJS-family interpreter, and no imports or an empty system interface? | Maintainer, on the trial's evidence, before 1.7.0-B3 | No imports, if the trial shows it can be maintained |
| D2 | How long are stored programs kept? The roadmap says no longer than the evidence. A manifest may have no expiry, and the [retention sweep is off by default](../security-posture.md), so by default both are kept | Maintainer, before 1.7.0-A5 | Delete a program when its evidence is purged, by the sweep or by an operator. Keep it while the evidence is under legal hold. Declare the stored-programs and completion tables in `server/retention/inventory.json` ([retention inventory](../ops/retention-inventory.md)). Tell operators that nothing is deleted while the sweep is off |
| D3 | Should a manifest list a column's allowed values? | Maintainer. It changes the Matrix contract | Not in 1.7.0. A program can return the distinct values |
| D4 | Should a later profile deliver numeric columns as numbers? | Maintainer, after the accuracy evaluation | Not in `codemode-v1`. Every value stays text or null |

### The worker: before 1.7.0-B2 and 1.7.0-B3

| # | What is unsettled | Who decides | Recommendation |
|---|---|---|---|
| D5 | The roadmap says the UX13 measurement sets the default limits. UX13 ships in the same release, so no deployment will have measured anything by then. The fuel amounts are not stated at all | Maintainer, on the trial's evidence | The worker trial (1.7.0-B2) sets the 1.7.0 limits and both fuel amounts. UX13 informs the large profile |
| D6 | The worker has "no credentials", but its connection is authenticated. The method is not stated | Maintainer, before 1.7.0-B3 | "No credentials" means none for the database, storage, Server's API or the caller. The worker holds only the identity for its own connection. Use mutual TLS, so that Server verifies the worker and the worker accepts only Server |
| D7 | What the `worker` digest covers. An image digest differs by architecture, and a process cannot easily read its own | Implementer of 1.7.0-B3 | SHA-256 of the worker executable, with the interpreter built into it. It changes with any code that can change a result |
| D8 | Which processor architectures are offered. The Server image is built for [AMD64 and ARM64](../../Dockerfile) | Maintainer, on the trial's evidence | Only those on which the trial and the containment review ran |

### Access and control: before 1.7.0-A5 and 1.7.0-A6

| # | What is unsettled | Who decides | Recommendation |
|---|---|---|---|
| D9 | The set claim and new scopes are [shared wire semantics](../../../docs/roadmap/core.md#enabling-a-set). They need a shared record and a contract export before any code that uses them. The Code Mode page does not say this for `evidence_code` | Maintainer | Add `evidence_code` to the shared record that 1.7.0-A2 already needs, so token issuance changes once |
| D10 | A tool has [one operation scope](../../src/munarium-server/src/mcp_tools.rs) in the compiled table. This one needs two | Implementer of 1.7.0-A2 | Let a tool name several scopes. Require all of them on the listing and on the call |
| D11 | How the installation's [revocation setting](../reference/settings.md), `MUNARIUM_TOKEN_REVOCATION_CHECK`, affects Code Mode. The setting now defaults to `true` | Maintainer | Code Mode has its own revocation lookup at the call and before release. Perform both lookups whatever the setting. |
| D12 | The roadmap rechecks the evidence's retention. Today a table past its `expires_at` [stays readable](../../src/munarium-server/src/evidence_api.rs) until it is purged | Maintainer | Apply the same rule as `get_evidence`, so one table never has two access rules. Changing that rule is a separate decision |
| D13 | "One run in progress per credential" until tenant quotas arrive. Today's MCP limit counts calls in one process, and no refusal is named | Maintainer | Count by token ID across all replicas, in PostgreSQL, with a lease that ends with the request limit. Refuse a second run with `rate-limited`. A renewed token counts separately |
| D14 | `MUNARIUM_MCP_EXECUTION=recovery-only` stops new keyed work. `compute_evidence` has no operation key, so it would keep running | Maintainer | Refuse `run` with `mcp-tool-unavailable`. `describe` still works |
| D15 | Whether a later upgrade turns the switch off again | Maintainer | No. An upgrade keeps the operator's choice |
| D16 | Where the switch is kept. MCP settings are [read once at startup](../../src/munarium-server/src/mcp.rs), but the switch must take effect at the next call. Tool sets may also be loaded from a file | Implementer of 1.7.0-A6 | With the tool sets: in PostgreSQL, or in the same file when one is used. Off when absent |
| D17 | An operator could add the tool to `research`, which every `mcp` token may enter. That removes the token's part of control 3 | Maintainer | Refuse to save `compute_evidence` in `research` |
| D18 | The native route allowlist holds [native routes only](../../src/munarium-server/src/mcp_tools.rs). Code Mode has no native route | Implementer of 1.7.0-A5 | Dispatch `compute_describe` and `compute_run` as dedicated operations. Check their separate allowlist in a test, so adding one still takes two deliberate edits |

### Results and records: before 1.7.0-A5

| # | What is unsettled | Who decides | Recommendation |
|---|---|---|---|
| D19 | The [manifest](../../src/munarium-core/src/evidence.rs) has `denied_columns`, a list, and `masked`, true or false. For table evidence, Matrix [writes `masked: false`](../../../matrix/src/munarium-matrix-workers/src/evidence.rs) and [states no count of excluded rows](../../../matrix/src/munarium-matrix-workers/src/query.rs) | Maintainer | Return `denied_columns` and `masked`. Use `null` for both if the redaction block is absent and for an absent `rows_excluded`. A null means unknown. Filling these fields is Matrix work, outside 1.7.0 |
| D20 | Which tables qualify. A manifest is a `table`, a `count` or a set of `observations`, all three can be CSV, and [manifest validation](../../src/munarium-core/src/evidence.rs) checks duplicate column IDs, not duplicate column names, so already-sealed tables can carry duplicate names | Maintainer | `table` only, with unique column names. Check both in `describe` and `run` and refuse with `evidence-not-computable`. A later record can widen the kind |
| D21 | The canonical form behind `result_sha256`. "Sorted keys and no whitespace" does not fix the key order or the form of numbers | Maintainer | [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785). The [existing Server code](../../src/munarium-datastore/src/canonical.rs) for it refuses floating-point numbers, so it needs an extension |
| D22 | Status codes and retry guidance for the new problems. The roadmap gives one status | Maintainer | The table [below](#proposed-problem-types) |
| D23 | `line` and `column` (and any `limit` or `reason` detail) as fields of the shared problem type. That changes the OpenAPI document and every client for a tool that only MCP offers | Maintainer | Add them to the MCP problem only, as `executed` is today |
| D24 | How a client tells a computed result from an ordinary one, and whether an output schema is published. No Server tool publishes one today | Maintainer | Add the value `derived` to `_meta["io.munarium/result"]` for `run`, and use `projection` for `describe`. Publish an output schema for this tool only, checked on both MCP revisions |
| D25 | The 32 KiB result limit against `MUNARIUM_MCP_RESULT_MAX_BYTES`, which counts the [whole reply](../../src/munarium-server/src/mcp_tools.rs) and can be set as low as 4 KiB. A reply carries the result twice | Maintainer | Apply 32 KiB to the canonical result. Refuse to start with a worker configured and a reply limit too small for the largest result |
| D26 | Whether the declarations carry a column's unit, scale and additivity. The manifest may state them, and the roadmap mentions only the type | Implementer of 1.7.0-A5 | Yes, as comments, escaped the way the roadmap requires for column names. They help an agent avoid adding up values that must not be added |
| D27 | Who can read a stored program, and how. The roadmap states an access rule but no route, tool or page | Maintainer | Add no way to read them in 1.7.0. Any later one applies the evidence's own access rule and is audited |
| D28 | Call deadline and timeout response. Today `MUNARIUM_MCP_CALL_DEADLINE_SECS` is one [300-second ceiling](../../src/munarium-server/src/mcp.rs) for every tool, and a timeout returns `storage-error` telling the caller to recover with an [operation key](../../src/munarium-server/src/mcp_tools.rs) | Implementer of 1.7.0-A5 | Enforce the shorter Code Mode request deadline (bounded by `MUNARIUM_MCP_CALL_DEADLINE_SECS`) and map its timeout to `compute-timeout`, never the keyed `storage-error` path |
| D29 | How Code Mode represents CSV nulls and checks headers while [UX11](../../../docs/roadmap/application-apis.md#u7-evidence-row-reads) settles null compatibility for existing paging callers | Maintainer | Share one strict `canon@1` CSV parser with UX11, verify the CSV header matches the manifest columns (refusing a mismatch as `evidence-incomplete`), and always pass unquoted empty cells as `null` and `""` as empty text to programs, independent of any paging opt-in |

### Proposed problem types

| Problem | HTTP | gRPC code for the registry | `retryable` and `retry_action` |
|---|---:|---|---|
| `program-invalid` | 400 | `INVALID_ARGUMENT` | Neither |
| `program-failed` | 422 | `FAILED_PRECONDITION` | Neither |
| `program-limit` | 422 | `RESOURCE_EXHAUSTED` | Neither |
| `evidence-not-computable`, `evidence-incomplete` | 422 | `FAILED_PRECONDITION` | Neither |
| `compute-timeout` | 504 | `DEADLINE_EXCEEDED` | `false`, `retry_later` |
| `compute-unavailable` | 503 | `UNAVAILABLE` | `false`, `retry_later` |

The Code Mode page says a timed-out run may be sent again unchanged. That is safe, because a program has no effects. But the [error registry](../api/errors.md) allows `retryable: true` only when nothing ran, so `retry_later` is the value that fits.

`evidence-hash-mismatch` gains two uses: the caller's `artifact_hash` differs from the manifest, and the stored bytes differ from the manifest. Server can refuse the first before it reads the table. The `detail` must say which one happened, because only the second is a fault for an operator.

### Before the tool may be switched on in a release

| # | What is unsettled | Who decides | Recommendation |
|---|---|---|---|
| D30 | Who counts as independent for the containment review | Maintainer, before 1.7.0-B4 starts | Someone who wrote none of the worker. The release plan does not wait for an outside party |
| D31 | What "more often" means when the evaluation compares wrong answers presented as right | Maintainer, before 1.7.0-B6 runs | Fix the questions, answer keys, clients, models and number of repeats first. Any higher total with Code Mode holds the tool back |
| D32 | The evaluation uses real clients and models, which can cost money. The release plan authorizes no paid run | Maintainer, before 1.7.0-B6 runs | Approve a budget, or use clients and models that cost nothing |
| D33 | How a release holds the tool back. A switch that is off can still be turned on | Maintainer | Leave the tool out of the compiled catalog until 1.7.0-B4 and 1.7.0-B6 pass |

## What would withdraw the exception

Before release, either finding [holds the tool back](../../../docs/roadmap/codemode.md#when-to-hold-the-tool-back) until it is fixed:

- the containment review finds a way out of the sandbox that cannot be closed; or
- agents present wrong results as right more often with Code Mode than when paging.

The [acceptance tests](../../../docs/roadmap/codemode.md#acceptance-tests) also block a release if a run returns data the caller cannot read, a program gets out of the sandbox, or there is an unrepeatable result, a missed revocation or a missing completion record.

The roadmap does not say what happens when one of these is found after release. This record proposes that the exception is then suspended: operators are told to turn the switch off, and the next release leaves the tool out until the finding is fixed. If it cannot be fixed, the exception ends and the tool is removed. Results are never sealed, so removing the tool leaves the ledger and the evidence unchanged.

The large profile has its own test. Reconsider it if the UX13 measurement shows that agents rarely read tables beyond the standard profile.
