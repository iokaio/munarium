<!-- SPDX-License-Identifier: Apache-2.0 -->
# Semantic search with Munarium Lens

Use **Munarium Lens** when people need to find relevant passages even when their
questions use different words from the documents. Lens is the recommended
self-hosted companion for semantic search. Server also works without it:
inference is disabled by default, and enrollment is per collection.

Without an endpoint, Server combines lexical retrieval with its
`LocalHashEmbedder`, a 256-dimensional hashed bag of words. It is useful for
names, identifiers and known terms, but does not learn meanings. For example,
a question about “ending a contract early” may not share the words in a passage
about “termination before expiry”; a learned embedding can place them closer.
This is an illustration, not a guarantee that any particular passage will rank.
Server does not bundle a neural embedding model.

Lens is valuable when paraphrases, synonyms or different vocabularies matter;
measure it on your own questions and documents before enrolling. Hash-only
retrieval can be enough for exact identifiers or a vocabulary your users already
share with the corpus. Any endpoint implementing the same routes can be used;
Lens is the reference endpoint and the only one tested for this integration.
The Lens release describes production qualification as pending.

## Retrieval paths

The diagram shows the normal hash path and the enrolled semantic path; semantic
vectors replace the hash-vector leg for that collection, and reranking is optional.

```mermaid
flowchart LR
    Q[Query] --> L[Lexical search]
    Q --> H[Local hash vector search]
    L --> F[Fusion]
    H --> F
    F --> R[Results]
    Q2[Query with Lens] --> L2[Lexical search]
    Q2 --> E[Lens query embedding]
    E --> V[Semantic vector search]
    L2 --> F2[Fusion]
    V --> F2
    F2 --> RR[Optional Lens rerank]
    RR --> R2[Results]
```

Lens 1.5.2 supplies learned 768-dimensional gte-modernbert-base embeddings
and an optional gte-reranker-modernbert-base cross-encoder. It receives plain
text without instructions. Server preserves citations when reranking; neither
semantic retrieval nor reranking guarantees relevance. The [Lens runtime
record](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/design/model-runtime.md)
identifies the models and their served names.

## Deploy Lens

The diagram shows a Server deployment using PostgreSQL and a separately operated
Lens endpoint; CPU and CUDA are alternative Lens images.

```mermaid
flowchart LR
    C[Clients] --> S[Server]
    S --> P[(PostgreSQL)]
    S --> L[Lens endpoint]
    L --> CPU[CPU image]
    L --> GPU[CUDA image]
```

- **One host:** place Server and Lens beside each other. Restrict published
  ports to loopback for local evaluation; use an authenticated private path
  when Server and Lens run in separate containers.
- **Shared endpoint:** multiple Servers or tenants can use Lens when Server's
  [placement requirements](inference-endpoints.md#shared-and-dedicated-placement)
  permit their processing and isolation requirements. Size the shared queue and
  budget for concurrent indexing and queries.
- **GPU node:** the `1.5.2-cuda` image supports Linux amd64, FP16 on a usable
  CUDA GPU and INT8 on CPU. GPU serving has a single-host pilot; production
  qualification remains pending. The CPU `1.5.2` image supports Linux amd64
  and arm64 with INT8 weights.
- **Offline or air-gapped:** import and verify the image and required artifacts
  before disconnecting the environment. The release images include their
  models, verify pinned manifests at startup and do not download models at
  runtime. Restrict outbound traffic using your network controls; no-download
  behavior alone does not enforce a network policy.

The images are signed. Verify them using the pinned [Lens release
instructions](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/guides/release.md).
The [Lens README](https://github.com/iokaio/munarium-lens/blob/v1.5.2/README.md)
describes release archives for Linux and Windows. For memory, storage and
exact-scan planning, start with [retrieval sizing](retrieval-sizing.md); measure
CPU or GPU latency and throughput under your own load before sharing capacity.

## Secure the connection

Lens defaults to a loopback listener. For service use, configure a pool bearer
through `LENS_SERVICE_BEARER_FILE`, set Server's provider `credentialRef` to
that same value, and protect remote traffic with private TLS. The Lens
[serving guide](https://github.com/iokaio/munarium-lens/blob/v1.5.2/docs/ops/serving.md)
explains file format, readiness authentication, TLS, rotation and container
binding. The unauthenticated non-loopback override is for isolated local
experiments; do not expose it to an untrusted network. Configure network policy
to restrict outbound traffic and access to the endpoint.

## Start, compare and enroll

The sequence shows the operator-controlled build and shadow comparison before
an enrolled query; the endpoint probe is required for enrollment.

```mermaid
sequenceDiagram
    actor O as Operator
    participant S as Server
    participant L as Lens
    participant P as PostgreSQL
    O->>S: Configure endpoint and probe
    S->>L: Discover and probe models
    O->>S: Bind collection and build index
    S->>L: Embed passages
    S->>P: Store semantic vectors
    O->>S: Run shadow comparisons
    S->>L: Embed query and optionally rerank
    O->>S: Review, enroll and verify
    O->>S: Query enrolled collection
    S->>L: Embed query
    S->>P: Search lexical and semantic legs
    S->>L: Optionally rerank fused candidates
    S-->>O: Results and stage receipts
```

1. Start PostgreSQL and Server with inference and the datastore builder enabled;
   create a collection and load its sources. Start Lens and verify its image,
   readiness, connectivity and credentials.
2. Follow [apply and probe](inference-endpoints.md#apply-and-probe-the-endpoint-configuration),
   then [bind](inference-endpoints.md#bind-a-collection) with the exact model
   names Lens advertises. Set `embedDimensions: 768`; omit all three instruction
   fields for the gte pair.
3. [Build the semantic index](inference-endpoints.md#build-the-semantic-index),
   check complete vector coverage and [compare in shadow](inference-endpoints.md#compare-in-shadow).
   Review the results against your workload before approving enrollment.
4. [Enroll and verify](inference-endpoints.md#enroll-and-verify): inspect the
   active index, stage receipts and search results. Enrollment is the operator's
   approval action, not a separate automated approval state.

The lifecycle below is a conceptual checklist, not a list of stored binding
states; a provider probe can precede binding and shadow comparison is optional.

```mermaid
stateDiagram-v2
    [*] --> Unbound
    Unbound --> Bound: bind collection
    Bound --> Probed: current provider probe passes
    Probed --> Built: build complete index
    Built --> Shadow: optional comparison
    Built --> Enrolled: review and enroll
    Shadow --> Enrolled: review and enroll
    Enrolled --> Verified: verify search and receipts
    Enrolled --> RolledBack: rollback
    Verified --> RolledBack: rollback
    RolledBack --> Bound: configure another attempt
```

## Operate and roll back

Monitor stage readiness, latency, refusals, budgets and shadow receipts. Follow
the [outage policy](inference-endpoints.md#outage-policy) appropriate for the
collection: a required stage can refuse a request when Lens is unavailable.
[Roll back a collection](inference-endpoints.md#roll-back) to its prior approved
index when necessary. Switching embedding models or dimensions requires a new
index; existing vectors are not converted. For binary rollback across the
1.5.2 migration, restore a compatible pre-upgrade backup as described in the
[1.5 upgrade guide](server-1.5.md#preparing-for-152).
