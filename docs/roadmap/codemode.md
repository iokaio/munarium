<!-- SPDX-License-Identifier: Apache-2.0 -->
# Code Mode for read-only evidence

**Add one Server MCP tool, `compute_evidence`, that runs a short JavaScript function written by an agent against one sealed evidence table.** The agent first asks for a description of the table, then sends a function. The function runs in a separate sandbox with no tools, network, clock or credentials, and Server returns its result.

The tool is meant for tables too large for an agent to read a page at a time: **up to 100,000 rows by default, and up to 1,000,000 rows where an operator allows it**. It also serves a table of any size when the work is computing, selecting or checking, not reading: see [Uses beyond large tables](#uses-beyond-large-tables). It is **off by default**.

**Code Mode is planned for [release 1.7.0](PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets).** The standard and large profiles target the same release. The numbered stages in the roadmap track the internal build order. The default build includes `compute_evidence` and its connection to the worker. Each tenant starts with the tool off. The [release checks](#before-the-tool-can-be-released) apply to the final image.

## How it works at a glance

![Two ways to work over a sealed table of 100,000 rows. At 200 rows per page, reading the whole table takes 500 calls. With Code Mode, describe returns the columns and hash. Run sends a short function to a compute worker. Only the result returns to the model.](images/codemode-overview.png)

1. The agent calls `describe`. It gets the table's columns, hash and limits. No rows are read.
2. The agent writes a short function and calls `run`.
3. Server checks access and sends the table and function over a private, mutually authenticated connection. The worker starts a fresh process with no credentials or network access.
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
- **A successful computation is repeatable.** Keep the same sealed bytes, program, limits and worker version to compare result digests. JavaScript `Number()` uses binary64 arithmetic. A sum can be wrong in the last digits.
- **A program can visit every row in one call.** It can also skip rows or stop early. A table's row count says nothing about which rows the program used.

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

Before releasing the image, verify all of the following.

1. **Paging is fixed first.** UX11, UX12 and UX13 ship before the tool, in the same release.
2. **The exception is written down.** [CM1](#work-units) records the exception for agent-written code, the scope, the tool set and the result contract, before any Code Mode code.
3. **The sandbox can be built.** A short trial ([CM2](#work-units)) must show that the worker meets the limits and isolation described here.
4. **Both reviews pass.** Complete the containment review ([CM4](#work-units)) and the second safety review for the final image.
5. **Agents get right answers.** The accuracy evaluation ([CM7](#work-units)) passes with real clients.

The worker trial sets the limits for 1.7.0. UX13 supplies real questions for CM7 and shows how many tables exceed the standard profile, informing the limits for the large profile.

**Reviewed features still come first.** A Matrix [`MetricView` or `DataView`](../../matrix/docs/guides/mode-b-query.md) already groups and totals data at the source. [Bounded evidence reads](application-apis.md#bounded-evidence-reads) could add typed filters and counts. Both are safer than running code. Use them where they answer the question.

```mermaid
flowchart TD
    accTitle: Checks before Code Mode is released
    accDescr: The paging fixes ship first and the exception is recorded. The worker trial must pass before the worker and the tool are built. The containment review, second safety review and accuracy evaluation must all pass before release. A failed trial sends the design back for change. A failed review or evaluation holds the tool back until the finding is fixed.
    A["Ship the paging fixes: UX11 to UX13"] --> B["CM1: record the exception"]
    B --> C{"CM2: does the sandbox trial meet the limits and isolation?"}
    C -- No --> R1(["Change the design and repeat the trial"])
    C -- Yes --> D["Build the worker and the tool: CM3, CM5 and CM6"]
    D --> E{"Do the containment and second safety reviews pass?"}
    E -- No --> R2(["Hold the tool back and fix the finding"])
    E -- Yes --> F{"CM7: does the accuracy evaluation pass?"}
    F -- No --> R2
    F -- Yes --> G(["Release with the tenant switch off"])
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

The tool requires `mcp`, `evidence_read` and `evidence_code`. Granting `evidence_code` allows the credential to run agent-written code over evidence it can read.

| Field | Mode | Rule |
|---|---|---|
| `mode` | both | `describe` or `run` |
| `evidence_id` | both | 1–256 UTF-8 bytes |
| `artifact_hash` | `run` and subsequent `describe` pages | `sha256:` and 64 lower-case hex digits, as returned by the first `describe` |
| `column_offset` | Subsequent `describe` pages only | Integer starting at zero. For another page of declarations, use `next_column_offset` and the `artifact_hash` from the previous page. |
| `program` | `run` only | JavaScript source, up to the [program limit](#limits) |

The first `describe` takes only `mode` and `evidence_id`. A later page takes those fields plus `column_offset` and `artifact_hash`. A `run` takes only `mode`, `evidence_id`, `artifact_hash` and `program`. Refuse unknown fields. The tool cannot select a route, a second table, a connector or another tool. Its annotations are `readOnlyHint: true`, `destructiveHint: false`, `idempotentHint: true` and `openWorldHint: false`. They are hints to the client and never authorize anything.

The tool description is fixed and contains no tenant data:

> Compute over one sealed evidence table. If a required fact, period or weight is missing, say the table cannot answer. Never substitute a similar column or assume zero. Call with mode "describe" to get the table's hash, declarations and limits. Then call with mode "run" and a JavaScript arrow function `(rows) => result`. The function runs once, synchronously, with no imports, network, clock or randomness. Return a JSON value. Program errors include a line number when it is known. If describe returns next_column_offset, call describe again with column_offset set to that value and the same artifact_hash. Work depends on the cells you read. Get column names once from the first row. Use `Object.values(r)` for whole rows. Copying rows with `{...r}`, `Object.entries` or `JSON.stringify` costs several times more.

### Describe

`describe` checks that the caller may read the evidence, then answers from the manifest alone. It does not read the table or use a compute slot. This example shortens the declarations and omits `limits.column_declaration_bytes`, which depends on the configured reply limit and the request.

```json
{
  "profile": "codemode-v1",
  "mode": "describe",
  "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
  "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
  "computable": true,
  "total_columns": 2,
  "rows": 4,
  "coverage": { "truncated": false, "rows_excluded": 0, "denied_columns": [], "masked": false },
  "limits": { "rows": 100000, "table_bytes": 33554432, "program_bytes": 8192, "output_bytes": 32768, "output_depth": 64 },
  "declarations": "type Row = { ... }"
}
```

`total_columns` counts the columns of the table. A wide table can take several pages of declarations. When `next_column_offset` is present, call `describe` again with that value as `column_offset`, using the same evidence ID and `artifact_hash`. Each page repeats coverage and limits. Stop when `next_column_offset` is absent. An offset at or beyond `total_columns` gives `invalid-input`.

`limits.column_declaration_bytes` is the remaining page budget for both encoded copies of the declarations. Server reserves 8,192 bytes for the fixed response, the encoded coverage and at least 1,024 bytes for the JSON-RPC ID. A declaration is never split. If a single declaration including its comments cannot fit, both modes return `evidence-not-computable` with reason `column_name_too_long` and limit `column_declaration_bytes`.

When a table cannot be computed over, `computable` is false and a `reason` says why, so the agent does not waste an attempt. `rows` is null when the manifest does not record a count. The worker then counts the rows itself and refuses a table over the limit.

The agent sends `artifact_hash` back with `run`. This ties the program to the exact table it was written for.

The `declarations` text for the example is:

```ts
type Row = {
  readonly "dome": string; /* type="string" */
  readonly "state": string | null; /* type="string" */
};
/** Numbers and dates arrive as text. Convert explicitly, for example Number(row.amount).
 * Read only the cells you need. Get names once from the first row or use Object.values(r)
 * for whole rows. Processing every cell of a wide table can exhaust the work budget.
 * Manifest only. The worker verifies the bytes, header and row count at run time. */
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

**The guest decodes rows on demand.** Before calling the function, the host in the per-run process validates the CSV and header, counts the records and places the bytes, record offsets, column names and program in guest memory. The guest decodes each requested record from that memory. Keeping many row objects can exceed the memory limit.

```mermaid
flowchart LR
    accTitle: Counting queued and ready rows by dome
    accDescr: The host checks the sealed bytes and indexes all records. The guest decodes rows as the program requests them. The program counts three qualifying rows. Server checks access and commits the outcome before returning a derived value.
    A["Host checks hash and counts four rows"] --> B["Guest decodes requested rows"]
    B --> C["Program counts queued and ready rows"]
    C --> D["Server checks access and records the run"]
    D --> E["Derived result · west 2, east 1"]
```

### Results

A successful run, shown as `structuredContent`:

```json
{
  "profile": "codemode-v1",
  "mode": "run",
  "derived": true,
  "result": { "east": 1, "west": 2 },
  "rows": 4,
  "coverage": { "truncated": false, "rows_excluded": 0, "denied_columns": [], "masked": false },
  "invocation_id": "mci-123456780abc71238abc123456789abc",
  "evidence_id": "ev-1a2b3c4d5e6f478890abcdef12345678",
  "artifact_hash": "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af",
  "program_sha256": "sha256:60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42",
  "result_sha256": "sha256:9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336",
  "worker": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
}
```

`program_sha256` covers the UTF-8 bytes of the program exactly as received, including any whitespace. This example uses line feeds between lines and no trailing newline. `result_sha256` covers the result in [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON. The invocation ID and worker digest are illustrative.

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

- **Derived.** Server records the table and program digests and the worker's report of the run. The worker enforces containment. Server does not independently verify containment or whether the program answers the question.
- **Coverage.** The manifest supplies `rows_excluded`, `denied_columns` and `masked`. A missing count or redaction block gives `null` for the corresponding fields, meaning unknown. A cut-short table is refused.
- **Repeatable.** An authorized person can repeat a successful computation with the same table bytes, program, worker version and limits and compare `result_sha256`. A deadline, cancellation or service failure can still interrupt a run.
- **Not a governed figure.** Clients show a result as a computation over cited evidence. It cannot be used as a number in a [governed report](reporting.md#principles) or a [certified answer](learning.md#l5-certified-answers), where figures come from reviewed queries.

## Limits

The standard profile is the default. The large profile needs the streaming storage and load tests listed under [work units](#work-units). These limits apply alongside [Server limits](limits.md).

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
- **Attempts count, including failures.** Once the quota stage is complete they count against the per-tenant and per-credential [quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application). Until then, one credential may have one run in progress at a time.
- **Matrix evidence is small by default.** A Matrix query seals at most [500 rows and 1 MiB per query contract, and 10,000 rows and 8 MiB per source](../../matrix/src/munarium-matrix-types/src/assets.rs), whichever is smaller, unless an administrator raises them. Large tables need those settings raised too, or another system that seals them.
- **Large needs streaming.** Server passes a table on to the worker in parts and does not hold it in memory. The large profile is off by default. It stays closed until its own containment check, its load test and the accuracy evaluation have passed.

**Parquet.** Server stores Parquet evidence but does not decode it. Version 1 returns `evidence-not-computable`. A later version could decode it inside the worker, which would add a second complex parser to the sandbox and needs its own review.

## The sandbox

Run programs in a **separate, optional compute worker**, never inside Server. A deployment that does not use Code Mode does not install it.

| Layer | What it is | What it stops |
|---|---|---|
| Language | A QuickJS-family interpreter with unpredictable and code-building features removed | Use of time, randomness and code loading |
| WebAssembly | The interpreter compiled to WebAssembly and run in a new [Wasmtime](https://docs.wasmtime.dev/security.html) instance for every run | Interpreter memory bugs reaching the worker, and runaway work or memory |
| Process | A new process for every run, with a system-call allowlist and memory and time limits | A bug in Wasmtime reaching other runs |
| Container | A separate service with no database or storage credentials, no outbound network, a read-only file system and no Linux capabilities | A full escape reaching Munarium's data |

```mermaid
flowchart TD
    accTitle: Where each run executes
    accDescr: Server retains database and evidence store access. The worker authenticates Server with mutual TLS. Each run starts a new process with pipes and no file access. In that process a fresh WebAssembly instance runs the JavaScript interpreter without imports.
    A["Server · access checks and evidence store"] <-->|Mutual TLS| B["Worker · connection identity"]
    B <-->|Pipes| C["Fresh process · no credentials, files or network"]
    C --> D["WebAssembly · memory and fuel limits"]
    D --> E["Interpreter · no clock or randomness"]
    E --> F["One function over one sealed table"]
```

**What the worker does:**

- The service authenticates Server with mutual TLS. Its only credential is its connection identity. Each run gets a fresh child process with an empty environment and only pipes for communication. It cannot open a file or a connection. No file carries data between runs.
- The child verifies both digests, checks the header and counts all records before calling the guest. A mismatch with the declared row count stops the run.
- The WebAssembly module has no imports. It decodes rows from bytes placed in its memory before the call.
- The supervisor terminates and reaps the child even on disconnect. It discards late output and withholds the result if cleanup fails.

**Repeatability.** Compare runs on the same worker version, with the same input and limits. See [Wasmtime settings for deterministic runs](https://docs.wasmtime.dev/examples-deterministic-wasm-execution.html). Fuel bounds instruction count. A separate deadline limits elapsed time.

**Platform.** The [Server image](../../server/Dockerfile) uses musl, which Wasmtime lists in its [lowest support tier](https://docs.wasmtime.dev/stability-tiers.html). Build the worker as its own glibc Linux image. Wasmtime lists 64-bit x86 in its highest tier and 64-bit Arm one below. Offer the tool only on a qualified platform.

**What the trial must prove.** Per-run process limits must work in an ordinary Kubernetes pod without extra privileges. Where they do not, use the container's own memory limit and one run at a time. A stronger container runtime, such as gVisor, is an option for operators who want another layer.

## Who controls it

Both the installation and the tenant must allow Code Mode. These five controls apply to `describe` and `run`.

1. The operator enables `MUNARIUM_MCP` and configures the worker on the installation.
2. The tenant operator turns on `compute_evidence` on the [Tool sets page](core.md#mcp-tool-sets) or in the tool-set file. The switch starts off on installation and on the upgrade that introduces it. Later upgrades preserve the choice. Turning it off blocks the tool in every set for this tenant.
3. A tool set containing the tool is enabled, and the credential may enter that set.
4. The credential has three scopes: `mcp`, `evidence_read` and the new `evidence_code`. An upgrade never adds the new scope to an existing credential.
5. The caller may read this evidence.

```mermaid
flowchart TD
    accTitle: Five controls before a program runs
    accDescr: Both modes require an enabled installation, the tenant switch, access to an enabled set containing the tool, three scopes and read access to the evidence. The listing uses the first four controls.
    A(["An agent calls compute_evidence"]) --> B{"MCP enabled and worker configured?"}
    B -- Yes --> C{"Tenant switch on?"}
    C -- Yes --> D{"Operator and token: tool set enabled and open to this credential?"}
    D -- Yes --> E{"Token: has the scopes mcp, evidence_read and evidence_code?"}
    E -- Yes --> F{"Access rules: may this caller read the evidence?"}
    F -- Yes --> G(["Access checks passed"])
    B -- No --> X(["Refused"])
    C -- No --> X
    D -- No --> X
    E -- No --> X
    F -- No --> X
```

Listing checks controls 1 to 4. Only a call names the evidence needed for control 5. Server checks access again before release. Turning the tool off affects the next call and withholds a pending result if the release check sees the change. A configured worker can be unreachable. Its tool stays listed and a run returns `compute-unavailable`.

**Tool set.** The built-in `evidence` set starts disabled. It holds `get_evidence` and `compute_evidence` at `POST /mcp/evidence`. The `research` set on `POST /mcp` stays unchanged and cannot contain `compute_evidence`. Operators can add the tool to their own sets within the seven-tool limit.

**The exception.** The [tool-set design](core.md#design) excludes free-form query languages. The maintainer accepted a [specific exception](../../server/docs/design/code-mode-decision.md) for this tool, conditional on containment and the `derived` marking.

### What users and administrators should know

- **Compute needs read access.** A program can return the rows it reads, up to the output limit. Code Mode saves effort and context. It does not hide rows from the caller.
- **The model chooses the inputs.** In an ordinary MCP client the model supplies the evidence ID, hash and program. Server still enforces access, the hash and the sandbox. It cannot confirm that the user approved the call or that the right table was chosen. A trusted application can fix the evidence ID itself and let the model supply only the program.
- **Programs may contain sensitive text.** Treat a stored program like the evidence it reads.

## Implementing it in Server

The flow follows one `run`. A dotted line shows a failure or cancellation. After the invocation commits, every outcome goes through the completion step, including a decision to withhold the result.

```mermaid
flowchart TD
    accTitle: What Server does with a run call
    accDescr: Before admission, a failed check refuses the call directly. After the invocation commits, success, cancellation, refusal, failure and a withheld result all require a completion record. Only a recorded success can release data.
    S1["1 · Check the fields and sizes"] --> S2["2 · Check the controls and the quota"]
    S2 --> S3["3 · Commit the invocation record"]
    S3 --> S4["4 · Check access to the evidence, and its manifest"]
    S4 --> S5["5 · Reserve a worker slot"]
    S5 --> S6["6 · Read the table and send it with the program"]
    S6 --> S7["7 · Worker: verify the hash, parse and run once"]
    S7 --> S8["8 · Check the result's size and form"]
    S8 --> S9["9 · Recheck access, revocation, switch and evidence"]
    S9 --> S10["10 · Commit one completion for this outcome"]
    S10 --> OK{"Release authorized?"}
    OK -- Yes --> Y(["Return the derived result"])
    OK -- No --> N(["No result"])
    S1 -.-> R1["invalid-input"]
    S2 -.-> R2["mcp-tool-unavailable, scope-missing or a quota refusal"]
    S3 -.-> R3["mcp-audit-unavailable"]
    S4 -.-> R4["An evidence denial, evidence-not-computable or evidence-incomplete"]
    S5 -.-> R5["rate-limited, overloaded or compute-unavailable"]
    S6 -.-> R6["Read or transfer failure"]
    S7 -.-> R7["evidence-hash-mismatch, program-invalid, program-failed, program-limit or compute-timeout"]
    S8 -.-> R8["program-limit"]
    S9 -.-> R9["Result withheld"]
    S4 & S5 & S6 & S7 & S8 & S9 -.-> C["Cancelled"]
    R4 & R5 & R6 & R7 & R8 & R9 & C --> S10
    S10 -.-> R10["Result withheld, with mcp-audit-unavailable"]
```

The work in Server:

1. **Catalog and gate.** Add `compute_evidence` to the catalog and `compute_describe` and `compute_run` to the dedicated operations list. Check the fields and sizes before admission.
2. **Admit before reading.** Check the credential, the controls and the quota, then commit the `mcp_invocations` row. Any failure stops the request before evidence is read.
3. **Check the manifest.** Refuse tables that are too large, not CSV, cut short or have duplicate column names, before reading them.
4. **Send the table to the worker.** Reserve a worker slot, read the table with a byte limit and send it with the program. The worker uses the same strict row reader as UX11, so paging and computing always agree on what a row is.
5. **Check the result.** Check the size, canonical JSON and digests. Recheck the switch, credential, set and evidence. Code Mode looks up revocation at the call and before release regardless of `MUNARIUM_TOKEN_REVOCATION_CHECK`.
6. **Record, then reply.** Each committed run invocation requires a completion, including refusals, failures, cancellations and withheld results. Record available digests, worker version, resource use and outcome. Only a released result has a result digest. If the commit fails, withhold the result. A crash can leave an invocation without a completion.

**Stored programs.** If the program was sent and the evidence is still committed at completion, Server keeps the program text in a separate protected table. Version 1.7.0 exposes no way to read it. Purging the evidence deletes its programs unless a legal hold delays deletion. Audit records identify content by digest. Never log a program, row, result or credential.

**No operation key.** Every attempt is a new authorization. Server never retries a program on its own.

## Work units

Sizes are first estimates.

| Unit | Work | Size | Needs | Internal stage |
|---|---|---|---|---|
| CM1 | [Decision record](../../server/docs/design/code-mode-decision.md): free-form language exception, scope, tool set, result contract | S | None | 1.7.0 |
| CM2 | Worker trial: interpreter, limits at both profiles, repeatable results, isolation in Kubernetes | M | CM1 | 1.7.0 |
| CM3 | Compute worker: image, supervisor, private connection, chart | L | CM2 | 1.7.0 |
| CM4 | Independent containment review | M | CM3 | 1.7.0 |
| CM5 | `compute_evidence`: describe, run, checks, completion record and stored programs | M | CM3; [C1](core.md#work-units); UX11 | 1.7.0 |
| CM6 | On/off switch and `evidence` set | S | C1a, CM5 | 1.7.0 |
| CM7 | Agent accuracy evaluation and client qualification | M | CM5, CM6 | 1.7.0 |
| CM8 | Large profile | M | CM4, CM7; [SL3](limits.md#work-units) and its load test | 1.7.3 |

CM5 can be developed while the containment review runs. Release requires CM4, the second safety review and CM7 on the final image.

The [release plan](PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets) gives the build order. Tenant quotas follow the tool in the build order. Until then, one credential may have one run in progress at a time.

```mermaid
flowchart LR
    accTitle: Order of the Code Mode work units
    accDescr: The decision record comes first, then the worker trial and the compute worker. The containment review and the tool follow the worker. The tool also needs the paging fix and tool sets. The switch and the accuracy evaluation follow the tool. A release needs both the containment review and the evaluation. The large profile also needs streaming storage.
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
    CM4 --> CM8["CM8: large profile"]
    CM7 --> CM8
    SL3["SL3: streaming storage"] --> CM8
```

## Acceptance tests

- **Example.** The program above returns `{"east":1,"west":2}` with the digests in this document, on both MCP revisions.
- **Same rows everywhere.** Paging and computing agree on nulls, empty strings, blank values, line breaks inside quotes and columns that need escaping.
- **Limits.** Each profile passes at its row and byte limit with a realistic program, and refuses one unit above. Peak memory and time are recorded.
- **Repeatable.** The same sealed bytes, program, limits and worker version give the same `result_sha256` or deterministic `program-limit` across runs, replicas and restarts. Test deadlines, cancellation and infrastructure failures separately.
- **Containment.** Endless loops, deep recursion, memory growth, very large output and hostile regular expressions all end cleanly. No program reaches the network, the file system or another run's data.
- **Safe failure.** The result is withheld after a cancellation, a revoked credential, a hash mismatch, a lost completion record or a failed cleanup.
- **Coverage.** A cut-short table is refused. Excluded rows and masked columns appear with the result.
- **Controls.** Remove each control in turn. A missing control among the first four prevents listing and use. With only evidence access missing, the tool stays listed and both modes refuse the call. The six-tool `research` set is unchanged.
- **Agent accuracy.** Run 30 to 50 plain-language questions over sample tables through real clients, including questions the table cannot answer. Compare with agents that page through the same rows. Record correct answers, attempts, tokens, and wrong answers presented as right. Include small tables as well as large ones, and at least one question for each of the [uses the design already supports](#uses-the-design-already-supports).

A disclosure, an escape, an unrepeatable result, a missed revocation or a missing completion record blocks release. Run the [real-client qualification](../../server/docs/ops/mcp-client-qualification.md) on both revisions.

## Open decisions

1. **Interpreter.** The guest uses a QuickJS-family interpreter compiled to WebAssembly with no imports. The worker trial and containment review must verify the chosen build.
2. **Stored programs.** Purge follows the evidence, including its legal hold. See [D2](../../server/docs/design/code-mode-decision.md#from-the-roadmap).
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
