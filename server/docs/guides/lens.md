<!-- SPDX-License-Identifier: Apache-2.0 -->
# Semantic search with Munarium Lens

Use **Munarium Lens** when people need to find relevant passages even when their
questions use different words from the documents. Lens is the recommended
self-hosted companion for semantic search. Server also works without it:
inference is disabled by default, and enrollment is per collection.

Use the Server [live status check](inference-endpoints.md#live-status-and-reporting)
to see readiness, the reported Lens version and the models served over HTTPS.
Behind a load balancer, each check describes the worker that answered it.

Lens 768-dimensional embeddings require Server 1.5.2 or later; earlier Servers refuse that binding, while Lens reranking works from Server 1.5.1.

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

## How Lens changes retrieval

When an operator builds a semantic index, Server splits the collection into
chunks and sends each passage to Lens. Lens turns each passage into a learned
vector: a list of numbers that represents features of its meaning. At query
time it creates a vector for the question. Server searches for nearby passage
vectors alongside its lexical search and fuses the two ranked lists. A passage
can therefore become a candidate even when it shares no words with the
question; lexical matches still contribute to the fused ranking. Neither leg
guarantees a match or a particular position.

If reranking is enabled, Server sends the fused candidates to Lens. Its
cross-encoder reads the question and each candidate passage together and
scores their relevance. Server uses those scores to reorder the candidate
head, so a passage that directly answers the question can move above one
that merely mentions its terms. Reranking cannot recover a passage that
neither search leg retrieved. It keeps the hits' scores and citation identities;
see [enrollment and reranking](inference-endpoints.md#enroll-and-verify).

This ranking matters downstream. A search, agent or runbook may use only the
top few results, and a completion's context budget can exclude lower-ranked
hits even when they appear in the response. Better candidates and ordering
can reduce missed evidence and put useful passages inside that budget; they
do not guarantee an answer. The [retrieval sizing guide](retrieval-sizing.md)
explains `topK`, candidate pools and the context character budget.

Governance, access levels, compartments, tenant isolation, point-in-time pins,
provenance and citations remain in force. Lens does not grant access: Server
still authorizes the caller and collection before dispatch, and the endpoint
processes the permitted text it receives. Enroll collections separately and
review shadow comparisons before enrollment; [shadow](inference-endpoints.md#compare-in-shadow)
is optional in the implementation. Each collection can be rolled back to its
prior approved index. See [placement and authorization](inference-endpoints.md#shared-and-dedicated-placement).
Ledger sequence pins do not by themselves preserve prior bytes for a source
re-uploaded at the same path. A retained index version preserves its indexed
chunk text and source hash; raw source bytes are current-only in the PostgreSQL
source store. Inactive index chunks remain available only until retired.
The [Matrix, Server and Lens pilot](../../../docs/lab/integration/README.md)
walks through a small local comparison and records its results and limitations.

## When it helps

The following outcomes are fictional illustrations, not recorded results.
Actual results depend on the corpus, candidate limits and model.

| Situation | Hash-only retrieval | What Lens can change | Most useful stage |
|---|---|---|---|
| An employee asks “How do I get reimbursed?”; the policy says “submit a travel expense claim.” | It favors shared words, so the policy can rank low when the vocabulary differs. | A semantic match can bring the claim instructions into the candidate list. | Embeddings |
| One team asks about a “service outage”; another records an “availability incident” in its runbook. | A runbook using different terms may lose to pages that repeat “service.” | The semantic leg can find the incident procedure despite the different wording. | Embeddings |
| A long compliance manual mentions “retention” throughout, but one buried passage explains when records may be deleted. | Many chunks share the query words and the answer can be below the selected head. | Semantic search can find the passage; reranking can lift it above general mentions if it is a candidate. | Both |
| An agent has room for only a few passages and asks how to restore a failed service. | General failure reports can occupy the first results and crowd out recovery instructions. | The cross-encoder can move a retrieved recovery procedure into the small context. | Reranking |
| A support user asks “Why can't I sign in?” while an article describes an expired session. | Pages repeating “sign in” may outrank the actual session-expiry fix. | Embeddings can retrieve the differently worded fix; reranking can compare it with the other candidates. | Both |
| A developer asks how to retry an interrupted job; the code calls it `resume_claim`. | A literal search may miss the identifier and return unrelated retry examples. | A semantic candidate can surface the relevant documentation or code, then reranking can prioritize it. | Both |

The [gte model card](https://huggingface.co/Alibaba-NLP/gte-modernbert-base/blob/e7f32e3c00f91d699e8c43b53106206bcc72bb22/README.md)
identifies English as its primary language. Do not assume multilingual
retrieval works for your languages without separate evaluation.

Hash-only retrieval can be sufficient for an exact incident code in logs, a
part number copied from a label, or a small curated collection whose users
already know its terms. Test representative questions before adding a model.

## Worked example: finding a travel policy

The same fictional question takes two paths below. The displayed top results
and their order are illustrative, not measurements or a promised outcome.

```mermaid
flowchart LR
    Q[How do I get reimbursed for a trip?] --> H[Lexical and hash search]
    Q --> L[Lexical and Lens vector search]
    H --> HR[1. Trip planning guide<br/>2. General reimbursement page<br/>3. Expense claim policy]
    L --> F[Fuse candidates]
    F --> R[Lens reranks candidate passages]
    R --> LR[1. Expense claim policy<br/>2. General reimbursement page<br/>3. Trip planning guide]
```

In this example, hash-only search ranks a page sharing “trip” highly. The
semantic leg finds the differently worded expense-claim policy, while the
lexical leg still contributes exact matches. Given that policy in the fused
candidate list, the reranker scores it as a more direct answer and moves it
above the planning guide. A different corpus or model can produce a different
order.

The Lens [reranker evaluation](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/docs/design/reranker-eval.md)
records a CPU-indicative pilot on authored, non-held-out queries using BM25
candidates, not Server retrieval. It is exploratory, not production
qualification or a measurement of the example above.

## Is Lens right for my deployment?

1. If exact terms and known identifiers answer your representative questions,
   start with **hash-only** retrieval and measure the results.
2. If wording differences or candidate ordering cause misses, evaluate
   **Lens CPU** in shadow against your corpus and latency budget.
3. If the measured workload needs more capacity and you have a supported GPU,
   evaluate **Lens CUDA** on that hardware. The GPU path has a single-host
   pilot and still needs production qualification.

Choose a path using held-out questions, authorization requirements, latency,
capacity and cost; a model is not a substitute for that evaluation.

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

Lens 1.5.3 supplies learned 768-dimensional gte-modernbert-base embeddings
and an optional gte-reranker-modernbert-base cross-encoder. It receives plain
text without instructions. Server preserves citations when reranking; neither
semantic retrieval nor reranking guarantees relevance. The [Lens runtime
record](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/docs/design/model-runtime.md)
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
- **GPU node:** the `1.5.3-cuda` image supports Linux amd64, FP16 on a usable
  CUDA GPU and INT8 on CPU. GPU serving has a single-host pilot; production
  qualification remains pending. The CPU `1.5.3` image supports Linux amd64
  and arm64 with INT8 weights.
- **Offline or air-gapped:** import and verify the image and required artifacts
  before disconnecting the environment. The release images include their
  models, verify pinned manifests at startup and do not download models at
  runtime. Restrict outbound traffic using your network controls; no-download
  behavior alone does not enforce a network policy.

The images are signed. Verify them using the [Lens release
instructions](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/docs/guides/release.md).
Lens releases are distributed as Docker Hub images. For memory, storage and
exact-scan planning, start with [retrieval sizing](retrieval-sizing.md); measure
CPU or GPU latency and throughput under your own load before sharing capacity.
In one integration observation on a 4 GB GPU, CUDA was slower per query
than CPU and one CUDA search reached the default 5-second deadline; measure
your deployment and raise the binding's `timeout_ms` if needed.

## Secure the connection

Lens defaults to a loopback listener. For service use, configure a pool bearer
through `LENS_SERVICE_BEARER_FILE`, set Server's provider `credentialRef` to
that same value, and protect remote traffic with private TLS. The Lens
[serving guide](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/docs/operations/serving.md)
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
   readiness, connectivity and credentials. Use an `rw` token to apply the
   provider and build the index, an `mgmt` token for inference controls, and
   include the caller's `X-Munarium-Uid` on Server requests by default.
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
states; the provider probe precedes binding here and shadow comparison is optional.

```mermaid
stateDiagram-v2
    [*] --> Unbound
    Unbound --> Probed: provider probe passes
    Probed --> Bound: bind collection
    Bound --> Built: build complete index
    Built --> Shadow: optional comparison
    Built --> Enrolled: review and enroll
    Shadow --> Enrolled: review and enroll
    Enrolled --> Verified: verify search and receipts
    Enrolled --> RolledBack: rollback
    Verified --> RolledBack: rollback
    RolledBack --> Probed: probe another configuration
```

## Operate and roll back

Monitor stage readiness, latency, refusals, budgets and shadow receipts. Follow
the [outage policy](inference-endpoints.md#outage-policy) appropriate for the
collection: a required stage can refuse a request when Lens is unavailable.
[Roll back a collection](inference-endpoints.md#roll-back) to its prior approved
index when necessary. Switching embedding models or dimensions requires a new
index; existing vectors are not converted. For binary rollback across the
1.5.3 migration, restore a compatible pre-upgrade backup as described in the
[1.5.3 upgrade guide](server-1.5.md#server-153).
