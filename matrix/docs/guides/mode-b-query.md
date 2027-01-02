# Mode B — verified query

Answer a question with a number the reader can check, by executing a
**pre-declared, reviewed** query and sealing its exact typed result as
evidence.

Nobody writes SQL at question time. That is the whole design: a model never
composes a statement, and the surface a caller reaches has no field that
becomes one.

A [query document](query-documents.md) runs one or more reviewed contracts for
a declared date and publishes their separately sealed results as a dated
Markdown document.

For DynamoDB, see the supported [PartiQL subset and limits](../adapters/dynamodb.md#mode-b-queries).

## Three shapes, one execution path

| Asset | What it is | When |
|---|---|---|
| `QueryContract` | One reviewed SQL statement per dialect, with typed parameters | The default. A question with a known shape. |
| `MetricView` | An overlay on a metric layer the SOURCE owns (Databricks, Cube, dbt) | The definitions live in the warehouse and Matrix must not copy them |
| `DataView` | A native single-fact-table aggregate — declared measures and dimensions, no joins | The question needs a grouping no contract offers |

All three execute through one handler: the intent's `kind` selects the path,
and the route segment only says which registry to look in.

## A contract

```yaml
spec:
  source: crm
  description: >-
    Open pipeline (stage is not Closed Won or Closed Lost), in USD, by region,
    as of a date. "Open" is defined here and nowhere else.
  parameters:
    as_of: { type: date, required: true }
  statementByDialect:
    postgres:
      inline: >-
        SELECT region, SUM(amount) AS pipeline_amount, COUNT(*) AS opportunity_count
        FROM opportunities
        WHERE stage <> 'Closed Won' AND updated_at <= :as_of
        GROUP BY region ORDER BY region
  reads:
    tables: [opportunities]
    columns: [region, amount, stage, updated_at]
  result:
    columns:
      region: { type: string, key: true }
      pipeline_amount: { type: decimal, scale: 2, unit: USD, additivity: additive }
      opportunity_count: { type: int64, additivity: additive }
    columnOrder: [region, pipeline_amount, opportunity_count]
    orderBy: [region]
    derivations:
      total_pipeline: { op: sum, over: pipeline_amount }
  policy:
    deniedColumns: [owner_email]
```

Four things worth noticing:

**`description` is where a word gets its meaning.** "Open" means what this
contract says, and an answer that quotes the number inherits that definition.

**`reads` is separate from `result`** because a statement reads SOURCE columns
and returns RESULT columns — this one reads `amount` and returns
`pipeline_amount`. Deriving the allowlist from `result` refused every aliased
aggregate until it was separated.

**`key: true` and `orderBy` are what make a result sealable at all.** A result
declaring neither key columns nor a total ordering has no stable identity, and
`result_not_identifiable` refuses it.

**`deniedColumns` is refused in every clause**, not just the projection — a
column you cannot return is also a column you cannot filter on.

The [Cosmos monthly orders contract](../../fixtures/assets/valid/contract.cosmos-monthly-orders.yaml)
shows a `cosmos` grouped statement pinned to one partition and a date range.
The [order cells contract](../../fixtures/assets/valid/contract.cosmos-order-cells.yaml)
shows a cross-partition projection with a total derived from the sealed cells.
The Cosmos adapter executes these reviewed statements under the selected class credential.

## Verified questions are the regression suite

```
mxctl verify open-pipeline-by-region     # exit 3 if any question failed
```

Verification reads the source fingerprint before and after the questions. If it
changes during the run, Matrix refuses the verification; otherwise the response
includes the observed fingerprint. A query contract with verified questions is
verified before its first execution and again when its source fingerprint
changes. Matrix reserves additional source budget for those questions before
running them. A failed latest verification refuses execution until a passing
verification is recorded or the fingerprint changes. A failed question means
the contract's declared expectation did not hold for that run.

`verify` answers 200 with per-question outcomes even when questions fail: a
failed question is a result, not a transport error. The exit code is what lets
CI tell a broken contract from a broken command.

## Semantic views verify differently, and it matters

A `MetricView` or `DataView` executes **only after a passing verification on
record**, and the definition's fingerprint is re-read **before every execute**.
A definition that moved since it was verified is refused
`metric_view_changed` — not because the answer would be wrong, but because
nobody can say whether it would be.

## How a class is chosen

A `DataSource` that uses `per_class_principals` declares authorization classes.
Each has an access level, compartments and its own credential. A caller does
not name a class. Matrix chooses one before it connects:

1. **Permitted classes.** A session may read under a class it dominates: its
   access level is at least the class's, and it holds every one of the class's
   compartments. A session that dominates no class is refused with
   `policy_denied`.
2. **The highest one.** Matrix reads under the permitted class with the highest
   access level, so a caller cleared for more does not get the narrower view.
3. **Exactly one.** If two or more permitted classes share that highest level,
   there is no single class to choose, and the request is refused with
   `class_selection_ambiguous`. Matrix does not connect to the source, execute,
   seal evidence or spend budget. The message names the tied classes and the
   level, and no data.

| Session | Classes the source declares | Outcome |
|---|---|---|
| level 2, `[east]` | `open` 0; `east` 2 `[east]`; `west` 2 `[west]` | Reads as `east`, the only level-2 class the session dominates. |
| level 2, `[east, west]` | The same | Refused: `east` and `west` tie at level 2. |
| level 3, `[east, west]` | `east` 1 `[east]`; `west` 1 `[west]`; `both` 3 `[east, west]` | Reads as `both`. A tie below the highest level does not matter. |
| level 0, no compartments | `east` 2 `[east]` | Refused with `policy_denied`. |

Verifying a contract, metric view or data view is an operator action. It runs
as the source's highest class and compares every class the source declares. A
tie at the highest level is refused the same way, and no verification is
recorded.

Explicit class selection is not available in this release. To avoid the
refusal, give the classes distinct access levels, or declare them on separate
DataSources. Sync jobs, reconcile jobs and
[query-document](query-documents.md) sections name their class exactly and are
not affected. Before 1.5.3, a tie was resolved by the order the classes were
declared in.

## What comes back

An `EvidenceBlock`: the rows, their `row_id`s, the manifest, and an
`evidence_id` sealed into munarium-server. An answer cites
`[evidence/<id>#r0003]`, and a reader resolves it.

**Two hashes, never conflated.** `logical_result_hash` over the canonical
encoding is the identity — the thing a replay must reproduce.
`artifact_hash` over the stored bytes is a different claim about a different
object.

Declared derivations recompute from the sealed cells, so a total in an answer
is checkable. A derivation over a **truncated** result is not a total, and is
refused as one.

### Raising the inline seal limit

1. **Upgrade Server first.** Keep Matrix at 1 MiB until every Server
   replica reports `evidence.seal_bytes` of 8,388,608 and
   `evidence.request_bytes` of 13,281,964 in `GET /v1/limits`.
   Allow the full encoded request through any proxy. An older replica
   may still refuse it.
2. Update Matrix. On every role that seals results, set
   `MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES` to a whole number of bytes
   from 1,048,576 to 8,388,608. Matrix checks the setting at startup.
   For example, set `4194304` for 4 MiB. Without the setting, the
   maximum stays at 1 MiB.
3. Review the source limits and the contract's `spec.limits.maxBytes`.
   Raise the query limit only where the source allows it. The default
   of 500 rows stays in effect unless the contract specifies another
   value. The deployment setting alone changes no contract.

The inline limit counts canonical CSV bytes before base64 encoding.
A result may fit the query and still exceed the seal limit. Matrix sends
one inline request and cannot seal more than 8 MiB. A local refusal gives
the size and setting. A Server refusal carries the Server's reason.
Neither size refusal returns a sealed result or triggers a retry. Reduce
the result or correct the limits before issuing a new query.

### Structured evidence from a Server runbook

Server sends a typed intent for a declared contract or view. Free-form turn
text stays in Server. Bind required parameters in the runbook's `dataViews`
entry. Keep parameter values as text so date and decimal precision survives
the JSON boundary.

```yaml
dataViews:
  - name: revenue-register
    contract: revenue_by_region@2
    parameters:
      as_of: { type: date, value: "2026-06-30" }
```

Server renders and validates citations using the sealed row IDs. A keyed row
can have ID `EMEA`. A position-based row can have ID `r0003`. Read the sealed
rows through Server's `GET /v1/evidence/{id}/rows` with the required access
level and compartments.

The 29 August 2026 local field run verified that a tenant mismatch returned
`policy_denied` and that a refusal on an optional layer still allowed the
document layer to answer. It also verified a `complete_table` round trip after
adding `spec.reads` to build the compile scope from source columns. The EMEA
row contained `2520000.50` USD and `3` opportunities, and the sealed rows
resolved through Server. These observations describe the historical run.
[Server field report at v1.4.0](https://github.com/iokaio/munarium/blob/25012c22087fbaa8ce29ddd68d2880d6e9499b1c/server/docs/guides/evidence-hierarchy.md#what-a-real-matrix-changed)

## The compiler refuses more than you expect

An allowlist walk over a parsed AST — not string filtering. It refuses
undeclared tables and columns, `SELECT *`, subqueries, non-deterministic
functions, and any non-`SELECT`. `:name` is rewritten so **no bound value ever
reaches the statement text**.

This is why a [planner's](../api/planner.md) generated SQL frequently will not
survive: a generative surface writes all of those. That is the design working.

## When it refuses

`not_covered`, `metric_not_covered`, `metric_view_changed`, `schema_drift`,
`budget_exceeded`, `result_too_large`, `result_truncated`,
`deadline_exceeded`, `policy_denied`, `class_selection_ambiguous` — see [errors.md](../errors.md), including
[which refusals spend budget](../errors.md#which-refusals-spend-budget).
