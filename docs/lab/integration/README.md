# Matrix, Server and Lens integration pilot

This lab materializes fictional PostgreSQL rows and documents authored in a
synced folder, builds a hash index, then measures Lens CPU retrieval against
the same evidence key. It exercises Matrix 1.5.2's folder source and the earlier
Matrix 1.5.1 landing path with Server 1.5.2 on a disposable local stack. It is a
small pilot, not a benchmark.
See [the recorded run](RECORDED-RUN.md) for results and unresolved limitations.
It also summarizes a separate authored Server–Lens CPU and CUDA pilot; its
12 questions and results are distinct from this lab's ten-question landing run.

Matrix 1.5.2 adds the native local-folder document source. Use the procedure
below to index a OneDrive-synced folder through a read-only mount. The recorded
run used a locally built development image; publication is not implied. The
numbered procedure following it retains the earlier Matrix 1.5.1 landing pilot.

The native source reads files from disk; it is not the unregistered Microsoft
Graph OneDrive connector. Matrix's 1.5.1 S3 and Azure document sources do not
accept MinIO or Azurite endpoints. The older numbered procedure instead uses
JSONL landing records. Keep the answer key outside every mount and export.

```mermaid
flowchart LR
    D[(Source PostgreSQL)] --> M[Matrix]
    F[Synced document folder] -->|Read-only mount| M
    F -. Earlier pilot .-> E[JSONL landing export]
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
    F -. Earlier pilot .-> X[Versioned JSONL export] -.-> M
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

- Docker Desktop in Linux-container mode, Compose v2 and Python 3.11 or later.
  Allow at least 20 GB free for images, build cache and disposable data. The
  lab uses CPU Lens; a GPU is optional and is not used by this Compose file.
- A local Server 1.5.2 image built from the intended Server revision. From the
  repository root, `docker build -t munarium-server:lab ./server` is the
  documented source build. Ensure the build context contains no private local
  files; a clean checkout is recommended.
- PowerShell 7 for the commands below. Docker must be permitted to read the
  selected document and export folders. Use a fresh folder containing only
  the fictional files in [corpus](corpus/).

## Native local-folder source in Matrix 1.5.2

Use this path for a OneDrive-synced folder or another local folder. The Matrix
[folder-source guide](https://github.com/iokaio/munarium-matrix/blob/f7d72258b9c6019f8f4baff45844d6ab8a1a2100/docs/adapters/local-folder.md)
describes confinement, offline availability, polling and the absence of
per-file ACL mapping. Make synced files available offline. The mounted folder
must contain only the fictional corpus and must not contain the answer key.
Copy `.env.example` to `.env` and fill it with fresh test-only values as
described in step 1 below. Set `LAB_DOCS_HOST_DIR` to the absolute path of a new
fictional folder and `LAB_FOLDER_MATRIX_IMAGE` to a Matrix 1.5.2 image
containing the folder source. Do not start the earlier 1.5.1 stack first.
Until release, use the supplied local image. The overlay mounts only that folder
read-only beneath `MUNARIUM_MATRIX_FOLDER_ROOT`.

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
$env:LAB_FOLDER_MATRIX_IMAGE = $cfg.LAB_FOLDER_MATRIX_IMAGE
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

Edit `01-returns.md` from 30 to 60 calendar days, add a fictional Markdown
document and remove a different fictional file. Use a new file name for the
addition. Request another folder sync and wait for completion; compare item
status versions and Server source hashes. Build and approve the new folder
index. Run [history.py](history.py) with the recorded old index, `integration-folder`,
the Server path from Matrix status, `--query 'return days'`,
`--old-text '30 calendar days'` and `--new-text '60 calendar days'`; set
`LAB_SERVER_MGMT` and `LAB_SERVER_RW` in the process environment as in step 3.
Search the edited and added paths in the active hash index. Then follow step 5
with `$names = @('integration-folder')` and search again after Lens enrollment.
Inspect the returned paths, hashes and stage receipts.

Only a completed enumeration can infer an omitted file. To test the negative
case, first place a fictional `pending.md.partial` in the folder, then remove
the test file and sync. Confirm the partial file is reported as a temporary
skip and the missing item's deletion denial is not created. Remove the partial
marker and sync again; inspect `GET /v1/document-denials` with `$mxmgmt` for the
`deleted` event. Matrix does not automatically delete or deny the Server copy.
On this disposable rig, inspect the event and apply `POST /v1/source-retention`
with `$smgmt`, `{"path":"<event serverPath>","action":"deny"}`. Verify the
source returns 410, then acknowledge the Matrix denial. Denial is permanent for
that Server path and may require an index rebuild. Never apply it to an unrelated
source. The recorded test used a reversible move out of the folder because
automatic command review blocked the requested filesystem deletion.

The old index demonstrates retained chunk text and source hash, not historical
raw source bytes; inactive chunks remain available only until retired. The
separate ledger `as_of_seq` test is unchanged. Query-document and NoSQL tests
remain pending the combined Matrix image.

## Earlier Matrix 1.5.1 landing pilot

## 1. Create a private configuration and publish the first snapshot

From this directory, copy `.env.example` to `.env`, set `LAB_SERVER_IMAGE` to
your local image tag and `LAB_EXPORT_HOST_DIR` to the absolute path of the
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
printing it, then set the two URLs from the port commands above:

```powershell
$cfg = @{}
Get-Content .env | ForEach-Object { $p = $_ -split '=', 2; if ($p.Count -eq 2) { $cfg[$p[0]] = $p[1] } }
$matrix = 'http://127.0.0.1:<matrix-port>'
$server = 'http://127.0.0.1:<server-port>'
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

Introspection must report a passing posture. Sync only queues jobs. Inspect
Matrix's `sync_jobs` and `sync_runs` in its disposable database and wait for
both jobs to finish; the initial counts should be 8 tickets and 12 policies:

```powershell
docker compose -p lens3-lab exec -T matrix-db psql -U lab -d matrix -c 'SELECT source_name,state,records_read,documents_uploaded,refusal_json FROM matrix.sync_runs ORDER BY started_at;'
```

The source reader has `SELECT` and `REPLICATION`, no DML or table ownership.
Its publication row filter mirrors its row-security policy because logical
decoding bypasses RLS. A deletion is rendered as a tombstone at the row path,
not an absence. Refer to the [Matrix Mode A guide](https://github.com/iokaio/munarium-matrix/blob/main/docs/guides/mode-a-materialize.md)
and [PostgreSQL adapter](https://github.com/iokaio/munarium-matrix/blob/main/docs/adapters/build-matrix.md#postgres).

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
if (-not $text.Contains('30 calendar days')) { throw 'Unexpected starting document' }
[IO.File]::WriteAllText($file, $text.Replace('30 calendar days','45 calendar days'), [Text.UTF8Encoding]::new($false))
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

## Planned: query-result documents across two slices

This section is a test plan, not a runnable procedure yet. The combined Matrix
1.5.2 image, query-document API and its history declaration are pending. Record
the supplied image tag, image ID and Matrix revision before running; use the
published feature documentation and exact request shapes from that build.
Retain the separate folder-source test and its own version-history checks.

1. Use the fictional `customers` and `contracts` tables in [seed.sql](seed.sql).
   Declare a reviewed `QueryContract` that joins `contracts.customer_id` to
   `customers.id` and returns stable customer and contract identifiers, customer
   name, service and effective dates in a declared deterministic order. Its
   `reads` and typed result must cover every referenced column; verify its
   questions before executing. The existing source reader can read only
   `support_tickets`, so prepare narrowly scoped `SELECT` grants and explicit
   RLS policies for the two joined tables in the disposable source. Do not grant
   DML, ownership or an RLS bypass. Recheck Matrix's source posture and the
   authorized rows before running the contract.
2. Capture **slice 1** while contract 101 belongs to Alder Bakery and has
   `Priority support`. Save its actual slice identifier, dated document path,
   `evidence_id`, returned rows and result status outside the searchable corpus.
   Verify the sealed evidence resolves to those rows through Server with the
   appropriate tenant and clearance. Treat a truncated or refused result as a
   failure, not as a complete slice.
3. Change contract 101's service to `Standard support` in the disposable
   source and commit the transaction. Capture **slice 2** at a later distinct
   slice, then verify its sealed rows contain the new service. Both captures
   represent observations made at their respective times; the seed does not
   establish historical source snapshots or a valid earlier backfill.
4. Verify that both resulting documents exist at different dated paths and
   each links to its own `evidence_id`. Resolve each document's citation to
   its own sealed evidence and compare the returned row with that slice's
   independently recorded expected value. Confirm neither citation resolves to
   the other slice's evidence. Build and explicitly activate a Server hash
   index containing both documents; search for each slice and confirm the
   correct path, text and evidence link. Probe and bind Lens, build and review
   a semantic index in shadow, enroll it, then repeat both searches and citation
   resolutions. Record returned ranks and any refusals; indexing or HTTP 200
   alone does not prove that the correct evidence was retrieved.
5. Request a backfill for a time before these observations without declaring
   or providing source history. The operation must refuse; record the actual
   refusal code and verify that it created no dated document or sealed result
   presented as historical evidence. Do not substitute a current snapshot for
   the missing history. Preserve the refusal and the two positive receipts in
   the run record without copying credentials, local paths or raw private data.

After the feature is available, replace this plan with tested commands and add
the results to [RECORDED-RUN.md](RECORDED-RUN.md). Until then, this lab makes
no claim that query-result documents, backfill refusal or their citations have
been exercised. Matrix's existing
[Mode B guide](https://github.com/iokaio/munarium-matrix/blob/db9eb6a5603ae7e65d59f58721a1a18cb66ee143/docs/guides/mode-b-query.md)
describes reviewed query contracts and sealed evidence, not the forthcoming
query-document operation.

### Planned: DynamoDB Local and optional Cosmos slices

The NoSQL query-contract feature and combined Matrix image are pending. Matrix
`origin/main` currently documents DynamoDB and Cosmos Mode B as `not_covered`;
do not treat the existing Mode A adapter tests as evidence that the new query
path works. Use the combined image and its documented contract grammar when
provided, and record its image ID and source revision.

1. Start a disposable, in-memory DynamoDB Local with the same architecture pin
   as Matrix's test. For the Linux AMD64 Docker daemon used in this pilot, that
   is `amazon/dynamodb-local@sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf`.
   Use an isolated `lens3-` name, loopback-only published port and test-only
   credentials. Seed a small fictional keyed table with a service value such as
   `Priority support`; keep answer expectations outside all mounts and indexes.
   Use the ARM64 pin from the
   [Matrix DynamoDB guide](https://github.com/iokaio/munarium-matrix/blob/db9eb6a5603ae7e65d59f58721a1a18cb66ee143/docs/adapters/dynamodb.md)
   if the daemon architecture differs.
2. Before running the integrated test, verify that the **combined service** can
   configure and reach DynamoDB Local under its documented endpoint and egress
   rules. The current Matrix adapter's local test injects a test-only transport;
   it does not establish that the released service accepts a local endpoint.
   Do not redirect real AWS requests or weaken egress controls to make the test
   work. If the combined image lacks a supported route, record that blocker and
   do not label an adapter-only test as a three-way pass.
3. Apply and verify a reviewed NoSQL query contract with declared scope, typed
   result and deterministic identity as supported by the new feature. Capture
   the first **capture-now** slice, then update one fictional item and capture
   a later second slice. Record the distinct dated document paths and evidence
   IDs. Resolve each evidence item and compare its rows with the independently
   recorded expected value for that capture. The captures are observations,
   not a claim that DynamoDB can reconstruct an earlier source state. DynamoDB
   scans do not provide point-in-time isolation across pages; keep the fixture
   stable during each capture and report any incomplete or refused result.
4. Build and activate the Server hash index, verify that each dated document is
   searchable and points to its own resolvable evidence, then repeat after a
   successful Lens probe, semantic build, shadow review and enrollment. Check
   paths, expected text and evidence identity, not merely HTTP status. Record
   ranks, image IDs and any refusal. NoSQL result documents are separate from
   the PostgreSQL query documents and the folder-source history test.
5. Also attempt the Cosmos Linux vNext emulator if it is reliable on the test
   machine. Matrix's current tests pin Linux AMD64 image
   `mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator@sha256:56ceb8385f33c873fddecb36a2ed6a9b13b44b083c68f2cc5629c96934035cd6`;
   the [Cosmos guide](https://github.com/iokaio/munarium-matrix/blob/db9eb6a5603ae7e65d59f58721a1a18cb66ee143/docs/adapters/cosmos.md)
   lists the ARM64 pin. Check startup, readiness and the combined service's
   documented loopback endpoint and authentication requirements before seeding
   fictional data. The current emulator does not enforce authentication, and
   the current adapter permits its emulator endpoint only on loopback; a
   separate container's loopback is not Matrix's loopback. Use only a supported,
   isolated arrangement. If startup, connectivity or repeated captures are not
   reliable, record Cosmos as **not run** with the observed reason; do not count
   it as passed or use a live Azure account as a substitute.

Replace this plan with commands verified against the combined build and record
the DynamoDB and Cosmos outcomes separately in [RECORDED-RUN.md](RECORDED-RUN.md).
Clean up only the `lens3-` resources created for the run.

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

When finished, remove only this project's containers, network and volumes:
`docker compose -p lens3-lab down --volumes`. Delete only the folder you created
for this run after verifying its absolute path. Keep or securely remove the
ignored `.env`, exports and results according to your local data policy.
