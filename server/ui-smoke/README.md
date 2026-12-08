<!-- SPDX-License-Identifier: Apache-2.0 -->
# Console browser tier

Run from a committed Server revision with Docker Desktop in Linux-container
mode and PowerShell 7.4 or later. The Compose files use volume subpaths and
the `!reset` override tag.

```powershell
pwsh -File server/ui-smoke/run.ps1
```

The runner builds Server from the current Git commit, Matrix from
`07b91ec104bb41898b67e504b332142452c57bf1`, and Lens from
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

Each case in the [capture list](captures.mjs) requires a console page to
respond with HTTP 200, render a heading and contain zero script elements.
Browser console and page errors fail the run. The script checks visible text
and control values for fixture credentials before writing each PNG.

The standard command requires all cases, then runs the plaintext variant
to capture the transport notices. The full run seeds an enrolled collection,
a query document, an open document enumeration pass, a prior denial and a
promoted mapping for the corresponding reviews. Use `-Interim` for older
Server revisions without the wave 4 routes. That run prints the skipped cases.

Review the [screenshots](../docs/design/server-ui-1.6/screenshots/README.md)
before committing them.
