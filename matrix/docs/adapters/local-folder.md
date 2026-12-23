<!-- SPDX-License-Identifier: Apache-2.0 -->
# Local folder document source

Matrix can sync documents from an operator-mounted folder through the `folder`
document connector. Matrix reads the folder; it does not modify it. Use a
read-only mount and a dedicated Server ingest identity. The folder connector
does not read file ACLs: the selected Server class applies to every eligible
file in the source.

## Try it on Docker Desktop

Start Docker Desktop in Linux-container mode and install Python 3. Clone this
repository and use a checkout containing the fixture. The complete
[fictional example](../../fixtures/local-folder/README.md) contains its source,
Server shape, runbook, Compose file and executable REST walkthrough.

From the repository root, use a fresh project name and loopback ports 18091
and 18190:

```powershell
$project = 'matrix-folder-demo-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
docker compose -p $project -f fixtures/local-folder/compose.yaml config --quiet
docker compose -p $project -f fixtures/local-folder/compose.yaml up -d
python fixtures/local-folder/demo.py
```

The Compose defaults pull the published Matrix and Server 1.6.0 images by digest. To
test other builds, set `MATRIX_IMAGE` and `SERVER_IMAGE` to local images.
Compose waits for Server before starting Matrix. The
script checks both services and exact version compatibility, applies the shape
and runbook to Server, then applies the folder asset to Matrix. It enqueues a
document sync and waits for committed status. Next, it starts the Server
runbook, checks the index reached its cutover approval, approves the fictional
fixture and searches with completion disabled. Successful output is:

```text
Matrix uploaded report.md and recorded its provenance.
Search returned report.md: pump maintenance is every Tuesday.
```

The script uses the fixture's local `rw` credentials for asset apply, sync,
Server build and approval, and its Matrix `mgmt` credential for item status.
The credentials are public development values. Review real data and apply your
own approval process before activating an index. Remove this example's
containers and disposable volumes when finished:

```powershell
docker compose -p $project -f fixtures/local-folder/compose.yaml down --volumes
```

### Mount your own folder

On Linux, bind an operator-chosen base directory into Matrix as read-only. The
source path remains relative to the container path, not to the host:

```yaml
environment:
  MUNARIUM_MATRIX_FOLDER_ROOT: /folder-root
volumes:
  - /srv/matrix-files:/folder-root:ro
```

On Docker Desktop for Windows or macOS, share the host directory with Docker
Desktop first. Set `FOLDER_HOST_PATH` to its absolute host path and use the
same container root and read-only bind mount:

```yaml
environment:
  MUNARIUM_MATRIX_FOLDER_ROOT: /folder-root
volumes:
  - type: bind
    source: "${FOLDER_HOST_PATH}"
    target: /folder-root
    read_only: true
```

For example, `C:/Users/example/Documents/matrix-files` on Windows or
`/Users/example/Documents/matrix-files` on macOS can be the host base. Set the
asset's relative `path` to a directory inside it, such as `documents`. Ensure
the image's nonroot user can read the directory and its files. Do not mount a
parent directory containing unrelated material.

```mermaid
flowchart LR
    F["Read-only mounted folder"] --> M["Matrix folder source"]
    M -->|"Version-pinned bytes"| S["Server bulk ingest"]
    M -->|"Status, skips and denials"| O["Operator"]
    S --> I["Operator builds and activates index"]
    I --> Q["Governed Server search"]
```

## Source configuration

Set `MUNARIUM_MATRIX_FOLDER_ROOT` to an absolute path in the Matrix process.
It is an operator-controlled allowlisted base. `spec.connection.settings.path`
names a directory relative to that base, such as `documents/reports`. Matrix
rejects absolute paths, `..`, backslashes, colons and empty path segments. It
confines directory traversal and file opens to the configured base; an escape
through a symbolic link or junction is refused. A file's identity is its path
relative to the source directory, within the source scope and Matrix tenant.
Host paths do not form part of the Server upload path.

| Asset field | Meaning and limit |
|---|---|
| `metadata.name`, `metadata.version` | Name the source and its positive asset version. Increase the version to update the asset. |
| `spec.connector` | Set to `folder`. |
| `spec.connection.settings.path` | Required relative directory beneath the configured root. It is the only permitted connection setting. |
| `spec.connection.credentialRefs` | Omit or leave empty. The folder itself has no connector credential. |
| `spec.egress.allowHosts` | Use an empty list; folder reads make no connector network requests. |
| `spec.scope.id` | Required folder scope ID, derived from the asset name, relative directory and source class. The SDK folder builders calculate it. |
| `spec.scope.pathPrefix` | Omit; the connection path already selects the source directory. |
| `spec.scope.include`, `spec.scope.exclude` | Case-sensitive relative-path globs. Empty include means all paths; exclusions take precedence. `*` and `?` match within a segment and `**` crosses directories. Both lists default to empty. |
| `spec.scope.mediaTypes` | Required list of admitted media types. Include only formats the target Server can extract. |
| `spec.maxBytes` | Required maximum per file, from 1 to 67,108,864 bytes. The SDK builders use 8 MiB unless configured otherwise. |
| `spec.sourceClass` | Required key in `serverTargets`. Omit `aclMapping`. |
| `spec.serverTargets` | Define the class's Server bulk label, relative upload `pathPrefix`, ingest `principal` and `credentialRef`. Configure the corresponding clearance, compartments, tenant and collection matching in Server. |
| `spec.unmapped` | Set to `skip`. |

The connector recognizes text, Markdown, HTML, CSV, JSON, NDJSON, YAML, XML,
PDF and DOCX files by extension. Files must also match `scope.mediaTypes`.
Matrix skips hidden names, editor locks, `desktop.ini`, `Thumbs.db`, `.tmp`,
`.partial`, `.part` and `.crdownload` files. An empty file is reported with
reason `empty` and produces no document. Empty files are not proof of a cloud
placeholder.

Keep cloud-synced files available offline before syncing. For example, use
OneDrive's **Always keep on this device**. A Linux container cannot reliably
identify every offline Windows placeholder from a Docker Desktop bind mount.
Matrix reports detectable temporary files and empty files as skips. Filesystem
operations have a 30-second worker budget; a timed-out operation can hold the
shared filesystem slot until the underlying operating-system call returns.
When a selected download has a partial-file suffix, Matrix marks the scan
incomplete and does not infer deletions until a later scan completes.
An entry that cannot be read or whose name cannot be represented is also
reported as a skip and leaves the scan incomplete. A skipped symbolic link or
other non-regular item likewise prevents a deletion sweep. An empty file is
different: a completed scan can retire its previously uploaded document. Avoid
truncating a file in place while a poll is running; write a replacement under a
temporary name and rename it into place when complete.

The source walks recursively and sorts entries. It limits a traversal to
100,000 entries and 64 directory levels. A source item path longer than 256
UTF-8 bytes is skipped because the provenance record has that field limit.
The worker bounds each page by the configured maximum file size. An interrupted
or failed scan does not infer deletions or advance its completed checkpoint.
Only a completed enumeration can infer that a previously uploaded file is
missing. Matrix records a pending `deleted` denial for the operator to apply
in Server; it does not automatically delete the Server copy. A rename is a
deletion and a new item. Changes use SHA-256 of the file bytes as the version.

Each pass walks and sorts the tree once and, before completing a successful
pass, walks it again to check that the snapshot has not changed. Pages reuse
the first snapshot; a process restart requires another walk. Each poll compares
the size and modification time of known files with their stored provenance.
Matching files are marked seen without reading their contents. New or changed
files are read and hashed, then read again for the version-checked upload.
Large folders and changed files therefore consume filesystem I/O and memory;
split a busy or large tree into smaller sources if passes exceed the timeout.

The metadata shortcut cannot detect a same-size rewrite that retains the same
modification time, including one within the filesystem's timestamp granularity.
Use a filesystem and update process that changes the modification time for each
rewrite. The final snapshot check also means a continuously changing folder can
prevent a pass from completing: Matrix retries without advancing the completed
checkpoint or inferring deletions. Let the folder settle or split it into
smaller sources.

Confinement rejects links that escape the root, but a hard link within the
mount is an ordinary file and is accepted. Mount only material the source is
authorized to read, and use a read-only mount; a read-only mount does not
remove access to sensitive files already linked into it.

## Governance and diagnostics

Give the source a dedicated Server ingest principal and class. Server owns
the collection's clearance, compartments, tenant and path matching. A local
filesystem does not provide portable per-file ACLs, and Matrix cannot infer
access changes from one. Use separate assets and Server targets for different
access classes. See [class mapping and denial handling](document-sources.md#map-source-access-to-server-classes).

Use an `rw` Matrix credential to apply the asset and request a sync. A `mgmt`
credential can read the committed item provenance at
`GET /v1/document-sources/{name}/status?itemId=<relative-path>` and current
skip reasons at `GET /v1/document-sources/{name}/skips`. The skips endpoint
accepts `limit` and an `after` cursor; each page returns `items` and `next`.
`GET /v1/document-denials`, denial acknowledgement and `reset-pass` also require
`mgmt`. Provenance is retained in Matrix status. Server bulk ingest does not
persist the folder's free-form provenance fields.

| Refusal | What to check |
|---|---|
| `invalid_asset` | Validate the asset; correct its relative path, source class, scope, size or other reported field. |
| `policy_denied` | Check the derived scope ID, confinement and Server credential. Do not widen the mount or Server class to bypass a denial. |
| `source_unavailable` | Check the allowlisted root, mount, filesystem availability and paired Server. Make cloud files available offline. |
| `source_stale` | A file or directory may have changed during enumeration or fetch. Let the source settle and retry the pass. |
| `result_too_large` | Check the traversal's entry/depth limits and configured file limit; narrow the source or split it into assets. |
| `seal_failed` | Check the Server bulk ingest response and health, then retry. The failed page does not advance the completed checkpoint. |

See the [refusal registry](../errors.md#document-sync-and-asset-errors) for
the Matrix-wide codes and classes.
