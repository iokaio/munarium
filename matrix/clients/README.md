# Munarium Matrix client libraries

REST clients for [Munarium Matrix](../README.md), the structured-evidence
plane, in Python, .NET and Java. Each is deliberately small: Matrix's surface
is registering assets, running the three modes, and reading what happened.
The clients for Munarium Server live in
[iokaio/munarium](https://github.com/iokaio/munarium/tree/main/clients).

**License: Apache-2.0** ([LICENSE](LICENSE), [NOTICE](NOTICE)). Contributing is
a signed-off pull request with no CLA ([CONTRIBUTING.md](../CONTRIBUTING.md));
suspected vulnerabilities go to the private channel in
[SECURITY.md](../SECURITY.md); what is and is not supported is in
[SUPPORT.md](../SUPPORT.md).

| | Python | .NET | Java |
|---|---|---|---|
| Package | [`munarium-matrix`](python/) (import `munarium_matrix`) | [`Ioka.Munarium.Matrix.Client`](dotnet/) (net10.0) | [`io.ioka.munarium:munarium-matrix-client`](java/) (Java 21) |
| Transport | REST | REST | REST |
| Runtime dependencies | `httpx`, plus `certifi` from 1.6.0 | none beyond the shared framework | Jackson databind |

None of them has a gRPC transport. Matrix's gRPC plane serves query execution
and query-document control; see the [gRPC reference](../docs/api/grpc.md).

## Installation and publication

| Language | Published package | Latest verified version | Installation guide |
|---|---|---|---|
| Python | [munarium-matrix on PyPI](https://pypi.org/project/munarium-matrix/) | 1.6.0 | [Python](python/README.md#install) |
| .NET | [Ioka.Munarium.Matrix.Client on NuGet](https://www.nuget.org/packages/Ioka.Munarium.Matrix.Client) | 1.6.0 | [.NET](dotnet/README.md#install) |
| Java | [io.ioka.munarium:munarium-matrix-client on Maven Central](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-matrix-client/1.6.0) | 1.6.0 | [Java](java/README.md#install) |

The [1.6.0 release run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48248921986)
covers the Python, .NET and Java packages. Each language README also shows
how to build from the 1.6.0 source.

For a local folder, use the typed helpers shown in the [Python](python/README.md#folder-documents),
[.NET](dotnet/README.md#use) or [Java](java/README.md#use) guide. Rust callers
can use `munarium_matrix_client::folder`; its [compiled example test](../src/munarium-matrix-client/src/folder.rs)
checks the asset against Matrix's grammar. All clients apply a new asset version
to update a source and use a Server-configured class for governance.

Official packages are published from
[iokaio/munarium-clients-publish](https://github.com/iokaio/munarium-clients-publish),
which publishes every Munarium client family and holds the registry
credentials. That workflow still takes these clients from the original
`iokaio/munarium-matrix` repository, where the release tags are created
([status](../../docs/monorepo.md#what-has-not-moved-yet)). [`release.json`](release.json) tells
it how these clients are gated, built and tagged. A release is cut by bumping
the manifests and [`compatibility.json`](compatibility.json) (which
`check_compatibility.py` keeps in step), merging, tagging the merged commit
`matrix-clients-v<version>`, and dispatching that repository's workflow. Its
preflight refuses a tag that is not on `main`, did not arrive through a green
pull request, or does not match the version in the tree. It then runs the
gates above and builds and tests every package, and it skips any version a
registry already has.

## Compatibility

**[`compatibility.json`](compatibility.json) is the authoritative record.** It
names the Matrix release the clients target (`target_matrix`, which must be
the version this checkout builds) and the Matrix minors each client supports:
**1.6 and 1.5** for the 1.6.0 clients. Existing client methods use REST
operations available in both minors.

Matrix 1.5 adds the following to the 1.0.0 wire surface.

- REST adds list, apply, read, sync, status and pass reset under
  `/v1/document-sources`, plus list and acknowledge under `/v1/document-denials`.
  OpenAPI adds `DocumentSourceItemStatus`, `PendingDocumentDenial` and
  `PendingDocumentDenials`. Item status can include export provenance. These
  packages expose their existing asset methods. Use Matrix 1.5 and the
  [REST reference](../docs/api/rest.md#document-sources-and-denials--control-matrix-15)
  to call any of the dedicated document routes directly.
- Asset validation accepts `DocumentSource` and the `cosmos` and `dynamodb`
  adapter kinds on `DataSource`. These assets require Matrix 1.5 even when
  submitted through the existing generic asset methods. Typed `DocumentSource`
  parse failures return a redacted diagnostic.
- The refusal registry adds `invalid_asset` for document-source validation
  failures and uses `result_too_large` for oversized document-source cursors.
- The gRPC and MCP operations and the versioned cross-repository wire schemas
  retain their 1.0.0 shapes. The contract version remains `0.1.0`.

## Development

Two stdlib checks run first and take a second locally, from
`matrix/`:

```console
python clients/check_compatibility.py   # compatibility.json matches every manifest
python clients/check_license.py         # manifests, license texts, headers
```

`check_license.py --artifact <package>...` then scans a built wheel, sdist,
nupkg or jar for the license files, the Apache-2.0 metadata, and any path that
reaches outside the package. Each language's gates:

| Client | Checks |
|---|---|
| `python/` | `ruff check`, `ruff format --check`, `mypy`, `pytest` |
| `dotnet/` | `dotnet build` (warnings are errors), `dotnet test` |
| `java/` | `./gradlew build` |

The offline tests read the response shapes each client claims to parse. The
live tier runs against a Matrix built from the same commit when
`MUNARIUM_MATRIX_TEST_URL` and `MUNARIUM_MATRIX_TEST_TOKEN` are set, and skips
out loud without them; [matrix-ci.yml](../.github/workflows/matrix-ci.yml)
sets them, so a skip there is a failure.
