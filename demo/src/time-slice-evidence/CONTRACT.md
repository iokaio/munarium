<!-- SPDX-License-Identifier: Apache-2.0 -->
# Time-slice evidence contract

The .NET, Python and Rust apps run the same checks on separate, fresh stacks for
the fictional Juniper Workshop. Each app exits nonzero on a failed assertion.

## Local stack

Use a unique project and loopback ports at offsets zero, two and four. Use a base port from
18300 through 18395 for `demo-c-*`, or 18400 through 18495 for `demo-d-*`.
Use a different base for concurrent runs.

| Service | Host default | Inside Compose | Port variable |
| --- | --- | --- | --- |
| Server REST | `https://127.0.0.1:18300` | `https://server:8080` | `DEMO_SERVER_PORT` |
| Matrix REST | Server console Matrix group | `https://dynamodb:8180` | â€” |
| Lens CPU | `https://127.0.0.1:18302` | `https://lens:8787` | `DEMO_LENS_PORT` |
| DynamoDB Local | — | `https://tls-bridge:8000` | — |
| Fictional PostgreSQL | `127.0.0.1:18304` | `source-db:5432` | `DEMO_SOURCE_PORT` |

Server and Matrix use tenant `slices` and app uid `slice-demo`. Matrix shares
DynamoDB Local's network namespace and uses `http://127.0.0.1:8000/` for
PartiQL. Server and Matrix gRPC listeners are disabled. Their backing databases
are accessible inside Compose only.

Wait for Matrix `GET /healthz` to return `{"ok":true}` before applying assets.
Compose can report the Matrix container running while its REST listener is
still starting.

The wrappers generate a project-only `.env` under the ignored
`.local/time-slice-evidence/<project>/`. Load it without printing it. Its local
credentials are `DEMO_SERVER_RW`, `DEMO_SERVER_MGMT`, `DEMO_MATRIX_RW`,
`DEMO_MATRIX_MGMT`, `DEMO_SERVER_TOKEN_SECRET`, `DEMO_SERVER_DB_PASSWORD`,
`DEMO_MATRIX_DB_PASSWORD`, `DEMO_MATRIX_OWNER_PASSWORD`,
`DEMO_SOURCE_DB_PASSWORD` and `DEMO_SOURCE_READER_PASSWORD`.
Use `source_admin` on database `orders` to stage fixture changes. Matrix uses the
`slice_reader` role with read-only access to the `workshop` schema.
`DEMO_FOLDER_ROOT` identifies a project directory relative to the Compose file.
Apps write only its `policies/` subdirectory, which Matrix reads through its
read-only mount. DynamoDB Local requests can use the app's generated Matrix RW
value as both SigV4 access key and secret in region `us-east-1`.

Use Server RW to apply the Lens provider. Probe, bind, enroll and roll back using
Server management access. Matrix asset apply, sync and query-document run use
Matrix RW. Document-denial review and Server source retention use management access.
Keep credentials out of command output, URLs, tracked files and reports.

## Fixtures and assertions

1. The wrappers stage `fixtures/folder/initial/` into the project folder.
   Apply `fixtures/assets/folder-source.yaml` and finish a complete scan of
   `workshop-policies`. Verify `handling.md` and `retired.md`. Replace
   `handling.md` with the updated fixture, add `dispatch.md` and remove
   `retired.md`. Drive a complete second scan and verify the new source bytes
   and the deletion denial. Apply the scoped deletion in Server, verify that
   the retired source returns HTTP 410, then acknowledge the denial in Matrix.
2. Apply the PostgreSQL source, `workshop-joined`, `workshop-orders` and
   `production-slices` assets. The initial SQL is loaded during database init.
   Publish `2026-09-30`, apply `fixtures/postgres/second.sql`, then publish
   `2026-10-31`. The `stations` and `orders` sections must resolve to separate
   evidence for each slice. Order 102 has a September effective date and an
   October commissioning date for its station. It appears in September's
   orders and first appears in October's stations. Order 103 is staged for
   October and appears in both October sections.
3. Create DynamoDB table `WorkshopStock` with string partition key `id` and
   numeric sort key `revision`. Load `fixtures/dynamo/initial.csv`, ignoring its
   SPDX comment. Apply the DynamoDB source, `workshop-stock` and `stock-slices`.
   Publish September, load `second.csv`, then publish October. Expect revision
   1 with 30 units in September and revisions 1 and 2 with 30 and 18 in October.
4. Apply the `workshop-no-history` and `workshop-unbounded` contracts and
   their corresponding `no-history` and `unbounded-join` documents. Verify that
   each September request is refused with `query_document_history_required`
   and leaves no publication.
   After verifying the original publication, apply `fixtures/postgres/changed.sql`
   and rerun September for `production-slices`. Verify
   `query_document_slice_changed` and that the original slice and its sealed
   evidence remain unchanged.
5. Build and activate the hash index using `workshop-evidence` shape and runbook.
   Find the four published paths via search. Fetch each cited Server document,
   then fetch every section's sealed evidence rows and match its logical result
   hash and expected rows. Apply and probe `workshop-lens`, bind the 768-dimensional
   embedding and reranker with up to eight reranked candidates per search
   and a 60-second inference deadline,
   then build and enroll the semantic index. Search again for
   both policy sources and all four slice documents, verify applied inference and
   resolve their citations. A Lens hit can contain only part of a document.
   Match its source ID, path and content hash to the version verified during hash
   search, then resolve that version's sealed section citations again.

The Server collection is `workshop-evidence`. The runbook binds the
`workshop/slices/` prefix and the exact content hashes of the two updated
policies. This keeps the denied path outside the collection. Verify that
`resolveSources` reports six sources and no missing hashes before approving
cutover.
Slice paths are `workshop/slices/<document>/<date>.md`. Use published slice
status and folder item status to resolve the precise source paths. Cosmos is
optional and outside the required output.

## Standard output

After all assertions pass, print these exact lines in this order. Send diagnostic
progress to stderr. Compare values independently of generated run and evidence IDs.

```text
folder initial=handling.md,retired.md updated=dispatch.md,handling.md deleted=retired.md
postgres 2026-09-30 stations=101:Juniper kiln:12 orders=101:12,102:7
postgres 2026-10-31 stations=101:Juniper kiln:12,102:Alder press:7,103:Alder press:9 orders=101:12,102:7,103:9
dynamodb 2026-09-30 stock=1:30
dynamodb 2026-10-31 stock=1:30,2:18
refused no-history=query_document_history_required
refused unbounded-join=query_document_history_required
refused changed-slice=query_document_slice_changed
hash slice-documents=4 sealed-sections=6
lens policy-documents=2 slice-documents=4 sealed-sections=6
```
