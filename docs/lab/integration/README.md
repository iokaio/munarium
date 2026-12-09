# Matrix, Server and Lens integration pilot

This lab materializes fictional PostgreSQL rows and documents authored in a
synced folder, builds a hash index, then measures Lens CPU retrieval against
the same evidence key. It exercises Matrix's folder source and JSONL
landing path with Server 1.6.0 on a disposable local stack. It is a
small pilot, not a benchmark.
The [recorded run](RECORDED-RUN.md) predates the 1.6.0 pins. It also summarizes
a separate Server–Lens CPU and CUDA pilot with 12 authored questions. The
landing run used ten questions.

Matrix 1.5.2 adds the native local-folder document source. Use the procedure
below to index a OneDrive-synced folder through a read-only mount. The recorded
run used a locally built development image; its results predate the release. The
numbered procedure following it exercises JSONL landing records.

The native source reads files from disk; it is not the unregistered Microsoft
Graph OneDrive connector. Matrix's 1.5.1 S3 and Azure document sources do not
accept MinIO or Azurite endpoints. The older numbered procedure instead uses
JSONL landing records. Keep the answer key outside every mount and export.

```mermaid
flowchart LR
    D[(Source PostgreSQL)] --> M[Matrix]
    F[Synced document folder] -->|Read-only mount| M
    F -. Landing path .-> E[JSONL landing export]
    E -.-> M
    M --> S[Server]
    S --> P[(Server PostgreSQL)]
    M --> MP[(Matrix PostgreSQL)]
    S --> L[Lens CPU]
    G[Grader and answer key] --> S
```

```mermaid
flowchart LR
    D[Source rows] --> M[Matrix Mode A]
    F[Folder files] -->|Native document source| M
    F -. Landing path .-> X[Versioned JSONL export] -.-> M
    M --> U[Server source uploads]
    U --> I[Hash or semantic index]
    Q[Question] --> I
    I --> R[Ranked evidence and citations]
    L[Lens embeddings and reranking] --> I
    R --> G[External evidence grade]
    H[Server ledger and sequence pins] -. separate history .-> R
```

```mermaid
sequenceDiagram
    participant O as Operator
    participant M as Matrix
    participant S as Server sources and indexes
    participant L as Server ledger
    O->>M: Sync initial snapshot
    M->>S: Upload source paths
    O->>S: Build and activate old index
    O->>M: Change rows and publish next snapshot
    M->>S: Update paths and upload CDC tombstone
    O->>S: Build and activate new index
    O->>S: Search pinned old index
    S-->>O: Earlier chunk text and source hash
    O->>L: Write and correct a separate fact
    O->>L: Read at earlier sequence
    L-->>O: Earlier fact at that sequence
    Note over S,L: Index history and ledger sequence history are separate
```

## Prerequisites

- Docker Desktop in Linux-container mode, Compose with volume subpath support, and Python 3.11 or later.
  Allow at least 20 GB free for images, build cache and disposable data. The
  lab uses CPU Lens; a GPU is optional and is not used by this Compose file.
- The published Server 1.6.0, Matrix 1.6.0 and Lens 1.6.0 CPU images, pinned
  by digest in [compose.yaml](compose.yaml). To use a local Server build,
  set `LAB_SERVER_IMAGE` to its image tag.
  Build only from a clean context that contains no private local files.
- PowerShell 7 on Windows for the commands below. Docker must be permitted to read the
  selected document and export folders. Use a fresh folder containing only
  the fictional files in [corpus](corpus/).

<a id="native-local-folder-source-in-matrix-152"></a>

## Native local-folder source in Matrix 1.6.0

Use this path for a OneDrive-synced folder or another local folder. The Matrix
[folder-source guide](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/docs/adapters/local-folder.md)
describes confinement, offline availability, polling and the absence of
per-file ACL mapping. Make synced files available offline. The mounted folder
must contain only the fictional corpus and must not contain the answer key.
Copy `.env.example` to `.env` and fill it with fresh test-only values as
described in step 1 below. Set `LAB_DOCS_HOST_DIR` to the absolute path of a new
fictional folder. The base stack pins the published Matrix 1.6.0 image; the
overlay adds the read-only folder mount beneath `MUNARIUM_MATRIX_FOLDER_ROOT`
without changing the image. Start with the overlay when using the folder source.

```powershell
# From docs/lab/integration, after filling .env with disposable values:
$cfg = @{}
Get-Content .env | ForEach-Object { $p = $_ -split '=', 2; if ($p.Count -eq 2) { $cfg[$p[0]] = $p[1] } }
$docs = $cfg.LAB_DOCS_HOST_DIR
New-Item -ItemType Directory -Path $docs
Copy-Item -Path corpus/* -Destination $docs
# Set LAB_EXPORT_HOST_DIR to a separate empty directory for the base Compose
# configuration; it is not the folder source or an answer-key mount.
New-Item -ItemType Directory -Path $cfg.LAB_EXPORT_HOST_DIR -Force | Out-Null
$env:LAB_DOCS_HOST_DIR = $docs
docker compose -p lens3-lab -f compose.yaml -f folder-compose.yaml config --quiet
docker compose -p lens3-lab -f compose.yaml -f folder-compose.yaml up -d
# Set $matrix and $server from the loopback ports, and $mxrw, $srw and $smgmt
# as shown in step 2 below. $mxmgmt uses LAB_MATRIX_MGMT.
$mxmgmt = @{Authorization = 'Bearer ' + $cfg.LAB_MATRIX_MGMT}
Invoke-RestMethod "$matrix/v1/assets" -Method Post -Headers $mxrw -ContentType text/yaml -InFile folder.source.yaml
Invoke-RestMethod "$matrix/v1/document-sources/folder-demo/sync" -Method Post -Headers $mxrw
```

Wait for the job to finish, then read item status with `$mxmgmt`, for example
`GET $matrix/v1/document-sources/folder-demo/status?itemId=01-returns.md`.
Record its `serverPath` and `provenance.sourceVersion`. The folder's SHA-256
version and source provenance are recorded by Matrix; Server bulk ingest does
not persist those free-form provenance fields. Apply the Server assets and
build the first index. The isolated fixture reuses its Server `rw` token for the
folder upload; it does not demonstrate a dedicated least-privilege ingest
identity. Provision one for a real deployment as the Matrix guide directs.

```powershell
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/shape.yaml
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/provider-ollama.yaml
Invoke-RestMethod "$server/v1/runbooks" -Method Post -Headers $srw -ContentType text/yaml -InFile folder-runbook.yaml
docker compose -p lens3-lab exec -T server /mmctl run integration-folder --watch
```

Inspect the build and verify results, and approve its cutover as in step 2.
Save the active index ID and the item's Server path before editing.

Edit `01-returns.md` from 45 to 60 calendar days, add a fictional Markdown
document and remove a different fictional file. Use a new file name for the
addition. Request another folder sync and wait for completion; compare item
status versions and Server source hashes. Build and approve the new folder
index. Run [history.py](history.py) with the recorded old index, `integration-folder`,
the Server path from Matrix status, `--query 'return days'`,
`--old-text '45 calendar days'` and `--new-text '60 calendar days'`; set
`LAB_SERVER_MGMT` and `LAB_SERVER_RW` in the process environment as in step 3.
Search the edited and added paths in the active hash index. Then follow step 5
with `$names = @('integration-folder')` and search again after Lens enrollment.
Inspect the returned paths, hashes and stage receipts.

Only a completed enumeration can infer an omitted file. For the negative
control, apply a new version of the source with a broader include pattern and
complete one baseline scan before testing. The original `**/*.md` pattern does
not select a `.partial` suffix.

```powershell
$control = (Get-Content folder.source.yaml -Raw).Replace('name: folder-demo, version: 1', 'name: folder-demo, version: 2').Replace('"**/*.md"', '"**/*"')
Invoke-RestMethod "$matrix/v1/assets" -Method Post -Headers $mxrw -ContentType text/yaml -Body $control
Invoke-RestMethod "$matrix/v1/document-sources/folder-demo/sync" -Method Post -Headers $mxrw
# Wait for the baseline scan to complete before proceeding.
```

Place a fictional `pending.md.partial` in the folder, temporarily move a
separate fictional test file out of the folder, and sync. Confirm the partial
file is reported as a temporary skip and the missing item's deletion denial is
not created. Move the marker out and sync again; inspect
`GET /v1/document-denials` with `$mxmgmt` for the `deleted` event after the
completed scan, then restore the test file. Matrix does not automatically
delete or deny the Server copy.
On this disposable rig, inspect the event and apply `POST /v1/source-retention`
with `$smgmt`, `{"path":"<event serverPath>","action":"deny"}`. Verify the
source returns 410, then acknowledge the Matrix denial. Denial is permanent for
that Server path and may require an index rebuild. Never apply it to an unrelated
source. In the combined-candidate run, a real host deletion queued the denial.
After denial, searches against the existing folder collection returned 410 and
a prefix-bound rebuild returned 500. In Server 1.6.0, a prefix-bound rebuild
skips denied sources and search resumes on the new index version. See the
[recorded finding](RECORDED-RUN.md) and the [1.5.3 upgrade notes](../../../server/docs/guides/server-1.5.md#server-153).

The old index demonstrates retained chunk text and source hash, not historical
raw source bytes; inactive chunks remain available only until retired. The
separate ledger `as_of_seq` test is unchanged. Query-document and NoSQL
observations are recorded separately in
[RECORDED-RUN.md](RECORDED-RUN.md).

## JSONL landing pilot

## 1. Create a private configuration and publish the first snapshot

From this directory, copy `.env.example` to `.env` and set `LAB_EXPORT_HOST_DIR`
to the absolute path of the
`exports` directory. Fill each remaining value with a different long random
alphanumeric test-only value. The signing secret must be at least 32 bytes.
Use no production credentials. `.env` and `exports/` are ignored by Git.
The example file contains no usable secrets. Inspect the image label and record
its ID and source revision before running.

```powershell
cd docs/lab/integration
Copy-Item .env.example .env
# Edit .env privately. Choose a new local or OneDrive-synced folder below.
$docs = '<absolute path to a new empty folder>'
New-Item -ItemType Directory -Path $docs
Copy-Item -Path corpus/* -Destination $docs
python export.py $docs exports synced-v1 --activate
docker compose -p lens3-lab config --quiet
docker compose -p lens3-lab up -d
```

`export.py` rejects a nonempty snapshot name already in use, symlinks and
non-text entries. Its immutable snapshot contains a manifest and a checksum;
`exports/manifest.json` is the stable pointer used by Matrix. The Server and
Matrix host ports are assigned by Docker on loopback. Find them with
`docker compose -p lens3-lab port server 8080` and
`docker compose -p lens3-lab port matrix 8180`. Wait for Server `/readyz`
and for all three PostgreSQL services to become healthy.

## 2. Apply sources and sync

Load the private environment into the current PowerShell process without
printing it, then set the two URLs from the port commands above. Import the generated CA for PowerShell and Python HTTPS calls:

```powershell
$cfg = @{}
Get-Content .env | ForEach-Object { $p = $_ -split '=', 2; if ($p.Count -eq 2) { $cfg[$p[0]] = $p[1] } }
New-Item -ItemType Directory -Path munarium-tls -Force | Out-Null
docker compose -p lens3-lab cp tls-init:/home/nonroot/set/ca.crt munarium-tls/ca.crt
$labCa = Import-Certificate -FilePath (Resolve-Path munarium-tls/ca.crt) -CertStoreLocation Cert:\CurrentUser\Root
$matrix = 'https://127.0.0.1:<matrix-port>'
$server = 'https://127.0.0.1:<server-port>'
$mxrw = @{Authorization = 'Bearer ' + $cfg.LAB_MATRIX_RW}
$srw = @{Authorization = 'Bearer ' + $cfg.LAB_SERVER_RW; 'X-Munarium-Uid' = 'lab-operator'}
$smgmt = @{Authorization = 'Bearer ' + $cfg.LAB_SERVER_MGMT; 'X-Munarium-Uid' = 'lab-operator'}
foreach ($f in @('tickets.source.yaml','documents.source.yaml')) {
  Invoke-RestMethod "$matrix/v1/assets" -Method Post -Headers $mxrw -ContentType text/yaml -InFile $f
}
foreach ($s in @('tickets','policies')) {
  Invoke-RestMethod "$matrix/v1/datasources/$s/introspect" -Method Post -Headers $mxrw
  Invoke-RestMethod "$matrix/v1/datasources/$s/sync" -Method Post -Headers $mxrw
}
```

The landing source uses source-native access because its file adapter cannot
bind a class-specific credential. Introspection must report a passing posture.
Sync only queues jobs. Inspect Matrix's `sync_jobs` and `sync_runs` in its
disposable database and wait for both jobs to finish; the initial counts should
be 8 tickets and 12 policies:

```powershell
docker compose -p lens3-lab exec -T matrix-db psql -U lab -d matrix -c 'SELECT source_name,state,records_read,documents_uploaded,refusal_json FROM matrix.sync_runs ORDER BY started_at;'
```

The source reader has `SELECT` and `REPLICATION`, no DML or table ownership.
Its publication row filter mirrors its row-security policy because logical
decoding bypasses RLS. A deletion is rendered as a tombstone at the row path,
not an absence. Refer to the [Matrix Mode A guide](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/docs/guides/mode-a-materialize.md)
and [PostgreSQL adapter](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/docs/adapters/build-matrix.md#postgres).

Build and approve the initial hash indexes **before** changing the source. The
run stops at each cutover; inspect the build and verify results and use the
printed run ID and each awaiting ordinal in `docker compose -p lens3-lab exec
-T server /mmctl approve <run-id> <ordinal>`. Confirm the run reaches `done`.

```powershell
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/shape.yaml
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/provider-ollama.yaml
docker compose -p lens3-lab exec -T server /mmctl runbook validate -f /lab/runbook.yaml
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/runbook.yaml
docker compose -p lens3-lab exec -T server /mmctl run integration-lab --watch
# After approving both cutovers, record the active ticket index:
$oldIndex = (docker compose -p lens3-lab exec -T server-db psql -U lab -d lab -Atc "SELECT i.id FROM index_versions i JOIN collections c ON c.tenant_id=i.tenant_id AND c.id=i.collection_id WHERE c.tenant_id='lens3fresh' AND c.name='integration-records' AND i.active;").Trim()
if (-not $oldIndex) { throw 'No active ticket index' }
```

## 3. Change and resync

Capture the initial source IDs, hashes and any evidence needed for comparison.
Change the fictional source and folder, then publish a second immutable snapshot:

```powershell
docker compose -p lens3-lab exec -T source-db psql -v ON_ERROR_STOP=1 -U lab -d source -c "INSERT INTO support_tickets VALUES (209,1,'Refund status','Confirmed the refund was issued.'); UPDATE support_tickets SET resolution='Sent an amended invoice.' WHERE id=201; DELETE FROM support_tickets WHERE id=208;"
$file = Join-Path $docs '01-returns.md'
$text = Get-Content -LiteralPath $file -Raw
if (-not $text.Contains('45 calendar days')) { throw 'Unexpected starting document' }
[IO.File]::WriteAllText($file, $text.Replace('45 calendar days','60 calendar days'), [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText((Join-Path $docs '13-refunds.md'), "# Refund status`n`nBilling confirms completed refunds to the customer.`n", [Text.UTF8Encoding]::new($false))
python export.py $docs exports synced-v2 --activate
foreach ($s in @('tickets','policies')) {
  Invoke-RestMethod "$matrix/v1/datasources/$s/sync" -Method Post -Headers $mxrw
}
```

Wait for completion and inspect the run records. The recorded run processed
three CDC changes and uploaded two changed/new landing records, skipping 11
unchanged records. Inspect Server's source paths and current bytes, including
the tombstone. Re-run `integration-lab`, inspect and approve the new index
cutovers as in step 2. Then compare a search pinned to `$oldIndex` with the
active search:

```powershell
docker compose -p lens3-lab exec -T server /mmctl run integration-lab --watch
# Inspect and approve both printed cutovers before continuing.
$env:LAB_SERVER_MGMT = $cfg.LAB_SERVER_MGMT
$env:LAB_SERVER_RW = $cfg.LAB_SERVER_RW
python history.py --base-url $server --collection integration-records --old-index $oldIndex --source-path tickets/support_tickets/201.md --query invoice --old-text 'Sent a duplicate invoice.' --new-text 'Sent an amended invoice.'
docker compose -p lens3-lab exec -T server-db psql -U lab -d lab -c "SELECT convert_from(bytes,'UTF8') FROM source_blobs WHERE tenant_id='lens3fresh' AND blob_name='lens3fresh/tickets/support_tickets/201.md';"
Remove-Item Env:LAB_SERVER_RW
```

The pinned search must return the old chunk text and hash; the active search
must return the new text and hash. `GET /v1/sources/{id}` returns current
metadata, not bytes; the last command reads the current bytes directly from
this disposable PostgreSQL source store. Raw source bytes at the same path are
current-only. Index history lasts only while the older index's chunks remain
retained: `retireOld` removes chunks of inactive versions beyond its configured
retention count. Preserve the needed versions when setting that count. Ledger
`as_of_seq` below is a separate mechanism.

## 4. Build and grade hash retrieval

The current hash indexes were built and approved in step 3. The Ollama
provider is only a runbook declaration; no completion is requested.

```powershell
$env:LAB_SERVER_MGMT = $cfg.LAB_SERVER_MGMT
python grade.py --base-url $server --out results-hash.json
```

The grader opens a fresh session per question, measures session plus turn, and
checks whether the expected source path appears in the top six. Exit 1 means at
least one case failed. It reports evidence, not answer correctness; no text
completion model is used. Results can contain corpus text or identifiers and
are ignored by Git. The nearest-rank p50 and p95 over ten cases are descriptive
only. The key assumes the changes in step 3 have been applied.

## 5. Probe, bind, shadow, enroll and compare Lens

Follow [the Server Lens guide](../../../server/docs/guides/lens.md) and its
[inference endpoint procedure](../../../server/docs/guides/inference-endpoints.md)
for the exact request bodies and current revisions. Apply [lens.yaml](lens.yaml)
with `POST /v1/providers` using `$srw`, and probe `/v1/providers/lens/inference-probe`
using `$smgmt`. It must pass discovery, embedding and reranking at 768
dimensions. The isolated local Lens container uses the explicit unauthenticated
development override; use authenticated private transport outside this lab.
Provider application requires the `rw` token. Both `$srw` and `$smgmt` include
`X-Munarium-Uid`, which the enrollment and other mutation requests require.

Bind both `integration-records` and `integration-policies` with the CPU model
names in `lens.yaml`, no instructions, and both shadow switches enabled. Queue
one semantic build per collection with the `rw` token. Wait for `succeeded`
and complete vector coverage. Run the grader in shadow and inspect the shadow
receipts before deciding whether to enroll. The recorded run observed overloaded
and timed-out shadow reranks; those are failures, not successful comparisons.
Enrollment is an explicit operator action. Use the current binding revision,
enroll each collection, verify its active and prior index and stage receipts,
then run `python grade.py --base-url $server --out results-lens.json`. Compare
the rank and elapsed time fields with the hash results. A 10-case sample is not
enough to estimate production latency or retrieval quality.

The following commands implement that sequence. Read each response and stop on
any refusal. The IDs returned by binding, the job states and binding revisions
are per run; do not substitute IDs from the recorded pilot.

```powershell
Invoke-RestMethod "$server/v1/providers" -Method Post -Headers $srw -ContentType text/yaml -InFile lens.yaml
Invoke-RestMethod "$server/v1/providers/lens/inference-probe" -Method Post -Headers $smgmt
$names = @('integration-records', 'integration-policies')
$binding = @{expected_revision=0; provider_config='lens'; embedding=@{model='gte-modernbert-base-int8'}; rerank=@{model='gte-reranker-modernbert-base-int8'; max_candidates=20}; shadow=@{semantic_index=$true; rerank=$true}; timeout_ms=5000} | ConvertTo-Json -Depth 6
$jobs = @()
foreach ($name in $names) {
  $state = Invoke-RestMethod "$server/v1/collections/$name/inference" -Method Put -Headers $smgmt -ContentType application/json -Body $binding
  $body = @{kind='semantic'; collection_id=$state.collection_id} | ConvertTo-Json
  $jobs += (Invoke-RestMethod "$server/v1/index-build-jobs" -Method Post -Headers $srw -ContentType application/json -Body $body).job_id
}
foreach ($job in $jobs) { Invoke-RestMethod "$server/v1/index-build-jobs/$job" -Headers $srw }
# Poll the preceding line until both jobs succeed and report complete coverage.
python grade.py --base-url $server --pause 1 --out results-shadow.json
docker compose -p lens3-lab exec -T server-db psql -U lab -d lab -c "SELECT kind,outcome,reason,count(*) FROM inference_shadow_comparisons GROUP BY kind,outcome,reason;"
```

After reviewing the comparison, optionally switch off shadow and increase the
timeout as in the recorded run. This changes the binding revision, so reread it
before each update and before enrollment:

```powershell
foreach ($name in $names) {
  $state = Invoke-RestMethod "$server/v1/collections/$name/inference" -Headers $smgmt
  $body = @{expected_revision=$state.revision; provider_config='lens'; embedding=@{model='gte-modernbert-base-int8'}; rerank=@{model='gte-reranker-modernbert-base-int8'; max_candidates=20}; shadow=@{semantic_index=$false; rerank=$false}; timeout_ms=30000} | ConvertTo-Json -Depth 6
  Invoke-RestMethod "$server/v1/collections/$name/inference" -Method Put -Headers $smgmt -ContentType application/json -Body $body
  $state = Invoke-RestMethod "$server/v1/collections/$name/inference" -Headers $smgmt
  $body = @{expected_revision=$state.revision} | ConvertTo-Json
  Invoke-RestMethod "$server/v1/collections/$name/inference/enroll" -Method Post -Headers $smgmt -ContentType application/json -Body $body
  Invoke-RestMethod "$server/v1/collections/$name/inference" -Headers $smgmt
}
python grade.py --base-url $server --pause 1 --out results-lens.json
```

## Query-result documents across two slices

Matrix 1.6.0 can render reviewed query results as dated documents, with a
separate sealed evidence ID for each section. Follow the
[query-document guide](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/docs/guides/query-documents.md)
and the [PostgreSQL fixture walkthrough](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/fixtures/query-documents/README.md).
The fixture has an append-only event history and a joined account table. Run
its first capture, add the second event, and capture the later slice. Build and
approve the Server index, then search for `fictional event amounts`. Both
paths should appear; resolve each section's evidence ID using
`GET /v1/evidence/{id}/rows`. The first sections have one row each and the
second sections have two. A changed republish of an already published slice is
refused. Use the Lens procedure above to repeat the search after semantic
index enrollment, and roll back afterward.

For a past slice, declare `effectiveTimeFields` for every source table and
bound each table reference directly against a slice-bound date. Statements
must follow the guide's allowlisted grammar and contain no comments. Matrix
permits only its documented leading DynamoDB scan annotation, which it removes
before execution. A history declaration alone does not establish that source
rows were retained or that the query reconstructs a past state.

For capture-now NoSQL results, follow the
[DynamoDB fixture walkthrough](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/fixtures/dynamodb-query-document/README.md).
It seeds two fictional balances, captures, changes one balance and captures
again under a second document name. Check both paths, their distinct evidence
IDs and the before/after rows. Backfill without declared history must be
refused. A date predicate over current items is not a historical snapshot, and
DynamoDB scans do not guarantee a point-in-time snapshot across pages.

The walkthroughs run their own disposable stacks and build Matrix from source;
they are separate from the Compose stack in this directory. Their documented
Rust and Docker prerequisites apply. The candidate run used the actual Matrix
service image and put the pinned DynamoDB Local and Cosmos Linux emulator
containers in its network namespace, allowing their supported loopback endpoints
to be reached without publishing emulator ports. The
[Cosmos fixture](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/fixtures/cosmos-query/README.md)
explains its capture semantics. See [RECORDED-RUN.md](RECORDED-RUN.md) for the
scope and limitations of the observed run.

## 6. Governance and rollback

Apply [governance.yaml](governance.yaml), run `integration-governance`, inspect
and approve its cutover. Its collection requires level 1 **and** the `support`
compartment. Mint scoped capabilities with the `mgmt` token and try a level-0
caller, a level-1 caller without the compartment and a level-1 caller with it;
the first two must be refused and the last must retrieve authorized evidence.
Use `LAB_OTHER_TENANT_RW` to verify the other tenant cannot read this tenant's
source or collection. Query `/v1/reports/audit?uid=grader-q01` with `mgmt` to
check the per-user turn record. Inspect returned source paths and provenance
envelopes; a path points to a materialized record, not a Graph item.

```powershell
docker compose -p lens3-lab exec -T server /mmctl apply -f /lab/governance.yaml
docker compose -p lens3-lab exec -T server /mmctl run integration-governance --watch
# Inspect and approve the printed cutover ordinal as in step 4.
$env:LAB_OTHER_TENANT_RW = $cfg.LAB_OTHER_TENANT_RW
python governance.py --base-url $server
Remove-Item Env:LAB_OTHER_TENANT_RW
```

For a separate ledger example, run `python ../example/lab.py ledger --base-url
$server --rw-token <rw-token> --key ../example/answer-key.json` and inspect the
head and `as_of_seq=1` results. The supplied CLI takes a token argument; protect
your local process list and shell history. This does not establish source-file
history for the Matrix uploads.

Roll each enrolled collection back using the current revision and the rollback
endpoint in the inference guide. Confirm the active IDs match the prior hash
indexes and rerun the grader. Remove `$env:LAB_SERVER_MGMT` from the shell.

```powershell
foreach ($name in $names) {
  $state = Invoke-RestMethod "$server/v1/collections/$name/inference" -Headers $smgmt
  $body = @{expected_revision=$state.revision} | ConvertTo-Json
  Invoke-RestMethod "$server/v1/collections/$name/inference/rollback" -Method Post -Headers $smgmt -ContentType application/json -Body $body
}
python grade.py --base-url $server --out results-rollback.json
Remove-Item Env:LAB_SERVER_MGMT
```

## Troubleshooting and cleanup

- `cdc_publication_bypasses_row_policy`: the publication must explicitly mirror
  the source policy; do not remove the policy or weaken the posture check.
- `schema_drift` on a new landing snapshot: keep the manifest **path** stable;
  the snapshot ID and data filename change while the declared columns stay fixed.
- A sync acceptance is not a completed job; inspect its terminal state and
  refusal. Lens readiness alone is not a Server inference probe.
- If a test or prerequisite fails, record it as failed or unrun. Do not treat
  a partial grade, a shadow timeout or an unexecuted historical read as a pass.

Remove this run's CA from the Windows trust store with
`Remove-Item "Cert:\CurrentUser\Root\$($labCa.Thumbprint)"`,
then delete the copied `munarium-tls/ca.crt`.

When finished, remove only this project's containers, network and volumes:
`docker compose -p lens3-lab down --volumes`. Delete only the folder you created
for this run after verifying its absolute path. Keep or securely remove the
ignored `.env`, exports and results according to your local data policy.
