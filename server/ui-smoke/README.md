<!-- SPDX-License-Identifier: Apache-2.0 -->
# Console browser tier

Run from a committed Server revision with Docker Desktop in Linux-container
mode and PowerShell 7.4 or later. The Compose files use volume subpaths and
the `!reset` override tag.

```powershell
pwsh -File server/ui-smoke/run.ps1
```

The runner builds Server from the current Git commit, Matrix from
`3cd27aee64954b9b799a0664513cde3c0f0ff1ef`, and Lens from
`5f6bca8d4dda0e29eac05e18777171854ea5aa07`. Set `SMOKE_MATRIX_REV` to
a full Matrix commit SHA to test a later integration build. Lens uses only
its deterministic reference backend. The run uses fictional harbour records,
test-only credentials and a local OIDC issuer.

Chromium trusts the generated CA in its container's certificate store. The
proxy uses the same CA to verify Server. The only published port belongs
to the proxy and is bound to an available loopback port. The runner creates
a fresh Compose project and volumes, then removes them and its four local
image tags. Base images and build caches can be reused.

On a fresh database the runner starts Server in token mode, enables
console sessions with the fleet cutover command, then recreates Server
in proxy mode before starting the browser tests.

Each case in the [capture list](captures.mjs) checks the HTTP response,
one `h1` heading and the absence of script elements. The revoked
session and stale sign-in pages must return HTTP 401. The other captures
require HTTP 200.
The session recovery cases follow **Sign in again** and check that a new
authorization restores console access. Browser errors fail the run apart
from Chromium's resource diagnostic for the expected 401 response. Before
writing each PNG, the script checks visible text and control values for
fixture credentials, browser cookie values and sign-in challenges.

The standard command requires all cases, then runs the plaintext variant
to capture the transport notices. The full run seeds an enrolled collection,
a query document, an open document enumeration pass, a prior denial and a
promoted mapping for the corresponding reviews. Use `-Interim` for older
Server revisions without the wave 4 routes. That run prints the skipped cases.

Review the [screenshots](../docs/design/server-ui-1.6/screenshots/README.md)
before committing them.
