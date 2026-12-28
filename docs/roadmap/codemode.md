<!-- SPDX-License-Identifier: Apache-2.0 -->
# Code Mode for read-only evidence

**Add one Server MCP tool, `compute_evidence`, that runs a short JavaScript function written by an agent against one sealed evidence table.** The agent first asks for a description of the table, then sends a function. The function runs in a separate sandbox with no tools, network, clock or credentials, and Server returns its result.

The tool is meant for tables too large for an agent to read a page at a time: **up to 100,000 rows by default, and up to 1,000,000 rows where an operator allows it**. It also serves a table of any size when the work is computing, selecting or checking, not reading: see [Uses beyond large tables](#uses-beyond-large-tables). It is **off by default**.

**Code Mode is planned for [release 1.7.0](PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets).** The maintainer set that on 27 December 2026. The standard profile ships in 1.7.0, and the large profile follows in [1.7.3](PRIORITIES.md#release-173-large-tables-large-documents-and-a-supported-platform). The tool may be switched on only after its [release checks](#before-the-tool-can-be-released) pass. Existing interfaces were checked against Munarium `476786b` on 27 December 2026. Nothing here has been built or benchmarked, and every limit is a starting point for testing.

## How it works at a glance

![Two panels compare reading a sealed table of 100,000 rows. Today, an agent makes 500 calls of 200 rows each, every row passes through the model, and Server reads the whole table again on each call. With Code Mode, the agent makes two calls: describe returns the columns and hash, and run sends a short function to a compute worker beside the table. Only the result returns to the model.](images/codemode-overview.png)

1. The agent calls `describe`. It gets the table's columns, hash and limits. No rows are read.
2. The agent writes a short function and calls `run`.
3. Server checks access. It then hands the table and the function to a separate worker that has no credentials and no network.
4. The worker runs the function once and returns one JSON value.
5. Server checks the result, records the run and returns the result marked as `derived`.

## The problem

An agent that needs a number from a sealed evidence table has one option today: read every row with `get_evidence` and count in its own context. That is slow, costs tokens and is easy to get wrong.

| Rows in the table | MCP calls today, 200 rows each | MCP calls at the proposed 1,000 rows each |
|---:|---:|---:|
| 2,000 | 10 | 2 |
| 100,000 | 500 | 100 |
| 1,000,000 | 5,000 | 1,000 |

Each call also makes Server [read and scan the whole table again](../../server/src/munarium-server/src/evidence_api.rs).

Better paging solves the small tables. It does not solve the large ones, because every row still has to pass through the model. That is why the limits in this proposal are sized for large tables. Size is not the only reason to compute beside the data: [Uses beyond large tables](#uses-beyond-large-tables) lists the others.

Code Mode moves the computation to the data. The interaction follows [Cloudflare Code Mode](https://developers.cloudflare.com/agents/tools/codemode/), where a model sees typed declarations and writes code against them. This design gives the code **one table and no tools**, and adds its own rules for errors.

## Uses beyond large tables

Large tables set the limits. They are not the only reason to compute beside the data. Three properties of this design hold for a table of any size:

- **Only the result reaches the model.** The rows stay beside the data.
- **The computation is exact and repeatable.** The same table and program give the same result digest, and the run is recorded.
- **The program reads every row.** It cannot skip one, as a model reading pages can.

These matter at default settings. A Matrix query seals at most 500 rows per query contract unless an administrator raises the limit (see [Limits](#limits)), so most sealed tables are small until then.

### Uses the design already supports

The tool needs no change for these. They are part of what `compute_evidence` is for, and the [accuracy evaluation](#acceptance-tests) includes questions of each kind.

| Use | Example | Why a program helps |
|---|---|---|
| Exact arithmetic on a small table | A total, a weighted average, a median, a share of the total, a ranking with ties | A model that has read 300 rows still adds them unreliably |
| Few rows with large cells | Three fields from a JSON column, or the length of a long text column | The table is small in rows and large in tokens. `JSON.parse` is available to a program |
| Learning a table's shape before asking | Distinct values, the share of nulls, the smallest and largest value, duplicate keys | One short program replaces reading the table to find out what it holds |
| Selecting the rows that matter | The 20 rows that match a compound condition, a pattern or a computed score | The agent reads those 20 rows. Today it reads every row to find them |
| Checking a statement | "No invoice is above its approved amount": true or false, with the rows that break it | The reply is a result with its counterexamples, and anyone with access can run it again |
| Keeping row detail out of the model's context | A count by region over rows that each hold personal details | Only the aggregate reaches the model |

The last use reduces what a model receives. It is not an access control. A program can return rows up to the output limit, and the caller may read them in any case: see [What users and administrators should know](#what-users-and-administrators-should-know).

### Small extensions

Each keeps one table, one program and the same sandbox. None is scheduled, and each would be a new work unit.

- **A fuller `describe`.** The [manifest](../../server/src/munarium-core/src/evidence.rs) already records each column's type, unit, scale and additivity, whether the column is part of the key, and the table's freshness and completeness. `describe` could return them, so that a program does not add a column that must not be added, or mix units. The [decision record](../../server/docs/design/code-mode-decision.md#results-and-records-before-170-a5) proposes this for the declarations (D26). `describe` could then be the first call for any sealed evidence: for a table too small to need a program, or one that cannot be computed over, it still says what the evidence is and how to read it.
- **Exact decimals and large integers.** `Number()` cannot hold every `decimal` or `int64` value, so a total of money can be wrong in its last digits. This is [open decision 4](#open-decisions), and exact arithmetic on small tables depends on it.
- **Dates without a clock.** `Date` is removed, so a program must work out day differences and months by hand. A function that only converts ISO text to a number gives no access to the current time, and results stay repeatable.
- **Rows returned by identifier.** A program returns row identifiers, and the worker attaches those rows from the sealed table unchanged. The choice of rows is derived. The rows are the sealed rows, so a client can cite them. The manifest's row identity rule, by key or by position, defines the identifier.

### Larger extensions

Each changes what a program can reach or what a result means, so each needs its own decision record before any design work.

- **Two seals of the same query compared.** Which rows were added, removed or changed between them, matched by key. This is the narrowest case of [several tables in one program](#not-in-this-plan).
- **A long document's passages as rows.** Ranked search returns the best matches, not every match. A program over all of a document's passages could answer "list every mention" and "does any section say this". It needs a sealed snapshot of the passages, which this page does not design.
- **Reviewed programs.** A program that a person has approved, identified by its digest, could carry a stronger marking than `derived`. That would be a route from an agent's computation to the reviewed figures that [governed reports](reporting.md#principles) require.
- **Run again on a new seal.** A stored program runs when the same query is sealed again, and reports whether its result changed.
- **Observations.** Windows, rates, gaps and threshold crossings over a batch of typed observations. The [decision record](../../server/docs/design/code-mode-decision.md#results-and-records-before-170-a5) proposes tables only in 1.7.0 (D20).

Three exclusions under [Not in this plan](#not-in-this-plan) stay as they are: computing over rows the caller cannot read, tools inside the sandbox, and programs that join unrelated tables.

## What comes first

Three improvements help every caller, with or without Code Mode. They are the first work in 1.7.0, and part of the [application API work](application-apis.md#u7-evidence-row-reads):

- **UX11:** faster and larger evidence pages, and a correct row reader.
- **UX12:** client libraries that fail on an incomplete page instead of counting short.
- **UX13:** a measurement of how often agents read whole tables.

## Before the tool can be released

Placing Code Mode in 1.7.0 settles whether to build it. These checks still decide whether the tool may be switched on in a release:

1. **Paging is fixed first.** UX11, UX12 and UX13 ship before the tool, in the same release.
2. **The exception is written down.** [CM1](#work-units) records the exception for agent-written code, the scope, the tool set and the result contract, before any Code Mode code.
3. **The sandbox can be built.** A short trial ([CM2](#work-units)) must show that the worker meets the limits and isolation described here.
4. **The containment review passes** ([CM4](#work-units)).
5. **Agents get right answers.** The accuracy evaluation ([CM7](#work-units)) passes with real clients.

The UX13 measurement no longer decides whether to build the tool. It sets the default limits and supplies real questions for CM7. It also shows how many tables are too large for the standard profile, which is the case for the large profile in 1.7.3.

**Reviewed features still come first.** A Matrix [`MetricView` or `DataView`](../../matrix/docs/guides/mode-b-query.md) already groups and totals data at the source. [Bounded evidence reads](application-apis.md#bounded-evidence-reads) could add typed filters and counts. Both are safer than running code. Use them where they answer the question.

```mermaid
flowchart TD
    accTitle: Checks before Code Mode is released
    accDescr: The paging fixes ship first and the exception is recorded. The worker trial must pass before the worker and the tool are built. The containment review and the accuracy evaluation must both pass before the tool may be enabled in a release. A failed trial sends the design back for change. A failed review or evaluation holds the tool back until the finding is fixed.
    A["Ship the paging fixes: UX11 to UX13"] --> B["CM1: record the exception"]
    B --> C{"CM2: does the sandbox trial meet the limits and isolation?"}
    C -- No --> R1(["Change the design and repeat the trial"])
    C -- Yes --> D["Build the worker and the tool: CM3, CM5 and CM6"]
    D --> E{"CM4: does the containment review pass?"}
    E -- No --> R2(["Hold the tool back and fix the finding"])
    E -- Yes --> F{"CM7: does the accuracy evaluation pass?"}
    F -- No --> R2
    F -- Yes --> G(["The tool may be enabled in 1.7.0"])
```

## One worked example

An observatory asks, "Break down all queued or ready rows by dome." The approved export is a sealed table. These are the complete fictional CSV bytes in UTF-8, with a line feed after every line, including the last.

```csv
"dome","state"
"west","queued"
"east","queued"
"west","ready"
"west","done"
```

**Answer: west 2, east 1, from 4 rows.** The result describes this artifact only. It is not a new seal or a claim about the live queue.

```mermaid
sequenceDiagram
    accTitle: Describe, then run
    accDescr: The agent asks for a description of the table, writes a function and sends it. Server checks access, a separate worker runs the function, and Server returns a derived result or an error.
    participant A as Agent
    participant S as Server
    participant W as Compute worker
    A->>S: describe (evidence ID)
    S-->>A: Declarations, artifact hash, coverage and limits
    A->>S: run (evidence ID, hash and program)
    S->>S: Authorize, admit and read the table
    S->>W: Table bytes and program
    W->>W: Verify hash, parse rows and run once
    W-->>S: JSON result or failure
    S->>S: Check result, recheck access, record completion
    S-->>A: Derived result, or error with line
```

## The tool

`compute_evidence` has a required `mode` of `describe` or `run`.

The tool is `compute_evidence`. The scope a credential needs to call it is `evidence_code`. The scope name tells whoever grants it that the credential may run agent-written code over evidence.

| Field | Mode | Rule |
|---|---|---|
| `mode` | both | `describe` or `run` |
| `evidence_id` | both | 1–256 UTF-8 bytes |
| `artifact_hash` | `run` only | `sha256:` and 64 lower-case hex digits, as returned by `describe` |
| `program` | `run` only | JavaScript source, up to the [program limit](#limits) |

Refuse unknown fields, and refuse `run` fields in `describe` mode. The tool cannot select a route, a second table, a connector or another tool. Its annotations are `readOnlyHint: true`, `destructiveHint: false`, `idempotentHint: true` and `openWorldHint: false`. They are hints to the client and never authorize anything.

The tool description is fixed and contains no tenant data:

> Compute over one sealed evidence table. Call with mode "describe" to get the table's hash, declarations and limits. Then call with mode "run" and a JavaScript arrow function `(rows) => result`. The function runs once, synchronously, with no imports, network, clock or randomness. Return a JSON value. Program errors include a line number when it is known.

### Describe

`describe` checks that the caller may read the evidence, then answers from the manifest alone. It does not read the table or use a compute slot.

```json
{
  "profile": "codemode-v1",
  "mode": "describe",
  "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
  "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
  "computable": true,
  "rows": 4,
  "coverage": { "truncated": false, "rows_excluded": 0, "masked_columns": [] },
  "limits": { "rows": 100000, "table_bytes": 33554432, "program_bytes": 8192, "output_bytes": 32768 },
  "declarations": "type Row = { ... }"
}
```

When a table cannot be computed over, `computable` is false and a `reason` says why, so the agent does not waste an attempt. `rows` is null when the manifest does not record a count. The worker then counts the rows itself and refuses a table over the limit.

The agent sends `artifact_hash` back with `run`. This ties the program to the exact table it was written for.

The `declarations` text for the example is:

```ts
/** Sealed table. 4 rows. Read-only. Every value is text or null. */
type Row = {
  dome: string;
  state: string;
};
/** Read rows in order with for...of, or use these methods. */
interface Rows extends Iterable<Row> {
  readonly length: number;
  at(index: number): Row | undefined;
  filter(test: (row: Row, index: number) => boolean): Row[];
  map<T>(fn: (row: Row, index: number) => T): T[];
  reduce<T>(fn: (total: T, row: Row, index: number) => T, initial: T): T;
  forEach(fn: (row: Row, index: number) => void): void;
  some(test: (row: Row, index: number) => boolean): boolean;
  every(test: (row: Row, index: number) => boolean): boolean;
  find(test: (row: Row, index: number) => boolean): Row | undefined;
}
type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Program = (rows: Rows) => Json;
```

Rules for the declarations:

- One property per manifest column, in order, using the manifest name. Quote names that are not valid identifiers.
- A nullable column is `string | null`. Numbers and dates arrive as text. A comment gives the column's declared type, so the agent knows to convert with `Number()`.
- Column names come from tenant data. Escape them so a name cannot end a comment or add code to the declarations.
- The manifest does not list a column's allowed values. An agent that needs them can run a short program that returns the distinct values.
- The declarations guide the model. Server never type-checks a program against them.

### Run

```js
(rows) => {
  const counts = {};
  for (const r of rows) {
    if (r.state === "queued" || r.state === "ready") {
      counts[r.dome] = (counts[r.dome] ?? 0) + 1;
    }
  }
  return counts;
}
```

The call, shown as `tools/call` params:

```json
{
  "name": "compute_evidence",
  "arguments": {
    "mode": "run",
    "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
    "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
    "program": "(rows) => {\n  const counts = {};\n  for (const r of rows) {\n    if (r.state === \"queued\" || r.state === \"ready\") {\n      counts[r.dome] = (counts[r.dome] ?? 0) + 1;\n    }\n  }\n  return counts;\n}"
  }
}
```

Program rules:

- Exactly one synchronous arrow function taking one parameter.
- No `import`, `export`, `async`, `await`, generators or `eval`. Every route to building code from text is removed, including function constructors reached through a prototype.
- Loops, variables, closures, nested functions and the standard string, array, object, `Map`, `Set`, `Math` and `JSON` built-ins are available.
- `Date`, `Math.random`, timers, locale-dependent formatting, `WeakRef` and `FinalizationRegistry` are removed.
- `rows` is read-only. Each row is a read-only object with no inherited properties, so a column named `constructor` or `__proto__` is ordinary data.
- The result must be valid JSON within the output limit. `undefined`, functions, symbols, cyclic values and numbers that are not finite are errors.

**Rows are decoded as the program reads them.** The worker holds the table bytes once and builds each row on demand. A program that totals a million rows does not need a million row objects in memory. A program that keeps every row can still reach the memory limit, and gets a clear error.

![Inside one run of the worked example. On the left, the table's bytes are held once and their hash is verified. In the middle, one row at a time is decoded and passed to the agent's function, which keeps a running count for each dome. On the right, the function returns a single JSON value with west 2 and east 1, which is marked as derived and returned with the artifact, program and result hashes. Four meters along the bottom show the limits on fuel, memory, output size and time.](images/codemode-run.png)

### Results

A successful run, shown as `structuredContent`:

```json
{
  "profile": "codemode-v1",
  "mode": "run",
  "derived": true,
  "result": { "east": 1, "west": 2 },
  "rows": 4,
  "coverage": { "truncated": false, "rows_excluded": 0, "masked_columns": [] },
  "invocation_id": "mci-123456780abc71238abc123456789abc",
  "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
  "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
  "program_sha256": "sha256:60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42",
  "result_sha256": "sha256:9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336",
  "worker": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
}
```

The artifact, program and result digests are real values for the bytes in this document. The program digest covers the source with line feeds between lines and no trailing newline. The result digest covers canonical JSON with sorted keys and no whitespace. The invocation ID and worker digest are illustrative.

A failed program is a tool error inside HTTP 200:

```json
{
  "type": "https://munarium.ioka.io/problems/program-failed",
  "status": 422,
  "title": "Program failed",
  "detail": "TypeError: cannot read property 'dome' of undefined",
  "line": 4,
  "column": 14
}
```

| Proposed problem | When | Try again? |
|---|---|---|
| `program-invalid` | The source does not parse or breaks a program rule | With a corrected program |
| `program-failed` | The function threw, or returned a value that is not valid JSON | With a corrected program |
| `program-limit` | The program reached the work, memory or output limit. Names the limit | With a program that does less |
| `compute-timeout` | The run took too long on the clock, usually because the worker was busy | Yes, unchanged |
| `compute-unavailable` | The worker cannot be reached. Nothing ran | Yes, later |
| `evidence-not-computable` | The table is too large, is not CSV, or has two columns with the same name. Gives the reason and the limit | No |
| `evidence-incomplete` | The manifest says the table was cut short, or its rows do not match the declared count | No |

Existing problems keep their meaning: evidence denials, `evidence-hash-mismatch`, `scope-missing`, `mcp-tool-unavailable`, `result-too-large`, `overloaded` and `mcp-audit-unavailable`. Register the new ones in the [error registry](../../server/docs/api/errors.md). `line` and `column` are new optional fields on the shared problem type.

A program can put row values into an error message, so error text counts as output. Limit `detail` to 1 KiB. Never include a host path, a stack trace or worker internals.

### What the agent does with each reply

```mermaid
flowchart TD
    accTitle: How an agent uses describe, run and each reply
    accDescr: The agent calls describe. If the table can be computed over, it writes a function and calls run. A result is reported as a computation. A program error is fixed and sent again. A limit error needs a smaller program. A busy or unreachable worker is retried later. Any other refusal ends the attempt.
    A(["A question needs a number from a sealed table"]) --> B["Call describe"]
    B --> C{"Is the table computable?"}
    C -- No --> D(["Tell the user why"])
    C -- Yes --> E["Write a function from the declarations"]
    E --> F["Call run with the hash and the function"]
    F --> G{"What came back?"}
    G -- "A result" --> H(["Report it as a computation over the cited evidence"])
    G -- "program-invalid or program-failed" --> I["Fix the function, using the line number"]
    G -- "program-limit" --> J["Write a function that does less"]
    G -- "compute-timeout, compute-unavailable or overloaded" --> K["Wait, then send the same call"]
    G -- "Any other refusal" --> L(["Stop and report the refusal"])
    I --> F
    J --> F
    K --> F
```

Every `run` call is a new attempt. It is authorized again and counted against the caller's quota.

Both MCP revisions use the existing [result and problem envelopes](../../server/docs/ops/mcp.md), with one output schema covering every form.

### What a result means

- **Derived, not verified.** `derived: true` marks a value computed by a program nobody reviewed. Server vouches for which table was read, which program ran and that the run was contained. It does not vouch that the program answers the question.
- **Honest about gaps.** `coverage` repeats what the manifest says about excluded rows and masked columns. A count over a table with excluded rows is a count of what was sealed. A cut-short table is refused.
- **Repeatable.** The same table, program and worker version give the same result, so an authorized person can run it again and compare `result_sha256`.
- **Not a governed figure.** Clients show a result as a computation over cited evidence. It cannot be used as a number in a [governed report](reporting.md#principles) or a [certified answer](learning.md#l5-certified-answers), where figures come from reviewed queries.

## Limits

Two profiles, set by the operator. These join the shared limits in [Server limits](limits.md).

| Limit | Standard (default) | Large (operator opts in) |
|---|---|---|
| Rows | 100,000 | 1,000,000 |
| Table size | 32 MiB of CSV | 256 MiB, today's largest sealed artifact |
| Program | 8 KiB | 8 KiB |
| Result, including error text | 32 KiB | 32 KiB |
| Sandbox memory | 128 MiB | 512 MiB |
| Worker process memory | 256 MiB | 1 GiB |
| Work | A base amount of fuel, plus an amount for each byte of the table | Same formula |
| Time for one run | 10 seconds | 30 seconds |
| Whole request, with checks and cleanup | 15 seconds | 45 seconds |
| Runs at once, per worker replica | 2 | 1 |

- **Work is measured in fuel, not seconds.** Fuel counts the instructions a program runs, so the same program stops at the same point on a fast or slow machine. The clock is a backstop. Reaching it is reported as `compute-timeout`.
- **Refuse, do not queue.** A worker accepts a run only when it has a free slot. When every slot is busy, the caller gets `overloaded` at once and can retry.
- **Attempts count, including failures.** From 1.7.2 they count against the per-tenant and per-credential [quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application). Until then, one credential may have one run in progress at a time.
- **Matrix evidence is small by default.** A Matrix query seals at most [500 rows and 1 MiB per query contract, and 10,000 rows and 8 MiB per source](../../matrix/src/munarium-matrix-types/src/assets.rs), whichever is smaller, unless an administrator raises them. Large tables need those settings raised too, or another system that seals them.
- **Large needs streaming.** Server reads a whole artifact into memory today. The large profile waits for the streaming storage in [SL3](limits.md#work-units).

**Parquet.** Server stores Parquet evidence but does not decode it. Version 1 returns `evidence-not-computable`. A later version could decode it inside the worker, which would add a second complex parser to the sandbox and needs its own review.

## The sandbox

Run programs in a **separate, optional compute worker**, never inside Server. A deployment that does not use Code Mode does not install it.

| Layer | What it is | What it stops |
|---|---|---|
| Language | A QuickJS-family interpreter with unpredictable and code-building features removed | Use of time, randomness and code loading |
| WebAssembly | The interpreter compiled to WebAssembly and run in a new [Wasmtime](https://docs.wasmtime.dev/security.html) instance for every run | Interpreter memory bugs reaching the worker, and runaway work or memory |
| Process | A new process for every run, with a system-call allowlist and memory and time limits | A bug in Wasmtime reaching other runs |
| Container | A separate service with no database or storage credentials, no outbound network, a read-only file system and no Linux capabilities | A full escape reaching Munarium's data |

![The sandbox as four nested boxes. Munarium Server sits on the left and holds the credentials, database and evidence store. It sends one table and one program to the compute worker over a private connection and receives one JSON result or a failure. The worker container has no credentials and no outbound network. Inside it, a new process is started for every run. Inside the process, a new WebAssembly instance has fuel and memory limits. Inside that, a JavaScript interpreter has no clock, randomness or code loading. The agent's function runs at the center.](images/codemode-sandbox.png)

**What the worker does:**

- It receives one table and one program over an authenticated private connection. It parses both inside the per-run process, so no untrusted source or table is parsed in Server.
- It verifies the table's hash, and withholds the result if the hash does not match.
- The WebAssembly guest can only receive its input and return its output. Whether that means no imports or an empty system interface is an [open decision](#open-decisions).
- A supervisor inside the worker stops, cleans up and records every run, even when the caller disconnects. Late output is discarded.

**Same input, same result.** Follow Wasmtime's [settings for deterministic runs](https://docs.wasmtime.dev/examples-deterministic-wasm-execution.html): fixed handling of NaN values, no relaxed vector instructions, memory allocated before the run starts, and fuel instead of timers.

**Platform.** The [Server image](../../server/Dockerfile) uses musl, which Wasmtime lists in its [lowest support tier](https://docs.wasmtime.dev/stability-tiers.html). Build the worker as its own glibc Linux image. Wasmtime lists 64-bit x86 in its highest tier and 64-bit Arm one below. Offer the tool only on a qualified platform.

**What the trial must prove.** Per-run process limits must work in an ordinary Kubernetes pod without extra privileges. Where they do not, use the container's own memory limit and one run at a time. A stronger container runtime, such as gVisor, is an option for operators who want another layer.

## Who controls it

All of these must be true before a program runs:

1. The operator has enabled the MCP endpoint and installed the worker.
2. The operator has turned on the `compute_evidence` tool on the [Tool sets page](core.md#mcp-tool-sets). The switch is off after an install or upgrade, and it blocks the tool in every set.
3. A tool set containing the tool is enabled, and the credential may enter that set.
4. The credential has three scopes: `mcp`, `evidence_read` and the new `evidence_code`. An upgrade never adds the new scope to an existing credential.
5. The caller may read this evidence.

```mermaid
flowchart TD
    accTitle: Five controls before a program runs
    accDescr: A call passes five checks in order. The operator must have enabled the MCP endpoint and installed the worker, and switched the tool on. A tool set with the tool must be enabled and open to the credential. The credential must hold three scopes. The caller must be allowed to read the evidence. Any failed check refuses the call before anything is read.
    A(["An agent calls the compute_evidence tool"]) --> B{"Operator: MCP enabled and worker installed?"}
    B -- Yes --> C{"Operator: tool switched on?"}
    C -- Yes --> D{"Operator and token: tool set enabled and open to this credential?"}
    D -- Yes --> E{"Token: has the scopes mcp, evidence_read and evidence_code?"}
    E -- Yes --> F{"Access rules: may this caller read the evidence?"}
    F -- Yes --> G(["The program may run"])
    B -- No --> X(["Refused: nothing is read"])
    C -- No --> X
    D -- No --> X
    E -- No --> X
    F -- No --> X
```

Server checks at listing, at the call and again before the result is released. Turning the tool off takes effect at the next call.

**Proposed tool set.** A seventh built-in set, `evidence`, holds `get_evidence` and `compute_evidence` at `POST /mcp/evidence`. The `research` set on `POST /mcp` does not change. Operators can add the tool to their own sets within the seven-tool limit.

**An exception is needed.** The [tool-set design](core.md#design) says a tool never takes a free-form query language. This one does. By placing Code Mode in 1.7.0, the maintainer accepted that it will be built. [CM1](#work-units) records the exception in writing before implementation, with the containment and the `derived` marking as its conditions (see the proposed [Code Mode decision record](../../server/docs/design/code-mode-decision.md)).

### What users and administrators should know

- **Compute needs read access.** A program can return the rows it reads, up to the output limit. Code Mode saves effort and context. It does not hide rows from the caller.
- **The model chooses the inputs.** In an ordinary MCP client the model supplies the evidence ID, hash and program. Server still enforces access, the hash and the sandbox. It cannot confirm that the user approved the call or that the right table was chosen. A trusted application can fix the evidence ID itself and let the model supply only the program.
- **Programs may contain sensitive text.** Treat a stored program like the evidence it reads.

## Implementing it in Server

The flow below follows one `run` call. A dotted line shows the refusal for a failed step. Steps 1 to 5 fail before the table is read. Steps 9 and 10 withhold a result that already exists.

```mermaid
flowchart TD
    accTitle: What Server does with a run call
    accDescr: Ten steps in order. Server checks the fields, the controls and the quota, commits the invocation record, checks the evidence and its manifest, and reserves a worker slot. It reads the table and sends it with the program. The worker verifies the hash and runs the program once. Server checks the result, rechecks access, commits the completion record and replies. Each step has a named refusal.
    S1["1 · Check the fields and sizes"] --> S2["2 · Check the controls and the quota"]
    S2 --> S3["3 · Commit the invocation record"]
    S3 --> S4["4 · Check access to the evidence, and its manifest"]
    S4 --> S5["5 · Reserve a worker slot"]
    S5 --> S6["6 · Read the table and send it with the program"]
    S6 --> S7["7 · Worker: verify the hash, parse and run once"]
    S7 --> S8["8 · Check the result's size and form"]
    S8 --> S9["9 · Recheck the credential and the evidence"]
    S9 --> S10["10 · Commit the completion record"]
    S10 --> OK(["Reply with the derived result"])
    S1 -.-> R1["invalid-input"]
    S2 -.-> R2["mcp-tool-unavailable, scope-missing or a quota refusal"]
    S3 -.-> R3["mcp-audit-unavailable"]
    S4 -.-> R4["An evidence denial, evidence-not-computable or evidence-incomplete"]
    S5 -.-> R5["overloaded or compute-unavailable"]
    S7 -.-> R7["evidence-hash-mismatch, program-invalid, program-failed, program-limit or compute-timeout"]
    S8 -.-> R8["program-limit"]
    S9 -.-> R9["Result withheld, with the denial that now applies"]
    S10 -.-> R10["Result withheld, with mcp-audit-unavailable"]
```

The work in Server:

1. **Catalog and gate.** Add the tool to the MCP catalog and to the separate route allowlist. Check the fields and sizes before admission.
2. **Admit before reading.** Check the credential, the controls and the quota, then commit the `mcp_invocations` row. Any failure stops the request before evidence is read.
3. **Check the manifest.** Refuse tables that are too large, not CSV, cut short or have duplicate column names, before reading them.
4. **Send the table to the worker.** Reserve a worker slot, read the table with a byte limit and send it with the program. The worker uses the same strict row reader as UX11, so paging and computing always agree on what a row is.
5. **Check the result.** Confirm the size and that it is valid JSON, and compute the digests. Recheck the credential, the evidence and its retention.
6. **Record, then reply.** Commit one completion record with the artifact, program and result digests, worker version, resource use and outcome. Withhold the result if the record cannot be saved. Today's MCP outcome record is [best effort](../../server/src/munarium-server/src/mcp_store.rs), so this needs a new durable step. Also write an evidence access row of kind `compute`.

**Stored programs.** Keep the program text in its own protected table, readable only by people who may read the evidence. It follows the evidence's retention, legal hold and erasure. The audit record holds only digests. Never log a program, a row or a credential.

**No operation key.** Every attempt is a new authorization. Server never retries a program on its own.

## Work units

Sizes are first estimates.

| Unit | Work | Size | Needs | Release |
|---|---|---|---|---|
| CM1 | [Decision record](../../server/docs/design/code-mode-decision.md): free-form language exception, scope, tool set, result contract | S | None | 1.7.0 |
| CM2 | Worker trial: interpreter, limits at both profiles, repeatable results, isolation in Kubernetes | M | CM1 | 1.7.0 |
| CM3 | Compute worker: image, supervisor, private connection, chart | L | CM2 | 1.7.0 |
| CM4 | Independent containment review | M | CM3 | 1.7.0 |
| CM5 | `compute_evidence`: describe, run, checks, completion record and stored programs | M | CM3; [C1](core.md#work-units); UX11 | 1.7.0 |
| CM6 | On/off switch and `evidence` set | S | C1a, CM5 | 1.7.0 |
| CM7 | Agent accuracy evaluation and client qualification | M | CM5, CM6 | 1.7.0 |
| CM8 | Large profile | M | CM4, CM7; [SL3](limits.md#work-units) and its load test | 1.7.3 |

CM5 can be developed while the containment review runs. The tool cannot be enabled in a release until CM4 and CM7 pass.

The [release plan](PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets) gives the build order. Tenant quotas arrive in 1.7.2, after the tool. Until then, one credential may have one run in progress at a time.

```mermaid
flowchart LR
    accTitle: Order of the Code Mode work units
    accDescr: The decision record comes first, then the worker trial and the compute worker. The containment review and the tool follow the worker. The tool also needs the paging fix and tool sets. The switch and the accuracy evaluation follow the tool. A release needs both the containment review and the evaluation. The large profile comes in 1.7.3 and also needs streaming storage.
    CM1["CM1: decision record"] --> CM2["CM2: worker trial"]
    CM2 --> CM3["CM3: compute worker"]
    CM3 --> CM4["CM4: containment review"]
    CM3 --> CM5["CM5: compute_evidence tool"]
    UX["UX11: paging fix"] --> CM5
    C1["C1: tool sets"] --> CM5
    CM5 --> CM6["CM6: switch and evidence set"]
    C1a["C1a: Tool sets page"] --> CM6
    CM6 --> CM7["CM7: accuracy and client qualification"]
    CM4 --> REL(["May be enabled in release 1.7.0"])
    CM7 --> REL
    REL --> CM8["CM8: large profile, in 1.7.3"]
    SL3["SL3: streaming storage"] --> CM8
```

## Acceptance tests

- **Example.** The program above returns `{"east":1,"west":2}` with the digests in this document, on both MCP revisions.
- **Same rows everywhere.** Paging and computing agree on nulls, empty strings, blank values, line breaks inside quotes and columns that need escaping.
- **Limits.** Each profile passes at its row and byte limit with a realistic program, and refuses one unit above. Peak memory and time are recorded.
- **Repeatable.** The same inputs give the same `result_sha256` or the same `program-limit` error across runs, replicas and restarts.
- **Containment.** Endless loops, deep recursion, memory growth, very large output and hostile regular expressions all end cleanly. No program reaches the network, the file system or another run's data.
- **Safe failure.** The result is withheld after a cancellation, a revoked credential, a hash mismatch, a lost completion record or a failed cleanup.
- **Coverage.** A cut-short table is refused. Excluded rows and masked columns appear with the result.
- **Controls.** With any of the five controls missing, the tool is not listed and a direct call is refused. The six-tool `research` set is unchanged.
- **Agent accuracy.** Run 30 to 50 plain-language questions over sample tables through real clients, including questions the table cannot answer. Compare with agents that page through the same rows. Record correct answers, attempts, tokens, and wrong answers presented as right. Include small tables as well as large ones, and at least one question for each of the [uses the design already supports](#uses-the-design-already-supports).

A disclosure, an escape, an unrepeatable result, a missed revocation or a missing completion record blocks release. Run the [real-client qualification](../../server/docs/ops/mcp-client-qualification.md) on both revisions.

## Open decisions

1. **Interpreter.** Which QuickJS-family engine, and whether to build it with no imports or use a standard build with an empty system interface. **Recommendation:** no imports, if the trial shows it can be maintained.
2. **Stored programs.** How long to keep them. **Recommendation:** no longer than the evidence they read.
3. **Allowed values.** Whether sealed manifests should list a column's allowed values, so agents need not discover them. This changes the Matrix contract.
4. **Numbers.** Whether a later profile should deliver numeric columns as numbers. JavaScript cannot hold every large integer or decimal exactly, so this needs care. Exact arithmetic on money depends on the answer.
5. **A fuller `describe`.** Whether `describe` also returns each column's unit, scale, additivity and key, and the table's freshness and completeness, and whether it becomes the first call for any sealed evidence. See [Small extensions](#small-extensions).
6. **Dates.** Whether a program gets a function that converts ISO text to a number, with no access to the current time.
7. **Rows by identifier.** Whether a result may name rows that the worker then attaches unchanged from the sealed table, so a client can cite them.

Whether to build Code Mode is no longer open. The maintainer placed it in 1.7.0 on 27 December 2026.

## When to hold the tool back

Do not enable the tool in a release if:

- the containment review finds an escape that cannot be closed; or
- agents present wrong results as right more often with Code Mode than when paging.

Either finding holds the tool back until it is fixed.

Reconsider the large profile (CM8) if the UX13 measurement shows that agents rarely read tables beyond the standard profile.

## Not in this plan

- **Typed filters and counts without code.** These belong with [bounded evidence reads](application-apis.md#bounded-evidence-reads), and are the fallback if the questions are simple.
- **Several tables in one program.**
- **Tools inside the sandbox.** A program cannot call `search`, `ask`, connectors or anything else.
- **Writes of any kind.** No sealing, publishing, ingestion or ledger access.
- **Counts without row access.** Letting someone compute over rows they cannot read needs a different design and threat model.
- **TypeScript compilation, packages or precompiled code.**
- **A hosted service.** Everything runs inside the deployment.

## What changed from the earlier proposals

| Earlier | Now | Why |
|---|---|---|
| Tables up to 2,000 rows and 1 MiB | 100,000 rows by default, 1,000,000 as an option | Better paging already handles small tables. The need is in the large ones. |
| Client and Server paths, both on by default | One Server tool, off by default. Client fixes move to ordinary work | A client that can read rows can always count them. A switch there controlled nothing. |
| A program labels rows and Server recounts | The program returns the answer | Recounting made the program pointless. |
| `describe` reads and verifies the table | `describe` reads the manifest only | It is cheaper, and it gives the agent the hash it needs to run. |
| The program is parsed in Server | Everything untrusted is parsed in a separate worker | Fewer parsers handle hostile input next to Server's credentials. |
| No error detail | A limited message with a line number | An agent cannot fix what it cannot see. |
| Measure demand, then fix paging | Fix paging, then measure demand | Paging may remove much of the need. |
| Large tables as the only purpose | Large tables set the limits. Computing, selecting and checking over a table of any size are also uses | By default most sealed tables are small, and a model that has read the rows still computes unreliably. |
| A proposal that waits for a demand gate | Planned for 1.7.0 | The maintainer placed it in 1.7.0 on 27 December 2026. The measurement now sets limits. It no longer decides whether to build. |
