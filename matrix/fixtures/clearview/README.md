# Fictional ClearView producer fixtures

The two landing YAML files are **direct worker test inputs**. Their
`credentialRef` values name the isolated fixture readers. The Matrix
service can register these assets, but its landing adapter cannot switch
to a class-specific principal. A sync request for either source returns
HTTP 403 with `policy_delegation_unavailable` before it queues a job.
Earlier versions could queue the job and report the refusal later.
Keep the class declarations and separate mounts. Use the worker checks
below to exercise the exports.

| Mode | Inputs | What the evaluation can exercise |
| --- | --- | --- |
| A | [Landing source assets](landing), each with its own manifest, CSV and principal reference | Materialize `public-v1`, retry from the starting checkpoint, then apply `public-v2` using the returned checkpoint. The restricted source has a separate export and class. |
| B | [Query contract](mode-b-contract.yaml) and the [T0 PostgreSQL fixture](../t0/sql/02-crm-fixture.sql) | Read ordered, keyed amounts under the RLS-restricted fixture reader. Repeat with `max_rows=1` to obtain distinctly identified truncated evidence. Report total coverage as unavailable for that limited response. |
| C | [Shadow mapping](mode-c-mapping.yaml), [scoped authoritative mapping](mode-c-authoritative-mapping.yaml), [initial ledger facts](mode-c-ledger-seed.json) and the `public-v2` export | Seed accepted facts from the initial ledger and observe the new export. Compare in shadow, apply the second mapping, record a promotion decision and roll back by superseding the accepted connector claim. |

Use a disposable fixture tenant and restrict each export to its own filesystem
principal or mount. The credential references in the YAML are logical fixture
names. The producer-side columns in the CSV are input to Matrix. Only the
published projection belongs in the Mode A destination.

For the direct worker, use the export directory containing both
`manifest.json` and `rows.csv`. Use [public-v1](landing/public-v1) with
`public.source.yaml`, then use [public-v2](landing/public-v2) with the same
source and its saved checkpoint. Use [restricted-v1](landing/restricted-v1)
with `restricted.source.yaml` in a process with its own filesystem root.
Keep evaluation answer keys outside any directory the system being graded
mounts, uploads or searches.

## Reproducing the producer checks

From the Matrix root, run the filesystem and PostgreSQL checks on the tracked
fixtures. The PostgreSQL runner provisions the T0 source.

```powershell
$env:CARGO_BUILD_JOBS = '2'
cargo test -p munarium-matrix-conformance --lib landing::
./test.ps1 -Postgres
```

For the real-peer worker check, start a fresh Server with a PostgreSQL
source store and two independent fixture tenants. Set
`MUNARIUM_MATRIX_LIVE_SERVER_URL`, `MUNARIUM_MATRIX_LIVE_SERVER_TOKEN`,
`MUNARIUM_MATRIX_LIVE_TENANT` and `MUNARIUM_MATRIX_LIVE_OTHER_TENANT_TOKEN`.
Use a fresh test tenant for each invocation so the initial upload starts
with an empty destination.

```powershell
cargo test -p munarium-matrix-workers --test live_landing -- --ignored
```

[Recorded scenario results](../../conformance/results/cvu70001.json)
