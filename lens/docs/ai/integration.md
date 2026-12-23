# Integration with the other Munarium products

Server and Matrix details refer to the revisions used for their 1.6.0
images, [iokaio/munarium at `v1.6.0`](https://github.com/iokaio/munarium/tree/1a367596977d1bc71dabbc4a9f5d716da84479d7)
and [iokaio/munarium-matrix at `6c1a506859f5e3fb2a67d5980fef319e44c227fd`](https://github.com/iokaio/munarium-matrix/tree/6c1a506859f5e3fb2a67d5980fef319e44c227fd).

## Munarium Server

Server is the only intended caller of Lens. Applications call Server; Server
calls Lens. Do not have an application call Lens directly to search governed
content, because Lens applies none of Server's authorization, tenancy,
provenance or citation rules.

Division of responsibility (source: [design plan](../design/design-plan.md#responsibilities)):

| Server | Lens |
|---|---|
| Collection enrollment, index identity and approval | Serves one embedding and one reranking model under exact names |
| Caller and collection authorization, tenant placement | Authenticates the calling service with a pool bearer |
| Budgets, attempt accounting, deadlines, retries | Enforces request limits and a bounded queue; reports token usage |
| Fusion, result and citation validation, release of evidence | Returns vectors and scores only |

How Server uses the two stages:

1. **Index build.** Server splits a collection into chunks and sends each passage to `POST /v1/embeddings`. It stores the vectors in its own semantic index, pinned to the embedding model name.
2. **Query.** Server embeds the query through Lens, searches its vectors alongside lexical search, and fuses the two lists.
3. **Rerank.** Server sends the query and the fused candidates to `POST /v1/rerank` and reorders them by score, keeping its own passages and citations.

Server configures Lens as a provider of kind `openai-compatible`, with the Lens
base URL, an optional `credentialRef` holding the same bearer as
`LENS_SERVICE_BEARER_FILE`, and the served model names. From Lens 1.6.0 the
base URL is `https://` with a host name the Lens certificate lists, and Server
trusts the CA through `MUNARIUM_CA_BUNDLE_FILE`; a Lens that sets
`LENS_TLS=disabled` is reached over `http://` only when Server sets
`MUNARIUM_OUTBOUND_TLS=optional` (see the
[serving guide](../operations/serving.md#tls)). Inference is off by
default in Server (`MUNARIUM_INFERENCE=disabled`), and each collection is bound
and enrolled separately after a probe. The procedure is in the Server guides
[Semantic search with Munarium Lens](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/lens.md)
and
[inference endpoints](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/inference-endpoints.md).
Take field names from those guides and from the example in the root README,
not from this page.

### Version compatibility

The [Server 1.6.0 release run](https://github.com/iokaio/munarium/actions/runs/48247908252)
published `docker.io/iokaio/munarium` with tags `1.6.0`, `1.6` and `latest` at
`sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36`.

| Lens | Server | Embeddings | Reranking |
|---|---|---|---|
| 1.5.2, 1.5.3 or 1.6.0 | 1.5.1 | Not supported: Server 1.5.1 accepts only 1,024-dimensional semantic indexes | Supported |
| 1.5.2, 1.5.3 or 1.6.0 | 1.5.2 or later | Supported at 768 dimensions | Supported |

Server 1.6.0 shows the running Lens version in its live inference check when
Lens 1.6.0 returns it from `/readyz`. For transport settings in a staged
upgrade, see the [1.6 upgrade guide](../operations/upgrade-1.6.md).

Source: root `README.md`,
[Using Lens with Munarium Server](../../README.md#using-lens-with-munarium-server),
and [DOCKERHUB.md](../../DOCKERHUB.md), "Server compatibility".

### Binding rules for generated configuration

The README section above holds the complete Server `ProviderConfig` and
collection binding. Copy them from there. These rules come from the same
section:

- Use the model names that `/v1/models` advertises. The CPU image serves `gte-modernbert-base-int8` and `gte-reranker-modernbert-base-int8`. With a usable GPU, the CUDA image serves `gte-modernbert-base-f16` and `gte-reranker-modernbert-base-f16`; without one, its automatic mode serves the INT8 names.
- Set `inference.embedDimensions: 768` in the provider configuration.
- Omit `embedding.query_instruction`, `embedding.passage_instruction` and `rerank.instruction`. The gte models take plain text.
- For Server 1.5.1, configure reranking alone: omit `models.embed`, `inference.embedDimensions` and the binding's `embedding` field.
- Changing the embedding model or its precision requires a new semantic index.

To start both products for a local evaluation, see
[Running Lens beside Munarium Server](docker.md#running-lens-beside-munarium-server).

## Munarium Matrix

Lens and Matrix do not call each other. Matrix is the structured-evidence
service: it registers data sources, runs verified query contracts and seals
typed evidence into Server. Its
[README](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/README.md)
states that it never talks to a model provider. Both products integrate with
Server. The [Matrix 1.6.0 release run](https://github.com/iokaio/munarium-matrix/actions/runs/48246083128)
published `docker.io/iokaio/munarium-matrix` with tags `1.6.0`, `1.6` and `latest` at
`sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907`.

## Client libraries

Lens has no client library and publishes no package: the crate sets
`publish = false` (`Cargo.toml`). Call it with any HTTP client using the
requests in [HTTP API](api.md). The only install step is pulling the image:

```sh
docker pull docker.io/iokaio/munarium-lens:1.6.0
```

Applications that want governed search use a Munarium Server client library.
Use version 1.6.0 with the package name or coordinate for your registry.

| Registry | Server client | Matrix client |
|---|---|---|
| PyPI | `munarium-client` | `munarium-matrix` |
| crates.io | `munarium-client` | — |
| NuGet | `Ioka.Munarium.Client` | `Ioka.Munarium.Matrix.Client` |
| Maven Central | `io.ioka.munarium:munarium-client` | `io.ioka.munarium:munarium-matrix-client` |

The Server [client publish run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48253105238)
used `clients-v1.6.0` at [iokaio/munarium revision `958c8df`](https://github.com/iokaio/munarium/tree/958c8df42f5b599f53d9d729ab720c43bbe0c209).
The [Server crates run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48252686857)
used `server-crates-v1.6.0` at the same revision for `munarium-proto` and
`munarium-api-types`.

The [Matrix client publish run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48248921986)
used `matrix-clients-v1.6.0` at the Matrix image revision above.

## Independent endpoints

Server accepts any endpoint that implements the same routes and passes its
probe. An agent asked to build a compatible endpoint should implement the
[endpoint profile](../reference/endpoint-profile.md) and compare against the
reference backend, whose algorithm in `src/reference.rs` is deterministic so
that exact vectors and scores can be reproduced.
