<!-- SPDX-License-Identifier: Apache-2.0 -->
# MCP tool sets: the shared semantics

**Status: accepted by the maintainer, 27 December 2026, with the recommendation for each of the four [open choices](#open-choices).** This is the record that the [release plan](../../../docs/roadmap/PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets) requires for feature 1.7.0-A2 (roadmap unit [C1](../../../docs/roadmap/core.md#work-units)): the shared semantics of MCP tool sets, in exact values, before any code uses them.

It answers 16 points. Thirteen are settled in this proposal. Three (4, 8 and 12) are returned to the maintainer with a recommendation. The fourth open choice is the names of two settings. The maintainer accepted all four recommendations; the text below is kept as proposed.

Statements about the current code were checked by reading it at revision `68271eb`, and every line number refers to that revision. Nothing was built or run.

## The decision requested

Accept the values below, and decide the [open choices](#open-choices). Accepting this record also accepts the recommendation for each open choice, unless the maintainer changes it.

Today Server has one MCP route, `/mcp`, and one compiled catalog of six tools. A caller sees the tools its scopes allow. Release 1.7.0 divides the catalog into named sets of at most seven tools, each with its own URL, and adds a token claim that says which sets a token may enter. Token brokers, four client libraries, the console and [Code Mode](code-mode-decision.md) will all depend on those names and rules. The roadmap therefore wants them recorded and exported first ([`core.md:272-274`](../../../docs/roadmap/core.md)).

This record holds only while every change is additive: no existing token, `/mcp` client or client library receives anything different. That holds for tokens and `/mcp` clients. It does not fully hold for the Rust client library, which is why [point 12](#point-12-token-issue-audit-and-listing) is returned.

## The semantics

### Terms

- **Tool set** or **set**: a named list of one to seven tools from the compiled catalog.
- **Built-in set**: a set compiled into Server. **Operator set**: one an operator defines, in the console or in a file.
- **Claim**: the `mcp_sets` member of a capability token.
- **Entry**: the checks Server makes before it reads the body of an MCP request.

### Point 1: the claim

**Value.** The claim is `mcp_sets`, an optional JSON array of set names. It has at most 16 entries and no duplicates; token issue refuses more with `invalid-input`. An absent claim, `null` and an empty array all mean the same: `research` only. Server writes no claim when the request names no set. A claim with entries is the complete list, so a token for `["evidence"]` cannot enter `/mcp`. A claim of any other JSON type makes the token invalid (401). Verification does not repeat the checks on number, duplicates and form, so a later release can raise the limit without older replicas refusing its tokens. Naming sets without the `mcp` scope is allowed and grants nothing.

**Reason.** Typed gRPC cannot tell an absent list from an empty one, so the two must mean the same. A complete list lets a broker keep an agent out of `research`. Sixteen names of 32 characters add well under 1 KiB to a token.

**Code.** Changes the claim set and issue at [`munarium-access/src/lib.rs:97-117`](../../src/munarium-access/src/lib.rs) and [`munarium-access/src/lib.rs:230-276`](../../src/munarium-access/src/lib.rs). The gRPC limit is visible at [`admin.proto:50-51`](../../proto/mmp/v1/admin.proto).

**Check.** Unit tests in `munarium-access`: absent, `null` and empty give `research` only; 16 entries pass, 17 and a duplicate are refused at issue; a signed token with 17 entries still verifies; a string instead of an array is an invalid token; claims without sets serialize to the same bytes as before the change.

**Standing.** Settled.

### Point 2: set names

**Value.** A name matches `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` and has 1 to 32 characters. Comparison is exact, after the URL path is decoded, with no case folding. A path whose name breaks the rule is refused like any set the token does not list ([point 5](#point-5-refusals)). Operators cannot define a set named `research`, `memory`, `analyst`, `curation`, `audit`, `operator` or `evidence`, whether or not that set has shipped, nor any name that starts with `munarium-`. A built-in set added later, beyond those seven, takes a `munarium-` name.

**Reason.** One name serves as a URL path segment, a claim value and an audit value, so it needs no encoding in any of them. The `munarium-` prefix means a later release never takes a name an operator already uses. A length limit can be raised later but not lowered.

**Code.** New. The names come from [`core.md:187-199`](../../../docs/roadmap/core.md).

**Check.** One table of accepted and refused names, run against token issue, saving and the file. Token issue accepts the reserved names, because a token must be able to name a built-in set.

**Standing.** Settled.

### Point 3: routes

**Value.** `POST /mcp` serves `research`. `POST /mcp/{set}` serves any other enabled set. `/mcp/research` is not a second address for `research`: a token that may enter `research` gets `mcp-set-unavailable` there, and any other token gets `mcp-set-not-granted` ([point 5](#point-5-refusals)). `/mcp/{set}` exists only when `MUNARIUM_MCP` and a new tool-sets switch are both on. The switch is off by default, and with it off `/mcp/{set}` is an unknown path, as today. The claim is checked at `/mcp` whether the switch is on or off.

After an upgrade, a token without the claim gets the same listing at `/mcp` as before: the same tools, order, descriptions and schemas.

**Reason.** One address for each set keeps gateway rules and logs simple. The roadmap requires that no new route exists while the new setting is unset.

**Code.** Changes [`mcp.rs:332-347`](../../src/munarium-server/src/mcp.rs), mounted from [`rest.rs:1889-1894`](../../src/munarium-server/src/rest.rs). Rests on [`core.md:225-229`](../../../docs/roadmap/core.md) and [`core.md:467`](../../../docs/roadmap/core.md).

**Check.** Before the change, save the `/mcp` listings for tokens with `query`, `evidence_read` and both, on both protocol revisions. After it, compare them byte for byte. The existing test already fixes names and order ([`mcp_tests.rs:418-441`](../../src/munarium-server/src/mcp_tests.rs)). With the switch off, `/mcp/evidence` returns the same response as any unknown path.

**Standing.** Settled, except the switch's name ([open choice 4](#open-choices)).

### Point 4: `research`

**Value recommended.** `research` holds the six tools of Server 1.6. No operator can edit, redefine or retire it. To change it, copy it under a new name. It is on by default. While the tool-sets switch is on, an operator may disable it; `/mcp` then answers `mcp-set-unavailable` and the other sets keep working.

**Reason.** Every token without the claim may enter `research`, so editing it would change what tokens already issued can reach. Disabling it takes nothing by surprise: only an operator can do it, and an operator can already turn off all of MCP.

**Code.** The six tools are the catalog at [`mcp_tools.rs:113-174`](../../src/munarium-server/src/mcp_tools.rs). The roadmap calls built-in sets templates to use or copy ([`core.md:183-185`](../../../docs/roadmap/core.md)), but also says the console edits and retires sets ([`core.md:209`](../../../docs/roadmap/core.md)) and enables or disables each one ([`core.md:268`](../../../docs/roadmap/core.md)).

**Check.** Saving, redefining and retiring `research` are refused, from the console and from the file. A new install and an upgrade both have it on. When it is disabled, `/mcp` answers 404 `mcp-set-unavailable` and an operator set still lists its tools.

**Standing.** Returned to the maintainer. The roadmap can be read both ways, and the answer decides what existing `/mcp` clients may lose or gain. See [open choice 1](#open-choices).

### Point 5: refusals

**Value.**

| Situation | HTTP | Problem | gRPC code for the registry |
|---|---:|---|---|
| The claim does not list the set, whether or not the set exists | 403 | `mcp-set-not-granted` | `PERMISSION_DENIED` |
| The claim lists the set, but it is unknown, disabled, retired, empty or holds more than seven tools | 404 | `mcp-set-unavailable` | `NOT_FOUND` |

Both are HTTP problems, like `scope-missing` at entry. Neither carries retry guidance. The caller is not told which cause applies; the server log and a metric label say so.

**Reason.** A caller without the grant cannot find out which sets exist. A caller with the grant learns that the set is not being served, which is all it can act on.

**Code.** Adds two constructors beside [`error.rs:324-332`](../../src/munarium-server/src/error.rs) and two rows to [`errors.md:185-193`](../api/errors.md). The present entry refusal is at [`mcp.rs:501-505`](../../src/munarium-server/src/mcp.rs).

**Check.** One table test: for a token without the grant, an enabled, a disabled and an unknown set give identical responses. The same for a token with the grant over an unknown, a disabled and a retired set. The registry test in `docs_coverage` passes.

**Standing.** Settled.

### Point 6: the checks and their order

**Value.** The first check that fails gives the answer.

| Order | Check | Applies to | Refusal |
|---:|---|---|---|
| 1 | Method, load limits, `Origin` | Every request | As today |
| 2 | Token, uid, tenant, revocation, then the `mcp` scope | Every request | As today: 401 or 403 |
| 3 | The claim lists the set | Every request | 403 `mcp-set-not-granted` |
| 4 | The set is available | Every request | 404 `mcp-set-unavailable` |
| 5 | `Content-Type`, `Accept`, size, JSON and protocol | Every request | As today |
| 6 | The tool is in the set | `tools/call` | -32602 ([point 9](#point-9-a-tool-that-left-its-set)) |
| 7 | `arguments` is an object | `tools/call` | As today: tool error `invalid-input` |
| 8 | Every operation scope the tool names | `tools/call` | Tool error `scope-missing`, naming the first one missing in the tool's declared order |
| 9 | The arguments themselves, switches, admission and access to the data | `tools/call` | As today |

"Every request" includes discovery, `initialize`, `ping`, notifications and unknown methods. `tools/list` does not refuse for a missing operation scope; it leaves the tool out.

If Server cannot read whether a set is available, it answers `storage-error` (500, [`errors.md:135`](../api/errors.md)) and serves nothing. With the tool-sets switch off, `/mcp` needs no such read. The memory store holds no saved sets, so only built-in sets and a file work there for discovery and listing; tool calls still refuse with `mcp-audit-unavailable`, as today.

**Reason.** The three checks the roadmap names (scope, claim, operation scope) become steps 2, 3 and 8. Step 7 stays before step 8, as it is today, so that no existing client gets a different answer. Checking the claim before looking up the set is what hides from a caller without the grant whether a set exists. Both come before the body, where Server already checks authority.

**Code.** Extends the handler at [`mcp.rs:614-683`](../../src/munarium-server/src/mcp.rs) and its entry step at [`mcp.rs:461-510`](../../src/munarium-server/src/mcp.rs), the listing at [`mcp_tools.rs:363-384`](../../src/munarium-server/src/mcp_tools.rs) and the call at [`mcp_tools.rs:859-892`](../../src/munarium-server/src/mcp_tools.rs).

**Check.** A table test crosses the methods with a token that lacks the scope, the claim, the operation scope, and each pair of them, and expects the first refusal in the table.

**Standing.** Settled.

### Point 7: the limit of seven tools

**Value.** A set names 1 to 7 different catalog tools. Saving anything else is refused with `invalid-input`; a file that breaks the rule stops Server from starting. The database holds the same limit as a constraint. Server counts the saved list again each time it resolves a set, before it drops unknown tools or filters by scope. A set with zero or more than seven is unavailable as a whole (`mcp-set-unavailable`), for calls as well as listings. It is never cut short.

A listing uses catalog order, whatever order the set was saved in. A saved tool that the running version does not have is left out.

**Reason.** Cutting a list short would hide a fault and show different tools to different callers. Counting before the scope filter means every caller gets the same answer.

**Code.** The listing has no count today ([`mcp_tools.rs:363-384`](../../src/munarium-server/src/mcp_tools.rs)). The limit is maintainer decision 1 of 9 December 2026 ([`core.md:586-590`](../../../docs/roadmap/core.md)).

**Check.** Save 0, 1, 7 and 8 tools, a duplicate and an unknown name. Give the resolver an eight-tool set directly and expect the refusal for a token that could see only one of them. Insert eight tools in the database and expect the constraint to refuse.

**Standing.** Settled.

### Point 8: versions and the audit record

**Value recommended.** A set belongs to one tenant. Its version is a whole number that starts at 1 and rises by one with each saved change to its list of tools. Enabling, disabling and retiring do not change the version; each is its own audited console action. A saved version never changes and is kept. Retiring is final, and a retired name is not used again in that tenant. A built-in set has a version compiled into the release, starting at 1.

Every tool call Server 1.7.0 admits records `tool_set`, `tool_set_version` and `tool_set_source` (`builtin`, `console` or `file`) in its `mcp_invocations` row, in the transaction that admits the call. Built-in sets always record `builtin` and their compiled version, whether enabled by default, in the console or in a file; operator sets record `console` or `file`. Rows written earlier keep `NULL`. Server resolves the set once per request, so a change during a call does not affect that call.

**Reason.** The number identifies a list of tools, so an auditor can say what an agent was offered. The source is needed because a file and the console can both hold a "version 3". Reusing a retired name would give its new tools to tokens issued for the old set.

**Code.** Adds nullable columns to [`0070_mcp_endpoint.sql:31-47`](../../src/munarium-store-pg/migrations/0070_mcp_endpoint.sql) by a new migration, and members to [`mcp_store.rs:78-89`](../../src/munarium-server/src/mcp_store.rs) and [`mcp_store.rs:174-198`](../../src/munarium-server/src/mcp_store.rs). New columns and tables must also be declared in the retention inventory ([`inventory.json:3070`](../../retention/inventory.json)).

**Check.** Two saves give versions 1 and 2, and version 1 still reads back unchanged. A save while a call runs leaves the old version in that call's row. A save in one tenant does not change another tenant's listing. The migration leaves old rows readable with `NULL`.

**Standing.** Returned to the maintainer, for one part: per tenant or per deployment. The roadmap calls the console control a deployment control ([`core.md:268`](../../../docs/roadmap/core.md)), but the credential behind a console session is scoped to one tenant ([`console-sessions.md:118`](console-sessions.md)), and the MCP page uses that tenant ([`dashboard/mcp.rs:76`](../../src/munarium-server/src/dashboard/mcp.rs)). See [open choice 2](#open-choices). The rest of this point stands under either answer.

### Point 9: a tool that left its set

**Value.** JSON-RPC error -32602, `Unknown tool: <name>`, the answer an unknown name gets today. It writes no admission row. A tool that is in the set but switched off keeps `mcp-tool-unavailable`.

**Reason.** To a client, each set URL is a server with its own tools, and a tool that is not there is unknown. The same answer already covers retired tools, and clients already have to refresh their listing when they see it.

**Code.** [`mcp_tools.rs:859-867`](../../src/munarium-server/src/mcp_tools.rs), before admission at [`mcp_tools.rs:949-951`](../../src/munarium-server/src/mcp_tools.rs). The guidance for retired tools is at [`mcp.md:195-196`](../ops/mcp.md).

**Check.** List a set, remove a tool, call it: the response equals the one for an invented name, and no row is added.

**Standing.** Settled.

### Point 10: tool identity

**Value.** A tool's name, title, description, schemas, annotations and scopes come only from the compiled catalog and are the same in every set. A set selects tools; it changes nothing about them. A tool may be in several sets. `get_evidence` stays in `research` when the `evidence` set arrives.

**Reason.** Removing `get_evidence` from `research` would take a tool from existing clients. Fixed descriptions are an existing rule.

**Code.** [`mcp_tools.rs:94-107`](../../src/munarium-server/src/mcp_tools.rs) and [`mcp_tools.rs:363-384`](../../src/munarium-server/src/mcp_tools.rs); the rule is at [`core.md:247-250`](../../../docs/roadmap/core.md).

**Check.** The `get_evidence` entry is equal at `/mcp` and in a second set. The test that fixes the catalog at six tools ([`mcp_tests.rs:999-1002`](../../src/munarium-server/src/mcp_tests.rs)) is changed to fix the six tools of `research` by name.

**Standing.** Settled.

### Point 11: operation keys

**Value.** A key's identity stays tenant, uid, tool and key id. It does not include the set. A call made through one set can be recovered through any set that holds the same tool and that the token may enter. Sending the key again through another set never runs the work twice. The recovery's own row records the set it came through.

**Reason.** Adding the set would let one key run twice, and would strand receipts when a set is retired.

**Code.** No change to [`0070_mcp_endpoint.sql:75`](../../src/munarium-store-pg/migrations/0070_mcp_endpoint.sql), [`mcp_store.rs:223-235`](../../src/munarium-server/src/mcp_store.rs) or [`mcp_store.rs:302-309`](../../src/munarium-server/src/mcp_store.rs).

**Check.** Run a keyed `search` through an operator set, then recover it and repeat it through `/mcp`: one execution, one receipt, and two later rows linked to the first.

**Standing.** Settled.

### Point 12: token issue, audit and listing

**Value recommended.**

| Place | Member |
|---|---|
| REST issue request, `IssueTokenRequest` | `mcp_sets`, optional array |
| gRPC `IssueAccessTokenRequest` | `repeated string mcp_sets = 7` |
| REST token listing, `TokenInfoDto` | `mcp_sets`, left out when the token has no claim |
| gRPC `AccessTokenInfo` | `repeated string mcp_sets = 11` |
| Issuance audit, `access_tokens` | `mcp_sets TEXT[]`, `NULL` when the token has no claim |

Issue checks the form of the names and their number, and refuses a fault with `invalid-input`. It does not check that a set exists. The issue response does not change.

**Reason.** One name in every place. Not checking existence matches `runbook_refs`, lets a broker be configured before the sets are, and avoids a check whose answer can change a minute later. A wrong name is refused when it is used.

**Code.** [`munarium-api-types/src/lib.rs:2540-2558`](../../src/munarium-api-types/src/lib.rs), [`munarium-api-types/src/lib.rs:1734-1748`](../../src/munarium-api-types/src/lib.rs), [`admin.proto:45-53`](../../proto/mmp/v1/admin.proto), [`admin.proto:64-75`](../../proto/mmp/v1/admin.proto), [`tokens_api.rs:33-66`](../../src/munarium-server/src/tokens_api.rs), [`reports_api.rs:1231-1282`](../../src/munarium-server/src/reports_api.rs), [`grpc_platform.rs:415-422`](../../src/munarium-server/src/grpc_platform.rs), [`grpc_platform.rs:455-466`](../../src/munarium-server/src/grpc_platform.rs) and [`0010_identity_interactions.sql:7-20`](../../src/munarium-store-pg/migrations/0010_identity_interactions.sql).

**Check.** REST and gRPC issue the same claims for an omitted, an empty and a filled list. A request and a listing without sets have the same bytes as in 1.6. An unknown but well-formed name is accepted and recorded.

**Standing.** Returned to the maintainer. On the wire this is additive: a released client sends and receives exactly what it did. In Rust source it is not:

- The Rust client 1.6.0 accepts any later 1.x of the two wire crates ([`clients/rust/Cargo.toml:24-25`](../../../clients/rust/Cargo.toml)) and builds two of these messages by listing every field ([`grpc.rs:1916-1923`](../../../clients/rust/munarium-client/src/grpc.rs), [`grpc.rs:1957-1972`](../../../clients/rust/munarium-client/src/grpc.rs)). With wire crates 1.7.0 it would no longer compile. This can happen when an application pins the client at 1.6.0 and updates its other dependencies, or in the time between publishing the crates and publishing the client.
- An application calls `mint` with an `IssueTokenRequest` it builds itself ([`planes.rs:657`](../../../clients/rust/munarium-client/src/planes.rs)). Without a new field in that code, it stops compiling when it moves to 1.7.0.

Server 1.5 made the same kind of change and documented it ([`wire-compatibility.md:230-238`](../reference/wire-compatibility.md)). See [open choice 3](#open-choices).

The other libraries can avoid this when their new versions are written: Java keeps the present record constructors ([`Tokens.java:11-42`](../../../clients/java/src/main/java/io/ioka/munarium/client/model/Tokens.java)), .NET adds an overload beside `MintAsync` ([`Planes.cs:365-369`](../../../clients/dotnet/src/Ioka.Munarium.Client/Planes.cs)), and Python adds an optional keyword. `mmctl token issue --request` already sends the file as written ([`main.rs:431-434`](../../src/munarium-cli/src/main.rs)).

### Point 13: mixed versions

**Value.** An operator turns on the switch, and a broker issues claims or new scopes, only after every replica that receives MCP traffic runs 1.7.0 or later. Before going back to an older version, stop issuing such tokens, then either wait 24 hours and 30 seconds or revoke them with revocation checks on.

**Reason.** An older replica ignores the claim. It would let a token meant only for `evidence` into `/mcp`, limited by its scopes but not by its sets. The wait is the longest token lifetime plus the clock allowance.

**Code.** The claim type does not refuse unknown members ([`munarium-access/src/lib.rs:97-98`](../../src/munarium-access/src/lib.rs)); lifetime and allowance are at [`munarium-access/src/lib.rs:81-85`](../../src/munarium-access/src/lib.rs). The same rule already governs `mcp` ([`mcp.md:66-72`](../ops/mcp.md)).

**Check.** Decode a token with the claim using a copy of the 1.6 claim type: it succeeds and the claim is gone. This test documents the reason for the rule.

**Standing.** Settled.

### Point 14: sets from a file

**Value.** The file is JSON with `"version": 1`, the format version. Unknown members are refused. Each entry names its tenant.

```json
{
  "version": 1,
  "sets": [
    {"tenant": "acme", "name": "evidence", "enabled": true},
    {"tenant": "acme", "name": "support-desk", "version": 3, "enabled": true,
     "tools": ["search", "ask", "get_evidence"]}
  ]
}
```

- An entry for a built-in set has only `tenant`, `name` and `enabled`, and the set must exist in the running version. If [open choice 1](#open-choices) forbids disabling `research`, `"enabled": false` on `research` is refused too.
- An entry for an operator set has all five members. `version` is a whole number from 1.
- A tenant may list a name once. Two tenants may use the same name.
- A built-in set with no entry keeps its default: `research` on, the others off. An empty or absent `sets` therefore keeps every default.

When a file is configured it is the only source: Server ignores sets saved in the console, and the Tool sets page becomes read-only. Server reads and checks the file at startup, even when `MUNARIUM_MCP` or the tool-sets switch is off, and does not start if the file is invalid; the file takes effect only when both switches are on. Each replica reports the file's SHA-256 with its heartbeat, and the scale report says when replicas differ.

In this mode the operator must raise `version` when the tools change. Server cannot detect that they did not, so the audit row is then only as good as the file.

**Reason.** This is how the generation policy file already works. Merging two sources would make it unclear which one a reviewer approved.

**Code.** Follows [`mcp.rs:135-138`](../../src/munarium-server/src/mcp.rs), [`mcp.rs:191-200`](../../src/munarium-server/src/mcp.rs), [`mcp_generation.rs:66-74`](../../src/munarium-server/src/mcp_generation.rs), [`replica_fleet.rs:112-113`](../../src/munarium-server/src/replica_fleet.rs) and [`scale_diagnostics.rs:188-192`](../../src/munarium-server/src/scale_diagnostics.rs).

**Check.** Startup is refused for another format version, an unknown member, eight tools, an unknown tool, a bad name, version 0, a repeated tenant and name, a built-in set this version lacks, and `tools` or `version` on a built-in set. With both a file and saved sets, only the file's sets are served and a console save is refused.

**Standing.** Settled, except the setting's name ([open choice 4](#open-choices)). If [open choice 2](#open-choices) goes the other way, `tenant` leaves the format.

### Point 15: new scopes

**Value.** `memory_read`, `memory_write`, `audit_read` and `ops_read` are not added now. Token issue keeps refusing them, and each is recorded with the unit that uses it (C3, C8, C9).

`evidence_code` is recorded here if the maintainer accepts that proposal in the [Code Mode record](code-mode-decision.md) (its item D9). It is then accepted at token issue from the same revision as the claim. By itself it grants nothing, on MCP or on a native route. No static credential and no other scope implies it, and an upgrade adds it to no token. If D9 or Code Mode is declined, this one paragraph is dropped and nothing else changes.

**Reason.** A scope that can be issued before anything checks it is a grant nobody has reviewed. `evidence_code` differs only because its unit ships in the same release, so token issue changes once.

**Code.** [`munarium-access/src/lib.rs:71-79`](../../src/munarium-access/src/lib.rs) and [`munarium-access/src/lib.rs:250-257`](../../src/munarium-access/src/lib.rs). The four names are at [`core.md:296-300`](../../../docs/roadmap/core.md) and [`core.md:569-570`](../../../docs/roadmap/core.md).

**Check.** Issue refuses each of the four. A token with `mcp` and `evidence_code` lists no tool at any set and is refused on the native evidence routes.

**Standing.** Settled, with the stated dependency on D9.

### Point 16: the export

**Value.** The export is the existing public MMP contract bundle. It is cut at the merged Server revision that contains the wire members of points 1, 5, 12 and, if accepted, 15. It counts as done when these commands, run from `server/` at that revision, all exit 0:

```console
python contract/mmp/publish.py --self-test
python contract/mmp/publish.py --out <new directory outside the repository>
python contract/mmp/publish.py --verify <that directory>
python contract/mmp/publish.py --check <that directory>
```

and the bundle contains `mcp_sets` in `admin.proto`, `openapi.json` and `munarium-api-types`, and both problems in `errors.md`.

The bundle has no place for the rules of a claim. The comments on the new members must therefore state the name rule, the limit of 16, and that absent and empty mean `research`.

These wait for the export: the console Tool sets page and the token form, new models and generated code in the four client libraries, `mmctl` options, the `evidence` set and the rest of Code Mode, and any broker or example that requests sets. Server's own claim handling, routes, storage and tests do not wait; they are what is being exported.

One small edit cannot wait. The Rust client, its conformance suite and two demo applications build these messages field by field from the crates in this repository ([`grpc.rs:1916-1923`](../../../clients/rust/munarium-client/src/grpc.rs), [`bootstrap.rs:66`](../../../demo/src/maintenance-terminal/src/bootstrap.rs)), so they must set the new member to "none" in the same change or they stop compiling. That keeps them building; it does not offer sets to anyone.

Cutting the bundle, and any edit of a contract directory, is the maintainer's step.

**Reason.** The bundle exists, is reproducible and already has a check. A named revision makes "exported" something a reviewer can confirm.

**Code.** [`publish.py:5-8`](../../contract/mmp/publish.py) and [`server/contract/README.md:31-43`](../../contract/README.md). Contract directories are protected by [`CONTRIBUTING.md:87-91`](../../../CONTRIBUTING.md).

**Check.** The four commands above, plus a search of the bundle for the new names.

**Standing.** Settled. Performing it is not part of this record.

## Open choices

Decided on 27 December 2026: the maintainer accepted the recommendation in each row.

| # | Choice | Recommendation | Other option, and what it changes |
|---:|---|---|---|
| 1 | May an operator edit, retire or disable `research`? (point 4) | Disable only | **Allow edits:** a change would reach every token without the claim, and Server must refuse to save `compute_evidence` there. **Allow nothing:** simpler, but an operator who wants only other sets cannot close `/mcp`. Disabling can be added later without affecting anyone |
| 2 | Do sets belong to a tenant or to the deployment? (point 8) | To a tenant. An operator of one tenant then cannot change what another tenant's agents may use. Use the file to give several tenants the same set | **Deployment:** needs a console role above tenants, which does not exist today. The tenant leaves the key and the file format |
| 3 | How is the Rust source change handled? (point 12) | Accept it, as in 1.5, with three measures: a "Rust source break" entry and a migration note; client 1.7.0 published straight after the crates; and, from 1.7.0, a client that accepts only its own minor version of the wire crates, so that the first case cannot happen again | **Put the new members in a new message and route:** no source changes, but brokers get a second way to issue tokens and the roadmap's `POST /v1/access-tokens` no longer covers sets. **Wait for a 2.0 of the crates:** delays the claim |
| 4 | Names of the two settings | `MUNARIUM_MCP_TOOL_SETS` (`disabled` by default, or `enabled`) and `MUNARIUM_MCP_TOOL_SETS_FILE` (a path, unset by default) | Any other names. The roadmap asks for both settings but names neither |

## How this fits the proposed Code Mode record

The [Code Mode record](code-mode-decision.md) is also awaiting a decision. This record holds either way:

| Item there | If accepted | If declined |
|---|---|---|
| D9: record `evidence_code` here | Point 15 as written | Drop that paragraph |
| D10: a tool may name several scopes | Point 6 requires all of them | Point 6 still holds; each tool names one |
| D16: keep the `compute_evidence` switch with the tool sets | The file format gains one optional member before its first release | No change |
| D17: never save `compute_evidence` in `research` | Already true, because `research` cannot be edited. If open choice 1 allows edits, saving must refuse this tool there | Conflicts with the recommendation in open choice 1. The maintainer would have to allow edits of `research` |
| D18: a tool may run without a native route | No change. A set names tools, not routes | No change |
| The seventh set, `evidence` | Served at `/mcp/evidence`, off until enabled | The set does not ship. Its name stays reserved |

## Alternatives

- **Record only, export later.** Rejected: consumers would again be written against prose, as they were for `mcp` and `evidence_read`, whose export is still pending.
- **Add a machine-readable tool-set document to the bundle.** Not adopted: nothing outside Server has to check the claim. Matrix does not read Server tokens today ([`state.rs:273-297`](../../../matrix/src/munarium-matrix-server/src/state.rs)). If that changes, this is the option to reopen.
- **No claim; bind sets to credentials in Server's store.** Rejected: it reopens maintainer decision 2 of 9 December 2026 ([`core.md:591`](../../../docs/roadmap/core.md)), and the grant would no longer travel with the token.
- **Let empty mean "no set".** Rejected: gRPC cannot express it. A token without the `mcp` scope already enters nothing.
- **Tell the caller why a set is unavailable.** Rejected: the causes are for the operator.

## Where the roadmap and the code differ

The code is right in each case.

- The roadmap says `mcp` and `evidence_read` had a record and an export before implementation ([`core.md:272-274`](../../../docs/roadmap/core.md)). The export is still pending ([`design/README.md:172`](README.md)).
- It says the 1.5 rules apply unchanged and lists three checks ([`core.md:237-246`](../../../docs/roadmap/core.md)). The code has two; the claim is new.
- It says `/mcp` serves `research` as today ([`core.md:226`](../../../docs/roadmap/core.md)). Today `/mcp` serves the whole catalog. The two are equal only while the catalog has six tools.
- It says a saved set needs no restart ([`core.md:215-216`](../../../docs/roadmap/core.md)). MCP settings are read once, at startup ([`mcp.rs:71`](../../src/munarium-server/src/mcp.rs)). Saved sets must be read from the database instead.
- It lists six built-in sets ([`core.md:183-194`](../../../docs/roadmap/core.md)). The tools of only one exist, so 1.7.0 can offer `research` and, with Code Mode, `evidence`.
- It says a disabled set has no route ([`core.md:268`](../../../docs/roadmap/core.md)). Routes are fixed at startup, so a disabled set answers 404 from the shared `/mcp/{set}` route.

## Compatibility

Everything is optional and added within MMP v1: one claim, one request member and one listing member on each transport, and two problem types. No existing scope, claim, default, problem type or field changes meaning. After release, names and tags are not reused. A later version may raise the limits of 16 entries and 32 characters, but not lower them. The file format has its own version number.

Affected: token brokers, the four Server client libraries and `mmctl`, the console, Code Mode, and MCP clients that will connect to a second set. Matrix and Lens are not affected.

## Consequences

- An agent's authority over MCP is the intersection of the `mcp` scope, the claim, the set, its tools' scopes and its access to the data. A set can only narrow it.
- An operator who adds a tool to a set widens what tokens already issued for that set can call, within the scopes they hold. Review a set change as a change of authority.
- Client libraries, the console page and Code Mode start later, after the export.
- With both settings unset, a deployment that upgrades sees two differences: new empty columns in the database, and `research` named in new MCP audit rows.
