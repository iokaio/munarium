# Fictional query-document fixture

This fixture has an immutable account definition and append-only events. The
first capture includes one event worth 10 USD; the second adds an event worth
20 USD. The joined section reports the `west` region; the events section reads
only event IDs and amounts. Both joined tables have an `effective_on` field
and are bounded by the requested slice. The account and events are fictional.
The source reader cannot select `private_note`.

The PostgreSQL integration test runs these source and SQL files with unique
fixture IDs and dates relative to the test's UTC run date. It seals evidence
and uploads both dated documents to a Server **test double**. A separate local
run against Server 1.5.2 built and activated an index and retrieved both paths;
the end-to-end script below repeats that check. From the repository root, run
the complete T0 PostgreSQL tier with Docker Desktop running:

```powershell
./test.ps1 -Postgres
```

## Run the real-Server example

Use Windows with Docker Desktop in Linux-container mode, PowerShell 7, Git and
the Rust toolchain required by this checkout. Start Docker Desktop. Obtain a
clean Server 1.5.2 source checkout, then build its `server/` directory as a
local image. The [Server container instructions](https://github.com/iokaio/munarium/blob/v1.5.3/server/CONTAINER.md)
explain the source build; no image is pushed. For example, substitute the path
to that clean checkout:

```powershell
$serverCheckout = 'C:/path/to/clean/munarium'
docker build -t munarium-server:query-documents (Join-Path $serverCheckout 'server')
pwsh -NoProfile -File fixtures/query-documents/run-example.ps1 -ServerImage munarium-server:query-documents
```

Run the second command from the Matrix repository root. The script builds Matrix,
starts disposable PostgreSQL and Server containers on an isolated network,
starts a hidden Matrix worker process, applies the declarations, captures the
two slices with a source change between them, builds and approves the fixture
index, searches both documents and checks four distinct evidence IDs. It uses
public development credentials only on the local fixture. It removes the
containers, network and worker process on completion or failure. The sample
asserts Server reports version 1.5.2; the specified image must already exist or
be pullable. Its two dates must not be in the future. A successful run prints:

```text
Published reports/fictional-pipeline/fictional-pipeline/2026-09-30.md
Published reports/fictional-pipeline/fictional-pipeline/2026-10-31.md
Indexed 2026-09-30; two evidence records each have 1 row(s)
Indexed 2026-10-31; two evidence records each have 2 row(s)
```

This example was run locally with a built Server 1.5.2 image. To also run
Lens 1.5.2 CPU embedding and reranking, make the Lens image available and add
`-LensImage iokaio/munarium-lens:1.5.2` to the script command. The script starts
Lens on the private fixture network, probes it, builds and enrolls a semantic
index, and requires applied embedding and reranking receipts in the search
response. A successful Lens run also prints:

```text
Lens embedding and reranking were applied
```

The Lens variant was run locally with the CPU image. The unauthenticated Lens
setting is confined to this disposable network; use authenticated, protected
transport for service deployments.

To exercise the Python, Rust, .NET and Java client examples against the same
fixture, add `-ClientExamples`. Install the Python client dependencies,
.NET SDK 10 and JDK 21 or later first; the Rust toolchain is already needed by
the base example. The script builds the .NET client with node reuse and shared
compilation disabled and shuts down its build servers. It waits for each
example's requested slice to publish. A successful run prints:

```text
All four client examples published their requested slice
```

Both the client-only and combined `-ClientExamples -LensImage` variants ran
locally with Server 1.5.2. The Lens search checks run before the client examples.

## Manual commands

For a manual capture, use a fresh disposable T0 PostgreSQL database initialized
with all files in [../t0/sql](../t0/sql). Run Matrix on the host with a control
and sync role sharing its store, and configure a compatible Server as the seal
and bulk-ingest peer. The reader URL must point at that database. For the
standard T0 credentials and a loopback port chosen for the fixture, set
`MATRIX_QUERY_DOCUMENT_TEST_READER` in the Matrix worker's environment:

```text
postgres://matrix_reader:matrix-reader-dev@127.0.0.1:5434/matrix
```

The source declaration uses the environment variable by reference; adjust the
port in the URL to the port actually assigned to your disposable database.
Apply [source.yaml](source.yaml), both contracts and [document.yaml](document.yaml)
with `mxctl apply -f`. Set `MUNARIUM_MATRIX_URL` and `MUNARIUM_MATRIX_TOKEN`
for the control endpoint. Using `psql` as the fixture administrator, apply the
first SQL file and wait for publication before adding the second:

```sh
psql -v ON_ERROR_STOP=1 -f fixtures/query-documents/first-slice.sql
mxctl query-documents run fictional-pipeline --slice 2026-09-30
mxctl query-documents slices fictional-pipeline
# Wait for 2026-09-30 to report published: true.
psql -v ON_ERROR_STOP=1 -f fixtures/query-documents/second-slice.sql
mxctl query-documents run fictional-pipeline --slice 2026-10-31
mxctl query-documents slices fictional-pipeline
```

Set the standard `psql` connection variables for the disposable fixture
administrator before running these commands. The dates must not be in the
future. The fixture's historical assertion depends on retaining the immutable
account and all append-only event rows; it would not be valid if those rows
were overwritten or deleted.

Expected paths are
`reports/fictional-pipeline/fictional-pipeline/2026-09-30.md` and
`reports/fictional-pipeline/fictional-pipeline/2026-10-31.md`. Each has two
sections with their own evidence IDs. The first includes 10 but not 20; the
second includes both. Neither exposes `private_note`. Evidence IDs, hashes,
snapshots and capture times are supplied by each run and are not fixed fixture
values. The [shape](shape.yaml) and [runbook](runbook.yaml) bind a level-zero Server
collection to this fixture's exclusive prefix. With both documents uploaded,
set `$serverUrl` to the test Server URL and `$serverToken` to its fixture `rw`
token. In PowerShell, from the repository root:

```powershell
$headers = @{ Authorization = "Bearer $serverToken"; 'X-Munarium-Uid' = 'fixture-operator' }
Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/shapes" -Headers $headers -ContentType 'text/yaml' -InFile fixtures/query-documents/shape.yaml
Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runbooks" -Headers $headers -ContentType 'text/yaml' -InFile fixtures/query-documents/runbook.yaml
$run = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runbooks/query-document-fixture/runs" -Headers $headers
$status = Invoke-RestMethod -Uri "$serverUrl/v1/runs/$($run.run_id)" -Headers $headers
$status.steps
# Review the verification result; on this disposable fixture approve cutover.
$step = $status.steps | Where-Object { $_.state -eq 'awaiting_approval' } | Select-Object -First 1
Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runs/$($run.run_id)/steps/$($step.ordinal)/approve" -Headers $headers
$search = @{ query = 'fictional event amounts'; top_k = 20; filter = @{ collections = @('query-document-fixture') } } | ConvertTo-Json -Depth 5
$hits = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/search" -Headers $headers -ContentType 'application/json' -Body $search
$hits.hits | Select-Object source_path, text
```

The run's `resolveSources` step should report two sources; `buildIndex`,
`verify` and approved `cutover` should complete. Search should include both
paths. Each section's `Evidence: ev-...` identifies its sealed result. For each
ID visible in a hit, inspect its rows using the same headers:

```powershell
Invoke-RestMethod -Uri "$serverUrl/v1/evidence/$evidenceId/rows" -Headers $headers
```

The observed local Server 1.5.2 run returned both paths and resolved four
section evidence IDs: one row in each first-slice section and two rows in each
second-slice section. It used a locally built Server image, a host-built Matrix
and disposable PostgreSQL. A separate script run also used Lens 1.5.2 CPU.
See the [query-document guide](../../docs/guides/query-documents.md).
