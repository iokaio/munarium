<!-- SPDX-License-Identifier: Apache-2.0 -->
# Fictional local-folder example

This example starts disposable Matrix and Server instances with separate
PostgreSQL databases. Matrix reads [one fictional report](documents/report.md)
through a **read-only** bind mount. A Server runbook binds the uploaded path to
a collection. The script builds and approves an index and checks that a
retrieval returns the report. It makes no model calls.

You need Docker Desktop running Linux containers, Python 3 and a checkout of
this repository. Run these commands from the repository root. The defaults
pull the published Matrix and Server 1.6.0 images by digest. To test other builds, set
`MATRIX_IMAGE` and `SERVER_IMAGE` to locally available images.
Use a fresh project name and unused loopback ports 18091 and 18190.

```powershell
$project = 'matrix-folder-demo-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
docker compose -p $project -f fixtures/local-folder/compose.yaml config --quiet
if ($LASTEXITCODE -ne 0) { throw 'Invalid Compose configuration' }
docker compose -p $project -f fixtures/local-folder/compose.yaml up -d
if ($LASTEXITCODE -ne 0) { throw 'The example stack did not start' }
python fixtures/local-folder/demo.py
if ($LASTEXITCODE -ne 0) { throw 'The example did not complete' }
```

Compose waits for Server before starting Matrix so Matrix can check the Server
version at startup. The script checks readiness and exact version compatibility,
applies the tracked [Server shape](server-shape.yaml)
and [runbook](server-runbook.yaml), applies the [Matrix source](folder.source.yaml),
syncs, verifies item status, approves the sample cutover and runs a retrieval
with completion disabled. Expected output:

```text
Matrix uploaded report.md and recorded its provenance.
Search returned report.md: pump maintenance is every Tuesday.
```

The runbook approval is safe for this fictional, isolated corpus; review the
index and use your organization's approval process for real sources. The static
credentials in the Compose file are public development values. They must not
be used in a shared or production deployment. When finished, remove only this
example project and its disposable database volumes:

```powershell
docker compose -p $project -f fixtures/local-folder/compose.yaml down --volumes
```

For source settings, Windows/macOS mounts, cloud-sync availability and
troubleshooting, see the [local folder guide](../../docs/adapters/local-folder.md).
