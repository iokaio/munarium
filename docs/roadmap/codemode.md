<!-- SPDX-License-Identifier: Apache-2.0 -->
# Code Mode for read-only evidence

**Implement both options and enable both by default.** An administrator can turn either one off independently in the [Server admin console](#server-policy-in-the-admin-console). Both answer the same question about sealed evidence. The difference is where the rows travel.

- **[A · Client](#option-a--a-helper-in-the-client)** ships a checked reader, a reviewed count helper and fixtures in the [Python client](../../clients/python/README.md). A trusted application reads pages over REST or MCP and counts locally. Only the checked summary goes to the model.
- **[B · Server](#option-b--a-read-only-server-tool)** ships a read-only MCP tool, `compute_evidence`. Server applies a typed rule and returns a count with provenance. This works for hosts that cannot install a helper and avoids sending the rows across the network.

Both counts work without generated code. Running an agent's JavaScript is a separate, optional extension that stays off by default in both places.

This roadmap proposal sits outside the current 1.7 build sequence. The existing interfaces were checked against Munarium `476786b` on 27 December 2026. The controls and both implementations are planned. Neither path has been benchmarked here.

[Cloudflare Code Mode](https://developers.cloudflare.com/agents/tools/codemode/) lets a model write a function against typed tools. Its [hosted executor](https://developers.cloudflare.com/agents/tools/codemode/how-it-works/) isolates the code and mediates tool calls. Borrow the idea of computing near the data and returning only the result. With six Server tools, shrinking the catalog is a weak reason to introduce a runtime. This design gives a program one table and **no tools**.

## One question, two places to count

An observatory asks, “How many rows for the west dome are queued or ready?” Its approved export is a sealed table. These are the complete fictional CSV bytes in UTF-8 with LF after every line, including the last.

```csv
"dome","state"
"west","queued"
"east","queued"
"west","ready"
"west","done"
```

**Answer — 2 of 4 rows.** Data offsets 0 and 2 match. For the follow-up “Break down all queued or ready rows by dome”, the answer is west 2, east 1. The counts describe this artifact only. Repeated rows count separately. Neither answer is a new seal or a claim about the live queue.

```mermaid
flowchart TB
    M["Model<br/>Question and approved fields"]
    subgraph Client["Client trust boundary"]
        H["Trusted host<br/>Consent, binding and release"]
        A["A · Local count<br/>Fixed or typed count, optional worker"]
    end
    subgraph Server["Server trust boundary"]
        R["Current evidence reads<br/>REST or MCP"]
        B["B · Proposed MCP computation<br/>Admission and result checks"]
        W["Optional program worker<br/>No network or credentials"]
        E["Authorized sealed CSV<br/>Access log"]
    end
    M -->|Arguments or program| H
    H -->|Checked summary only| M
    H -->|Option A| A
    A -->|Manifest and page requests| R
    R -->|Rows across network| A
    A -->|Count and proof| H
    R --> E
    H -->|Option B · One bound request| B
    B --> E
    B -->|Rows and program| W
    W -->|Row labels| B
    B -->|Count and proof across network| H
    accTitle: Two places to count the same rows
    accDescr: In A the client receives pages and counts locally. In B the Server receives a rule and optional program and sends back a checked count. Only the client decides what the model sees.
```

Both paths start with a trusted client. Obtain the user's consent for the source, rule and destination. Bind one known evidence ID and expected artifact hash outside the model. Send the model only approved field descriptions and values. Keep the bearer, source mapping and protected evidence references in the host. Model output is a suggestion. Check it against the approved request before using it.

| Boundary | A · Caller computes | B · Server computes |
|---|---|---|
| Across the service connection | Manifest and all pages to the application | Bound reference and rule, optionally source code, to Server. Only a derived result with provenance comes back. |
| Across the model boundary | Approved summary or safe status | Same. Returning the whole protocol envelope to the model would defeat the policy. |
| Authority | Server checks every read. The application controls its budget, any worker and display. | Server also controls computation, cleanup and release to the caller. The client still checks the recipient before display. |

## Server policy in the admin console

Add a **Code Mode** section to Server configuration with two independent switches, **Client computation (A)** and **Server computation (B)**. Apply these settings across the deployment. Show which paths a selected caller can actually use alongside the saved settings. For example, B can be on while MCP is disabled. Show that prerequisite in the console and leave MCP disabled.

| Client (A) | Server (B) | What an authorized caller can do |
|---|---|---|
| On | On | **Default.** Choose the local helper or the Server tool before starting a count. |
| On | Off | Count locally. Omit `compute_evidence` from every listing and refuse direct calls. |
| Off | On | Request a Server count. Hide the managed helper and refuse its reads. |
| Off | Off | Run neither Code Mode path. Ordinary authorized evidence reads remain available. |

Initialize both switches to on at installation or the first upgrade that introduces them. Preserve saved choices across restarts and upgrades. Only an authorized administrator can save a change. Follow the [reviewed console write](core.md#mcp-tool-sets) process. Check the expected version to prevent lost updates, record the decision ID, administrator, time and old and new values, then apply the change without a restart.

### Enforcing the switches

1. **Select a path.** The trusted host asks the deployment broker which paths are eligible for this user and source. Intersect Server policy with the client's capabilities, the user's grants and the available transports. Choose [where to count](#choosing-where-to-count) before requesting access. If the requested path is unavailable, explain why to the authorized caller. Never silently move the rows or retry on the other path.
2. **Bind the request.** Extend short-lived capabilities with a Code Mode purpose, the selected path, the evidence ID and that path's policy revision. The broker checks current Server policy before issuance. Require these claims for managed calls. They can only narrow the caller's existing authority. The helper must never substitute an ordinary read credential. Keep these claims out of model-supplied arguments.
3. **Enforce on Server.** For A, check the grant and current A revision on both REST and MCP reads, including every page and the final manifest check. For B, filter discovery and check B again at dispatch and release, even for a cached tool name. Reject a grant for the wrong path or source. Require the trusted host to confirm current permission before displaying the result.
4. **Handle changes during a run.** A save advances the revision of each changed path. Stop admitting work under its old revision and cancel affected work where possible. Withhold pending results and discard buffered rows on a failed check. A replica that cannot verify current policy must refuse managed work. Never treat missing policy as a new installation. Re-enabling a path requires a fresh grant. A change to A alone leaves active B grants intact, and vice versa.

**What turning off A means.** Server can stop issuing and honoring grants for the managed helper. It cannot stop someone who has ordinary row access from counting those rows independently or recall data already delivered. To keep rows off a device, restrict raw access separately as described under [tool placement](#tool-placement). An older Server without verifiable policy supports ordinary reads only for the new client.

## What an MCP client can call

The [operator guide](../../server/docs/ops/mcp.md) and [handler](../../server/src/munarium-server/src/mcp.rs) describe the current Server. The HTTP path selects a service, the JSON-RPC method selects a protocol operation and `params.name` selects a tool.

| Layer | Existing calls used by A | Proposed additions for B |
|---|---|---|
| HTTP | Enable `MUNARIUM_MCP=enabled` for `POST /mcp` on the REST listener. Otherwise the route is absent. One JSON-RPC 2.0 message per POST, unary JSON replies. GET and DELETE return 405. | Use `POST /mcp/evidence` under the planned tool-set routing. No dedicated execution URL, port, REST operation or gRPC method. See [tool placement](#tool-placement). |
| Protocol | `server/discover` on the modern revision or `initialize` on the legacy revision. Both support `ping`, `tools/list` and `tools/call`. Only the tools capability is advertised. | No extra method, session, streaming, resource, task or prompt capability. |
| Catalog | With `mcp` and `query`, `list` enumerates collections or runbooks, `search` retrieves, `ask` can generate, `get_session` reads and `close_session` closes. With `mcp` and `evidence_read`, `get_evidence` reads a sealed manifest or row page. | Add only `compute_evidence`, gated separately. Keep all six existing schemas and behaviors. |

`tools/list` discovers tools. The tool named `list` does something else. Neither lists evidence IDs. `mcp` alone permits discovery with an empty tool list. An authorized deployment broker issues short-lived tenant-bound capabilities. Static role credentials cannot enter MCP. Keep the existing checks on origin, subject, clearance, compartments, retention and scope. Enable `MUNARIUM_TOKEN_REVOCATION_CHECK=true` on **every** serving replica and prove it works. Otherwise revocation can wait until expiry.

### Connect and discover

Use TLS and the approved URL. Send `Authorization: Bearer <capability>`, `Content-Type: application/json` and `Accept: application/json, text/event-stream`. The following bodies are separate requests.

**[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)** is stateless. Set `MCP-Protocol-Version: 2026-07-28` and `Mcp-Method` equal to the body method on every request. For `tools/call` also set `Mcp-Name` to the tool name. Include version and client capabilities in every request. [Discovery](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) is optional. Use it to check supported versions and capabilities, then inspect the actual tools.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "server/discover",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}
```

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tools/list",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}
```

**[2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)** starts with `initialize` carrying `protocolVersion`, `capabilities` and `clientInfo`. Verify the selected version, then send `notifications/initialized`. Use [the negotiated version header](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) on subsequent POSTs including the notification. No MCP session ID is issued. Send `tools/list` with empty params. Legacy calls below omit the modern headers and metadata except for `MCP-Protocol-Version: 2025-11-25`.

Inspect the listing under the actual bearer and URL. Check the advertised forms and pinned schemas. Never infer availability from version alone. The [compiled catalog](../../server/src/munarium-server/src/mcp_tools.rs) publishes input schemas today. Responses are private and uncached. Direct calls must pass the same gates even when the client skips discovery.

## Option A · A helper in the client

When A is available, the host registers one local function, for example `countWaiting(dome)`. The trusted implementation binds the reference and the fixed statuses. It can compute the answer without asking the model to choose pages or evaluate rows.

1. Read `GET /v1/evidence/{id}` with `evidence_read` or call `get_evidence` with only `evidence_id` in its arguments. Require an authorized, committed manifest matching the binding and the [coverage checks](#evidence-and-release). Stop if the caller lacks permission to read the whole artifact.
2. Request `GET /v1/evidence/{id}/rows?from=0&limit=1000`, or use the following legacy MCP call. REST clamps the limit to 1,000. MCP rejects limits above 200.

```json
{
  "jsonrpc": "2.0",
  "id": 3,
  "method": "tools/call",
  "params": {
    "name": "get_evidence",
    "arguments": {
      "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
      "rows": {
        "cursor": 0,
        "limit": 200
      }
    }
  }
}
```

3. Require explicit `evidence_id`, `from`, `rows`, `has_more` and a stable numeric `total` before client defaults. Start at zero. Require progress and each next offset to equal `from + len(rows)`. MCP also requires that value in `next_cursor` while more rows remain. Pass it as `rows.cursor`. At the end require `has_more=false`, a null MCP cursor and the exact total. A complete empty table yields zero. A gap, missing total or oversize error yields no count.
4. Compare the two fields as exact strings and count locally. Recheck the manifest under current authority. Release the count, coverage and permitted citation only after the host has checked the destination and logged the decision. Close reads and discard buffers on every exit. A failed page invalidates the entire result.

### Where to start in Python

Follow the request shapes of [`ServerApiClient.get_manifest` and `get_rows`](../../clients/python/src/munarium_client/server_api.py). Keep the example outside the generated file. The [evidence package reader](../../clients/python/src/munarium_client/evidence_package/_reads.py) already checks a single window and tries to reconstruct the CSV. The count helper needs to follow every page and withhold the count if verification fails.

Check the raw response before constructing the [Python response model](../../clients/python/src/munarium_client/models.py). It defaults missing `from`, `rows` and `has_more` to zero, an empty list and false. The [HTTP reader](../../clients/python/src/munarium_client/_server_api.py) also permits up to 256 MiB per response. Add an opt-in check in the read loop that charges each chunk against the remaining [whole-request budget](#initial-limits-to-test) before buffering it. Checking the size after `get_rows` returns is too late. Disable transparent retries on transports that use [`read_retries`](../../clients/python/src/munarium_client/_options.py). Keep existing defaults for other callers.

Use the four-row example with a page limit of two as the first test. Both pages start at data offsets, excluding the header.

| What the helper receives | Running matches | What it may release |
|---|---:|---|
| Rows 0 and 1, more rows available | 1 | Nothing yet |
| Rows 2 and 3, total 4, no more rows | 2 | Nothing until it verifies the artifact and rechecks access |
| Same authorized manifest, destination permitted and decision logged | 2 | 2 of 4 with a reference to the verified source |

Repeat with a second page starting at 3, a missing `has_more` and a refusal on the final manifest read, one fault at a time. Each must suppress the entire count. A verified table containing only east-dome rows is the control for a genuine zero.

If users repeatedly vary conditions, first let the helper accept the [typed rule](#typed-count) below. Evaluate it directly in the client. If a program later qualifies, the client starts the [isolated worker](#the-optional-program-worker) locally, supplies checked fields and verifies its output before the final manifest check. All three use the same evidence operations with the A grant. No new MCP tool is needed for A. An MCP-only client that can install this helper can still use A.

## Option B · A read-only Server tool

### Tool placement

Propose `compute_evidence` with one dedicated handler for one sealed table. Require `mcp`, `evidence_read` and a new `evidence_compute` scope. An upgrade cannot silently grant compute to existing readers. Computing returns less data, but `evidence_read` still permits native reads. **This is not a counts-only permission.** Where clients must never receive rows, keep the bearer behind a trusted gateway that enforces that restriction independently or decline the workload.

Use the following placement and record the shared contract decisions before implementation.

- Use the [planned tool sets](core.md#mcp-tool-sets) as a prerequisite for B. Include a default `evidence` set with `get_evidence` and `compute_evidence` on `POST /mcp/evidence`. Leave the six tools and spare slot in `research` on `POST /mcp` unchanged. Check the set claim, operation scopes and source policy at listing and dispatch. Existing credentials without a set claim still reach only `research`. Turning B off removes only `compute_evidence` from the caller's view. Never merge listings.
- Record the scope and wire semantics through the shared decision and contract process. Document the intentional MCP-only interface. The [closed mapping rule](../../server/docs/design/mcp-analysis.md#3-design-rules) still applies. The tool cannot select an HTTP route, RPC method, SQL query, connector or another tool. The typed rule below is a closed object with fixed operators. Ask maintainers to confirm that it meets the roadmap restriction on free-form query languages. Accepting a JavaScript program requires an explicit exception.
- Keep `search`, `ask`, sessions, discovery, live queries, ledger access, ingestion, sealing, publication, index changes, provider calls and administration outside the computation. No paid generation or effects. Read-only still incurs durable admission, access logs, accounting and CPU time.

### Typed count

Use the [Server computation switch](#server-policy-in-the-admin-console) as the single B setting. When B is available, advertise only the `count` form by default. The proposed `tools/list` entry names `compute_evidence` and carries `readOnlyHint: true`, `destructiveHint: false`, `idempotentHint: true` and `openWorldHint: false`. Treat annotations as hints, never as authorization. Use a closed input object with all fields shown below required. This legacy example needs no worker.

```json
{
  "jsonrpc": "2.0",
  "id": 4,
  "method": "tools/call",
  "params": {
    "name": "compute_evidence",
    "arguments": {
      "mode": "count",
      "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
      "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
      "rule": {
        "dome": ["west"],
        "state": ["queued", "ready"]
      },
      "output": "count"
    }
  }
}
```

For a small first profile, accept one `evidence_id` of 1–256 UTF-8 bytes, the expected `sha256:` digest with 64 lower-case hex digits, and a `rule` mapping one to eight approved field names to lists of one to eight distinct allowed strings. Bound names and values to 64 ASCII bytes each. Require exact membership within each list and conjunction across fields. Map names to approved stable column IDs under a versioned binding. Allow only `output: "count"` for this form. Reject duplicate keys, unknown fields, unsupported types and any source text in count mode. Keep schemas static and tenant data out of descriptions.

The trusted handler applies the rule once as it scans the table. It would return `matched: 2` and `rows: 4` in the projection below with `mode: "count"` and no program digest. This is the simplest Server implementation to test. It removes row transfers without executing model-authored code.

### Optional program

For B, require the Server computation switch **and** a separately approved opt-in, proposed as `MUNARIUM_MCP_COMPUTE_PROGRAMS=enabled`. Add a second closed form to the same tool's `inputSchema`. Require `mode: "program"`, the same binding and typed rule, a `program` string and `output` equal to `count` or `by_dome` for this profile. Require an explicit program grant in deployment policy. Check it again on direct calls. A local worker likewise needs A and a separate client program opt-in.

The client supplies TypeScript declarations as guidance. Field names and permitted values come from the approved binding. This example uses two non-null string columns.

```ts
type Dome = "east" | "west"
type State = "queued" | "ready" | "done"
type Row = { dome: Dome, state: State }
type Rule = { dome: Dome[], state: State[] }
type Program = (rows: Row[], rule: Rule) => (Dome | null)[]
```

The agent writes one plain JavaScript function. Each result position names the matching dome or marks a nonmatch. The agent cannot choose a second source.

```js
(rows, rule) => rows.map(r =>
  rule.dome.includes(r.dome) && rule.state.includes(r.state)
    ? r.dome : null
)
```

For the modern request use `Mcp-Method: tools/call` and `Mcp-Name: compute_evidence`. The host supplies the binding and confirms the rule independently of the program.

```json
{
  "jsonrpc": "2.0",
  "id": 5,
  "method": "tools/call",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    },
    "name": "compute_evidence",
    "arguments": {
      "mode": "program",
      "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
      "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
      "rule": {
        "dome": ["west"],
        "state": ["queued", "ready"]
      },
      "output": "count",
      "program": "(rows, rule) => rows.map(r =>\n  rule.dome.includes(r.dome) && rule.state.includes(r.state)\n    ? r.dome : null\n)"
    }
  }
}
```

The worker should return `["west",null,"west",null]`. For the follow-up include both domes in the rule and request `by_dome`. The expected vector becomes `["west","east","west",null]`. The owner checks length, order and every label against the typed rule and original rows, then computes `groups: {"east":1,"west":2}` and `matched: 3` itself. Only approved group names are allowed.

**The owner can already compute both answers.** This program adds a possible authoring convenience and no new verified fact. Extending the typed count with grouping would likely be cheaper. Do that if it meets demand. Arbitrary guest output cannot be verified this way and is out of scope.

### Success and refusal on the wire

Use the existing projection and problem envelopes. Returning `invocation_id` in the success projection is new. Existing evidence reads do not return that audit link. Publish a [tool output schema](https://modelcontextprotocol.io/specification/2026-07-28/server/tools) for the new tool covering both structured variants, including valid native problems. Keep JSON text and `structuredContent` equivalent for [legacy clients](https://modelcontextprotocol.io/specification/2025-11-25/server/tools). The example ID, logical hash, invocation and build version are illustrative. The artifact and program digests use the bytes above, with LF between program lines and no trailing program newline.

A complete modern reply to request 5 could look like this.

```json
{
  "jsonrpc": "2.0",
  "id": 5,
  "result": {
    "resultType": "complete",
    "_meta": {
      "io.modelcontextprotocol/serverInfo": {
        "name": "munarium-server",
        "version": "0.0.0-example"
      },
      "io.munarium/result": "projection"
    },
    "isError": false,
    "structuredContent": {
      "profile": "count-v1",
      "invocation_id": "mci-123456780abc71238abc123456789abc",
      "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
      "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
      "logical_result_hash": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
      "program_sha256": "sha256:372be9d757c83797defe319618fb9227d82e4e5ba98203ab082cba1b394afee3",
      "rows": 4,
      "matched": 2,
      "complete": true,
      "mode": "program",
      "rule": {
        "dome": ["west"],
        "state": ["queued", "ready"]
      },
      "output": "count"
    },
    "content": [
      {
        "type": "text",
        "text": "{\"profile\":\"count-v1\",\"invocation_id\":\"mci-123456780abc71238abc123456789abc\",\"evidence_id\":\"ev-1a2b3c4d5e6f478890abcdef12345678\",\"artifact_hash\":\"sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af\",\"logical_result_hash\":\"sha256:2222222222222222222222222222222222222222222222222222222222222222\",\"program_sha256\":\"sha256:372be9d757c83797defe319618fb9227d82e4e5ba98203ab082cba1b394afee3\",\"rows\":4,\"matched\":2,\"complete\":true,\"mode\":\"program\",\"rule\":{\"dome\":[\"west\"],\"state\":[\"queued\",\"ready\"]},\"output\":\"count\"}"
      }
    ]
  }
}
```

Alternatively, an incomplete table would yield a tool failure inside HTTP 200. `evidence-incomplete` is a proposed problem slug. `resultType: "complete"` means the RPC finished, even here.

```json
{
  "jsonrpc": "2.0",
  "id": 5,
  "result": {
    "resultType": "complete",
    "_meta": {
      "io.modelcontextprotocol/serverInfo": {
        "name": "munarium-server",
        "version": "0.0.0-example"
      },
      "io.munarium/result": "problem",
      "io.munarium/problem": "evidence-incomplete"
    },
    "isError": true,
    "structuredContent": {
      "type": "https://munarium.ioka.io/problems/evidence-incomplete",
      "status": 422,
      "title": "Incomplete evidence",
      "detail": "Cannot establish full coverage."
    },
    "content": [
      {
        "type": "text",
        "text": "{\"type\":\"https://munarium.ioka.io/problems/evidence-incomplete\",\"status\":422,\"title\":\"Incomplete evidence\",\"detail\":\"Cannot establish full coverage.\"}"
      }
    ]
  }
}
```

For legacy results omit `resultType` and the modern `serverInfo` metadata entry. Preserve `isError`, the Munarium metadata, structured content and text. Check the raw envelope before any client unwraps it.

- **Transport.** Distinguish missing routes, HTTP 401/403 and overload from tool errors. No work can be inferred from a timeout.
- **Protocol.** Reject a mismatched JSON-RPC ID or unexpected variant. A modern header mismatch gives `-32020`, an unsupported version `-32022`, an unknown method `-32601` and an unknown tool `-32602`. Negotiate before sending work.
- **Tool.** A recognized but forbidden form returns a problem such as `scope-missing` or `mcp-tool-unavailable`. Keep existing evidence denials, `result-too-large` and `mcp-audit-unavailable` distinct. Register new incomplete, invalid program and limit outcomes in the [error registry](../../server/docs/api/errors.md). No partial rows, guest exceptions or protected identifiers in failures.
- **Success.** Require the correct profile, form, rule, output, bound ID and hashes, exact coverage and `0 ≤ matched ≤ rows`. Require group totals to agree, verify the program digest when applicable and retain the invocation reference. Resolve an authorized manifest to check proof if the binding lacks it. These checks do not prove the arithmetic to an external client. Independent verification requires an authorized recount.

## Evidence and release

Both paths require a preapproved profile for a committed `canon@1` CSV table. Bind the source version, expected period, schema, distinct field names and IDs, types, nullability and allowed values. Require `identity.rows`, no truncation, sufficient coverage, no disqualifying exclusion or redaction and a valid retention state. If the binding cannot establish these conditions, decline the exact count. Keep the [manifest](../../server/src/munarium-core/src/evidence.rs), rule and coverage with the protected citation. `logical_result_hash` identifies the logical result. `artifact_hash` identifies its serialized bytes. Neither proves that every real observation reached the table.

The [row reader](../../server/src/munarium-server/src/evidence_api.rs) uses manifest names and produces strings or nulls. For this profile restrict the table to the approved, nonempty string values and simple one-line fields. Reject missing or unknown values. Extending the profile to numbers needs null checks, explicit ranges and exact parsing. Text comparison can order “10” before “2”.

A must validate the decoded pages. To verify the bytes too, reconstruct the complete [canonical CSV](../../matrix/src/munarium-matrix-workers/src/evidence.rs) in manifest order for this restricted profile, including quoted header and final LF, and compare byte length and digest. Page metadata alone cannot do this. B checks the original bytes directly, including length, hash, header, row count and field widths, before trusting the data.

```mermaid
sequenceDiagram
    accTitle: Server count from admission to release
    accDescr: A failed check prevents release. The Server stops the worker before verifying the answer and committing the release decision. The client separately checks its destination.
    participant C as Client host
    participant S as Server
    participant D as Audit and evidence
    participant W as Worker
    C->>S: Bound call with delegated authority
    S->>S: Check route, caller, scope and input
    alt Invalid or unauthorized
        S-->>C: Refuse without reading
    else Eligible
        S->>D: Commit admission and reserve budget
        alt Admission unconfirmed
            S-->>C: Unavailable, no read
        else Confirmed
            S->>D: Authorize, log and read one source
            opt Complete table in program mode
                S->>W: Validated rows, rule and program
                W-->>S: One label per row or failure
            end
            S->>S: Stop and reap any worker
            alt Denial, gap, limit, cancellation or failed cleanup
                S->>D: Withhold result and reconcile cost
                S-->>C: Safe status if connected
            else Clean finish
                S->>S: Apply rule, verify any labels and build count
                S->>D: Recheck access and commit release if valid
                alt Verified and committed before deadline
                    S-->>C: Release derived count and proof
                    C->>C: Check proof and access before display
                else Any failure
                    S-->>C: Withhold count
                end
            end
        end
    end
```

### Implementing the Server path

1. **Gate requests.** Add settings and compatibility checks to [`mcp.rs`](../../server/src/munarium-server/src/mcp.rs). In [`mcp_tools.rs`](../../server/src/munarium-server/src/mcp_tools.rs) extend `CATALOG`, `offer`, `list`, `execution_fields`, `input_schema` and `plan`. Replace the single operation-scope assumption for this entry with one shared eligibility check. Validate sizes and allowed forms before admission. Reject duplicate fields before decoding into a map. Use a dedicated action in `dispatch_action` with no caller-selected route. Mark it read-only, non-destructive and closed to external systems.
2. **Admit before reading.** Check tenant, subject, scope and token before reserving work. Confirm the PostgreSQL `mcp_invocations` commit under the existing admission deadline. Reserve a bounded compute slot and budget before reading application data. A missing acknowledgement, unavailable store or failed reservation stops the request. A pre-admission refusal can lack an invocation row.
3. **Read once.** Factor an audited bounded scan from `resolve_readable` and `op_get_rows` in the evidence service. Preserve native authorization under the caller's identity. Check current authority before resolution and enforce byte limits during storage I/O, before allocating the full object. Reuse one verified buffer for the computation. Keep authorization, storage and runtime dependencies outside `munarium-core`.
4. **Verify and release.** After any worker exits, require confirmed cleanup and no unresolved work. Recheck the original credential, expiry, revocation, source manifest, retention, deployment policy and budget. Reconstruct the projection, check the entire serialized reply size and order cancellation against the release decision. Commit the protected release record before sending. Withhold the answer if any check fails. Track transmission separately. A lost acknowledgement leaves delivery unknown. The client must still authorize display, history and export. A later revocation cannot recall data already sent.
5. **Make the audit link explicit.** [Admission storage](../../server/src/munarium-server/src/mcp_store.rs) currently records the outcome on a best-effort basis. Add a durable completion and release record tied to the invocation, protected source references, rule and program digests, policy and worker versions, resource use and cleanup. Use an additive migration. Never log credentials, source text, raw rows or arbitrary error output. Keep ordinary evidence access records. A missing artifact can have no access row.

Neither form takes `operation_key`. Repeating a pure read has no domain effect, but each attempt gets fresh authorization, a new admission and a charge against resource limits. A JSON-RPC ID cannot recover an answer. Do not retry automatically or switch to another path after a refusal. Existing recovery for `search`, `ask` and `close_session` is unchanged.

### The optional program worker

Use the same design in the client for A or beside Server for B. The trusted owner sends only validated rows, rule and source over bounded pipes. Start a fresh unprivileged process for one invocation. Parse exactly one synchronous arrow expression with a [JavaScript parser](https://docs.rs/swc_ecma_parser/latest/swc_ecma_parser/) inside it. Reject diagnostics, annotations, imports, dynamic code construction and asynchronous work. Use the original expression with a fixed wrapper. No TypeScript compiler, package loading or supplied bytecode.

Pin a [QuickJS](https://bellard.org/quickjs/quickjs.html) interpreter compiled to a core WebAssembly module. Run it in a fresh [Wasmtime](https://docs.wasmtime.dev/security.html) store with **zero imports**, including no WASI. Copy bounded inputs into guest memory and copy out only a bounded label vector. Remove clocks, randomness, module loaders and runtime evaluation from the guest interface. Prove that build and its import list before exposing the switch. Syntax checks and type declarations cannot enforce containment.

Use an isolated Linux worker with a separate identity, empty environment, no network, no host mounts or handles beyond the pipes, a system-call allowlist and [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) resource controls. Disable the program form on unqualified platforms. A supervisor independent of the request owns timeouts, kill, reap and crash reconciliation. Ignore late results. On supervisor loss the service manager kills the worker group. Hold capacity until cleanup and accounting are confirmed.

Treat disconnect as cancellation under the [modern HTTP rules](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation). Stop new work, cancel I/O and terminate the worker on disconnect, deadline or withdrawal. Finish accounting outside the dropped request. The current unary handler answers notifications with 202 before dispatch. That acknowledgement does not prove a read stopped. In A the client must discard late replies and reconcile unknown work.

### Initial limits to test

These are proposed ceilings for a trial, independent of any model limit. The owner enforces them across the request and charges failed attempts too.

| Owner | Proposed ceiling and response |
|---|---|
| A host or B service | One source, 2,000 rows, 1 MiB of CSV, 8 fields and 8 KiB of released JSON. Stop at the first excess. Limit repeated requests by subject and tenant. Withhold small groups when disclosure policy requires it. Counts can leak information across repeated comparisons. |
| A host | At most 12 service reads including two manifests, 4 MiB of replies and 15 seconds total. One active request per session. Reject overrun even if a later page might finish. |
| B service | Keep existing MCP and ordinary REST permits. Add one compute slot per tenant across replicas, two per replica and a 5-second deadline including checks and cleanup. Cap trusted buffers at 8 MiB per run. Refuse excess work without queueing. |
| Either program owner | One attempt, 4 KiB of source, 32 KiB of worker output, 128 MiB process memory, one CPU core and 1 second wall time within the outer deadline. Reserve the final second of the outer deadline for cleanup and release. |
| Wasmtime host | One 32 MiB linear memory, 16 MiB interpreter heap, 256 KiB interpreter stack and 20 million [fuel units](https://docs.wasmtime.dev/examples-interrupting-wasm.html) without refills. Trap on exhaustion. [Store limits](https://docs.rs/wasmtime/latest/wasmtime/trait.ResourceLimiter.html) miss some host allocations. Calibrate against the actual worker, including parsing and startup. |

Ship a versioned offline worker bundle separately from the ordinary binary. Verify its digest, runtime, no-import check, policy and OS isolation at startup. The [Server image](../../server/Dockerfile) targets a static musl build below 30 MB. [Wasmtime lists both Linux musl targets as Tier 3](https://docs.wasmtime.dev/stability-tiers.html). Qualify each worker build, license and update path independently. Do not assume it fits that image. No hosted executor is required.

Require authentication, durable audit, live revocation checks and consistent policy across replicas for both paths. MCP must be enabled for B and for A over MCP. A over REST can operate independently. Qualify both MCP revisions on an isolated deployment. To withdraw a path, turn it off, revoke affected grants and reconcile active work. Current `recovery-only` behavior for keyed tools cannot drain this new read by itself.

## Choosing where to count

When both paths are available, choose according to where rows may travel and what the host can run. Use the same approved rule and evidence checks in either location.

For **600 small rows** within byte limits, assume one known reference, no retries, no discovery overhead and the final authorization checks above. Each [current rows request](../../server/src/munarium-server/src/evidence_api.rs) loads and scans the entire CSV. These estimates count evidence requests only. Measure grant issuance and policy checks separately and include them in end-to-end timings.

| Path | Requests over the network | Full CSV scans in Server | Rows delivered to client / forwarded to model |
|---|---:|---:|---:|
| Direct MCP with pages forwarded once | 2 manifests + 3 pages | 3 | 600 / 600 |
| A over MCP | 2 manifests + 3 pages | 3 | 600 / 0 |
| A over REST | 2 manifests + 1 page | 1 | 600 / 0 |
| B typed count or program | 1 call with internal checks | 1 | 0 / 0 |

For four rows, both A transports take three requests and one scan. B still needs authority checks, storage access and audit. Add any independent client manifest reads to its cost. A program also pays for startup, copying and verification. For frequent fixed reports, compare an existing reviewed aggregate before adding any new computation.

- **Use A** for trusted applications with a local helper and small or nearby extracts. A host restricted to MCP can still use A if it can install local logic.
- **Use B** when the host cannot install a helper or when repeated scans and transfers dominate. Measure demand with instrumented request traces. The existing [invocation](../../server/src/munarium-store-pg/migrations/0070_mcp_endpoint.sql) and [access](../../server/src/munarium-store-pg/migrations/0023_evidence.sql) tables lack a shared run key. Avoid inferring completed scans from timestamps.
- **Measure placement costs.** Compare direct MCP, both A transports and typed B on the same inputs. Randomize at least 100 runs per case on a pinned test deployment with a second tenant under load. Record correctness, proof, bytes to the model and client, p95 completion time, scans, CPU, memory, audit cost and neighbor throughput. For hosts that can run either path, recommend B on performance grounds if it lowers p95 by at least 30% over the best feasible A within a predeclared cost ceiling and at most 5% neighbor throughput loss. This threshold guides the caller's choice. Both paths ship regardless of which is faster.
- **Consider programs last.** Compare with a typed rule extended to grouping. Require a measured improvement in correct completions on unseen tasks within the same budgets and independent containment review. If the same trusted rule gives the same answer, keep the typed implementation.

## Acceptance tests

- **Console and policy.** Test all four combinations, first install, upgrade, restart, unauthorized writes, concurrent saves and the audit trail. Disable one path mid-run, then re-enable it. Verify the old grant stays invalid, the other path keeps working and a stale replica cannot release a result.
- **Client.** Exercise A over REST and MCP. With A off, check that the helper is unavailable and a cached A grant fails on each transport. With both off, verify an ordinary authorized reader can still read. With MCP disabled, verify A still works over REST. Test a missing policy, a changed source and a refusal without fallback.
- **Server.** Extend [Server tests](../../server/src/munarium-server/src/mcp_tests.rs), especially `the_compiled_table_is_closed`, A1, A3, A4 and A6. Preserve the six-tool research catalog. Check the evidence listing for each grant, a direct call after B is disabled, wrong tenants and grants used on the wrong path. Neither default switch may enable programs.
- **Parity and safe failure.** Require both paths to return 2 of 4 for the example with matching evidence and coverage. Test missing fields, invalid coverage, cancellation during I/O, revocation before release, lost audit acknowledgements and rollback. Test traps and cleanup if programs are enabled. Any disclosure, wrong count, missed revocation, missing required audit or failed cleanup blocks release.

Run the [real-client qualification](../../server/docs/ops/mcp-client-qualification.md) on both revisions with the [SDK harness](../../server/tools/compat/mcp_sdk.mjs). A passing schema check alone cannot establish interoperability.
