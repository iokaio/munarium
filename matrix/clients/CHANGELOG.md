# Munarium Matrix clients — release notes

The Python, .NET and Java clients for Munarium Matrix. Releases before 1.5.0
were cut from `iokaio/munarium`, where these clients lived beside the Server
clients as `clients/matrix-{python,dotnet,java}`; their notes are carried here.

## 1.6.0 — 2026-12-09

Published to PyPI (`munarium-matrix`), NuGet (`Ioka.Munarium.Matrix.Client`)
and Maven Central (`io.ioka.munarium:munarium-matrix-client`).

- The Rust, Python, .NET and Java clients can add a PEM CA bundle to their
  default trust for HTTPS. Certificate chain and host name verification apply
  to every HTTPS request.
- `mxctl` defaults to `https://localhost:8180` and reads additional trust
  anchors from `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. Explicit HTTP URLs still
  work for plaintext deployments.

## 1.5.3 — maintenance release, 2026-12-07

Published to PyPI (`munarium-matrix`), NuGet (`Ioka.Munarium.Matrix.Client`)
and Maven Central (`io.ioka.munarium:munarium-matrix-client`) at 1.5.3; each
registry served it when checked on 2026-12-07.

The Python, .NET and Java packages align with Matrix 1.5.3, because the
service, image and clients share one version. Their API and supported Matrix
minors are unchanged. Matrix 1.5.3 can answer an execute or verify call with
the new `class_selection_ambiguous` refusal code, class `denied`; the clients
surface it like any other refusal.

## 1.5.2 — folder sources and query documents, released 2026-12-06

Published to PyPI (`munarium-matrix`) and NuGet (`Ioka.Munarium.Matrix.Client`)
at 1.5.2. The Maven Central release of `io.ioka.munarium:munarium-matrix-client`
1.5.2 was pending when checked on 2026-12-06; Maven Central held 1.5.1.

Python, .NET and Java add typed folder asset builders and document sync,
status, skip, denial, acknowledgement and reset operations. The Rust client
adds folder asset authoring and item and skip status calls. Folder governance
uses a Server-configured class rather than filesystem ACLs.
Python, .NET and Java also add typed query-document declaration, run and slice-status helpers.

## 1.5.1 — maintenance release, 2026-12-05 (superseded by 1.5.2)

The Python, .NET and Java packages align with Matrix 1.5.1. Their API and
supported Matrix minors are unchanged.

## 1.5.0 — the standalone repository (superseded)

Matrix 1.5.0 aligns with Munarium Server 1.5.0. Matrix 1.1 through 1.4 were
never released.

- The three clients move to `iokaio/munarium-matrix` and version with Matrix:
  one number, 1.5.0, names the service, container image, Helm app version and clients.
- Existing client operations support Matrix 1.5 and 1.0. Validating and applying
  `DocumentSource` or a `DataSource` that uses `cosmos` or `dynamodb` requires
  Matrix 1.5. Use direct REST on Matrix 1.5 to list, apply, read, sync, inspect
  status or reset a pass through the dedicated document-source routes, or to
  list and acknowledge denials. See the [compatibility notes](README.md#compatibility).
- Package metadata (project, repository, SCM and changelog URLs) names this
  repository. Package ids are unchanged: `munarium-matrix` on PyPI,
  `Ioka.Munarium.Matrix.Client` on NuGet and
  `io.ioka.munarium:munarium-matrix-client` on Maven Central.
- The Python package's `__version__` reports the package version; it had read
  `1.0.0` since the first release.
- Published from `iokaio/munarium-clients-publish`, which publishes every
  Munarium client family; `clients/release.json` describes these three to it.

## 1.1.1 — first registry releases

- First public releases on 2026-09-15: Matrix clients 1.0.0 to PyPI, NuGet and
  Maven Central, cut from `iokaio/munarium`.
- All seven Munarium client packages, these three included, moved to 1.1.1
  together so one number named one release across the registries; no API
  change. Matrix compatibility remained 1.0. 1.1.1 reached PyPI and NuGet;
  Maven Central lists 1.0.0 for the Java client.

## 1.0.0

The first public source release of the Python, .NET and Java clients for
Munarium Matrix, alongside the Server clients in `iokaio/munarium`.

### Accepted limitations

- **The Matrix clients expose no gRPC transport.** Matrix's gRPC plane serves
  `MatrixQuery/Execute` alone, and that call is service-to-service: the Server
  makes it while answering a turn, carrying an authorization snapshot an
  application does not hold. Generating stubs for it would put a large
  transitive dependency on every consumer's classpath to expose a call none of
  them may make.
- **No dependency-vulnerability gate yet** for the Python, .NET and Java
  dependency graphs; the Rust workspace has `cargo deny`.
