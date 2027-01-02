# munarium client libraries

Official clients for [Munarium Server](../server/) in Rust, Python, .NET and
Java, with REST and gRPC transports. Matrix clients are in
[matrix/clients](../matrix/clients/README.md).
Transport gaps are listed below; conformance tests exercise the supported
operations against the Server.

New to Munarium? [`docs/concepts/`](docs/concepts/) explains the ideas — the fact ledger,
sessions and turns, runbooks as the unit of access, capability tokens, evidence, and the
conformance scenarios read as an executable specification — independent of any one language.
See ["Trying it"](#trying-it) below for how to see it answer real questions.

**License: Apache-2.0** ([LICENSE](LICENSE), [NOTICE](NOTICE)) — the libraries, the guides
and the concept pages alike, the same license as the Server they talk to.
Contributing is a signed-off pull request with no CLA ([CONTRIBUTING.md](../CONTRIBUTING.md));
suspected vulnerabilities go to the private channel in [SECURITY.md](../SECURITY.md); what is
and is not supported is in [SUPPORT.md](../SUPPORT.md); conduct is the Contributor Covenant.

| | Rust | Python | .NET | Java |
|---|---|---|---|---|
| Package | [`munarium-client`](rust/) (crate) | [`munarium-client`](python/) (import `munarium_client`) | [`Ioka.Munarium.Client`](dotnet/) (net10.0) | [`io.ioka.munarium:munarium-client`](java/) (Java 21 bytecode) |
| Transports | REST + gRPC | REST + gRPC | REST + gRPC | REST + gRPC |
| Sync/async | async (tokio) | sync **and** async | async | sync **and** async (async = virtual-thread offload) |
| Models | `munarium-api-types`, the server's wire-type crate (from crates.io for registry installs, or `server/src` for checkout builds; the only server crate in the graph besides `munarium-proto`) | pydantic v2 | System.Text.Json source-gen records | Jackson records |
| gRPC stubs | `munarium-proto`, the server's generated proto crate | committed (`scripts/gen_protos.py` over `server/proto`) | Grpc.Tools at build time over `server/proto` | Gradle build-time codegen over `server/proto` |
| Conformance | the 7 wire scenarios of [`server/conformance/SCENARIOS.md`](../server/conformance/SCENARIOS.md), client-native, + 15 plane smokes + 10 platform smokes | 7 ported scenarios × 4 variants (6 exercised, chronology skipped) + 11 platform tests | 7 ported scenarios × 2 transports (6 exercised, chronology skipped) + 10 platform scenarios | 7 ported scenarios × 2 transports + async round-trips + 10 platform smokes (1 documented skip) |

**The contract the clients build from is the server's own**: the eleven protos under [`server/proto/mmp/v1/`](../server/proto/mmp/v1/), the REST reference and problem-slug registry under [`server/docs/api/`](../server/docs/api/), and the two Rust wire crates under `server/src/`. A wire change on the server side reaches every client immediately, and `clients-ci` proves them against a server built from the same commit.

## Choosing a gRPC service

Use `mmp.v1.ServerApiService` as the canonical gRPC surface for new work.
The generated `ServerApiClient` calls it over gRPC. Existing clients can keep
using the [eight older typed services](../server/docs/api/grpc.md#services).
Their method sets are frozen. Server retains their methods and fields and
continues to fix defects. No removal date is set.

## Server 1.6 clients

The client packages **1.6.0** target **Server 1.6.0** and declare support
for Server minors **1.6 and 1.5**, as recorded in
[`compatibility.json`](compatibility.json). Rust checkout builds use the 1.6.0
wire crates from the adjacent Server tree.
The complete API carries semantic bindings as JSON. Server 1.5.2 accepts endpoint
dimensions from 64 through 4,096, including Lens at 768; Server 1.5.1 accepts
1,024 for semantic indexing. See the [inference guide](../server/docs/guides/inference-endpoints.md).
The earlier 1.5.0 packages remain available, and 1.4.0 packages retain their
Server 1.4/1.3 range. See the
[1.5 compatibility and upgrade guide](../server/docs/guides/server-1.5.md).

## Installation and publication

Registry availability for the **1.6.0** release, checked on **2026-12-09 UTC**.

| Service | Language | Registry package | 1.6.0 status | Installation guide |
|---|---|---|---|---|
| Server | Rust | [munarium-client on crates.io](https://crates.io/crates/munarium-client/1.6.0) | Verified | [Rust](rust/README.md#install) |
| Server | Python | [munarium-client on PyPI](https://pypi.org/project/munarium-client/1.6.0/) | Verified | [Python](python/README.md#install) |
| Server | .NET | [Ioka.Munarium.Client on NuGet](https://www.nuget.org/packages/Ioka.Munarium.Client/1.6.0) | Verified | [.NET](dotnet/README.md#install) |
| Server | Java | [io.ioka.munarium:munarium-client on Maven Central](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-client/1.6.0) | Verified | [Java](java/README.md#install) |
| Matrix | Python | [munarium-matrix on PyPI](https://pypi.org/project/munarium-matrix/1.6.0/) | Verified | |
| Matrix | .NET | [Ioka.Munarium.Matrix.Client on NuGet](https://www.nuget.org/packages/Ioka.Munarium.Matrix.Client/1.6.0) | Verified | |
| Matrix | Java | [io.ioka.munarium:munarium-matrix-client on Maven Central](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-matrix-client/1.6.0) | Verified | |

The first public Server client release was **1.1.0** on 2026-09-15. The
**1.1.1** release added the Rust package README, with no API changes.
The Server Rust client's wire dependencies are published as
[munarium-proto 1.6.0](https://crates.io/crates/munarium-proto/1.6.0) and
[munarium-api-types 1.6.0](https://crates.io/crates/munarium-api-types/1.6.0).
[`compatibility.json`](compatibility.json) records source versions and supported services.
Published 1.4.0 clients retain their Server 1.4/1.3 range. Historical 1.1.1
clients retain Server 1.2/1.1 compatibility.

Installing from a registry is the normal path. Each language README also shows
installation from a complete checkout (Python local installs, .NET project
references, Rust path dependencies and Java Gradle composite builds); record the
commit for reproducibility. Server client builds from a checkout need the
sibling `server/` tree for wire types or protobufs.

The `server-crates-v1.6.0` and `clients-v1.6.0` tags identify Server source
`958c8df42f5b599f53d9d729ab720c43bbe0c209`. The [Matrix clients](../matrix/clients/README.md)
were published from revision `6c1a506859f5e3fb2a67d5980fef319e44c227fd`,
tagged `matrix-clients-v1.6.0`.

The original publisher released the 1.5.0 packages on 2026-12-05 through its
manual `publish.yml` workflow. See [clients/release-tools/](release-tools/README.md)
for the workflow source and offline planner.
[`release.json`](release.json) describes the `server-crates` and
`server-clients` families. Publish the wire crates first, then the clients.
Each family uses its tag on a verified merged source commit:
`server-crates-v1.5.0` and `clients-v1.5.0` both identify
`d4e07ecbdcf2cfa5e8d98fbbc00cef86e1d5898a`. The 1.5.0
[wire-crate run](https://github.com/iokaio/munarium-clients-publish/actions/runs/47480406680)
and [four-language client run](https://github.com/iokaio/munarium-clients-publish/actions/runs/47480784685)
each followed a passing rehearsal and passed preflight, package builds/tests,
artifact checks and registry uploads. The 1.4.0 packages used
`server-crates-v1.4.0` and `clients-v1.4.0` on
`25012c22087fbaa8ce29ddd68d2880d6e9499b1c`; their
[wire-crate run](https://github.com/iokaio/munarium-clients-publish/actions/runs/38011715153)
and [four-language client run](https://github.com/iokaio/munarium-clients-publish/actions/runs/38012059123)
passed preflight, package builds/tests, artifact checks and registry uploads.
Each publishing run requires the `release` environment approval. Rehearsals
leave every registry unticked; real uploads run from the publishing repository's
`main` after every selected build passes and skip versions already published.
Versions come from the source manifests, checked against `compatibility.json`.

The historical `clientbuild.yml` workflow has been retired; the maintainer must
remove its registry trusted-publisher registrations. It was not used for 1.4.0
or 1.5.0. Since 1.2.0, Matrix clients have used separate release tags.
The [Matrix release tags and publishing workflow](../docs/monorepo.md#what-has-not-moved-yet)
remain in their original repositories.

## Compatibility

**[`compatibility.json`](compatibility.json) is the authoritative compatibility record.**
Each Clients minor release supports the current Server
minor and the one before it (N and N-1); a breaking MMP wire change bumps the contract major, and
Server serves both majors for one Server minor release so Clients can move without a flag day;
Client and Server compatibility is defined by that record. For the 1.3.0 release,
the four Server client package versions are aligned with Server 1.3.0 for clarity.
`clients/check_compatibility.py` fails CI if `compatibility.json`'s recorded version for a
language ever drifts from what that language's own manifest declares.

The four prepared Server client packages are **1.6.0**, targeting **Server 1.6.0**,
with supported Server minors **1.6 and 1.5** recorded in
`compatibility.json`.
`ServerApiClient` provides every documented operation over REST and native gRPC,
including vocabulary, answers, source references and streaming turns. Read the
[Server 1.2 guide](docs/guides/server-1.2.md) for language examples. Existing typed
`MunariumClient` planes retain their Server 1.1 baseline and historical transport
limitations; the complete API client closes those gaps on Server 1.2. Matrix
client compatibility is recorded in
[matrix/clients](../matrix/clients/README.md#compatibility).

In the source clients, read `model_context` on the session completion and
`shortened_stages` on the turn. Java exposes `modelContext` and
`shortenedStages`, and .NET exposes `ModelContext` and `ShortenedStages`.
Older servers may omit these fields. The complete API clients carry the
[answer and search fields](../server/docs/api/rest.md#questions-passages-and-citations)
in the JSON response.

For Server's [platform authority profile](../server/docs/reference/platform-stage1.md), the
complete API clients accept application-configured mTLS transports. Use Python's
`http_client=` or `channel=`, Rust's `rest_with_client` or `grpc_with_channel`, .NET's
`Rest(options, HttpClient)` or `Grpc(options, GrpcChannel)`, and Java's
`ServerApiClient(options, HttpClient)` or `ServerApiClient(options, ManagedChannel)`.
Configure the private CA, hostname verification and client certificate on that
transport; disable HTTP redirects. The caller retains ownership and closes it after
the API client. Rust takes a transport handle that can be cloned. Default constructors
retain existing behavior. A client certificate authenticates the peer; governance
still requires the separately signed, enrolled operator attestation.

Integer JSON fields retain their numeric wire format. The
[wire inventory and evolution policy](../server/docs/reference/wire-compatibility.md)
records their exact ranges and the offline boundary fixtures. Python validates
sequence, watermark, byte-length and counter models as unsigned 64-bit integers;
float, boolean and string coercions are rejected for those fields. Java's typed
facade uses nonnegative `long` for these unsigned quantities and rejects decoded
gRPC values above `Long.MAX_VALUE`; the complete API's raw Jackson JSON nodes
retain the full unsigned range. JSON integer fields do not accept fractional
or string values as a substitute. Browser callers need a lossless JSON parser
for values above `2^53 - 1`.

| Server version | Client-visible behavior |
|---|---|
| 1.0 | Existing cloud providers and the baseline MMP 1 operations, subject to the transport gaps below |
| 1.1.0 | Adds named Ollama configurations, credential-free local endpoints, completion, embedding, and named health checks through the existing provider fields |
| 1.1.1 | An allowed session model override controls both query expansion and completion; invalid/disallowed overrides are rejected before expansion calls a provider |
| 1.2.0 (published) | Complete named API on both transports, collection vocabulary generation/management, checked narrative answers and pinned file locations |
| 1.2.1 (published) | 121 named operations, including collection queries, publication governance and original-reference authorization; Server selects governed passages and explains the files, while the ingesting application serves originals |

Without an override, each task retains its configured model. Nonempty overrides on retrieval-only turns are rejected. Higher tiers can now increase expansion cost as well as completion cost. Use the [Server 1.2 guide](docs/guides/server-1.2.md) for current integration and the [Server 1.1.1 alignment guide](docs/guides/server-1.1.1.md) for historical qualification. Compatibility with Server 1.1 does not backport the complete API or the 1.2.1 governance operations.


All four expose the same **ten planes** and encode the same invariants. The
original six — `commands`, `query`, `ingest`, `retrieval`, `runbooks`,
`providers` — grew with the server's platform surface, and four planes
joined them:

This section describes the existing typed `MunariumClient` facade. Operations
marked REST-only here are available over gRPC through the complete
`ServerApiClient` in Server 1.2; its JSON payloads also preserve values that
older protobuf messages could not distinguish from absence.

- **`sessions`** — multiturn retrieval sessions over a runbook's
  access-permitted collections, including the SSE streaming turn.
- **`tokens`** — mint/audit/revoke the short-lived end-user capability JWTs
  (mgmt role; not the bearer the client itself authenticates with).
- **`reports`** — nine management reports over the interactions audit
  trail, plus the evidence-hierarchy and Matrix-plane views
  (mgmt role, REST-only).
- **`authoring`** — guided runbook authoring: pattern catalog, drafts,
  validation, AI assist, hash-manifested export, apply (REST-only).

**Per-call token budgets.** Every client carries the REST-only pair over the
server's `GET`/`POST /v1/max-tokens` (read the eight per-call `max_tokens`
ceilings; replace them as a whole — no partial update): Rust `max_tokens` /
`replace_max_tokens`, Python the same on both surfaces, .NET `GetMaxTokensAsync`
/ `ReplaceMaxTokensAsync`, Java `maxTokens` / `replaceMaxTokens` on both planes.
Guide: [docs/guides/providers.md](docs/guides/providers.md); server reference:
[server/docs/tokenbudgets.md](../server/docs/tokenbudgets.md).

**The evidence read plane.** Every client carries an
**evidence read plane** — `evidence.get(id)` for the manifest and
`evidence.rows(id, from, limit)` for a bounded, audited window over the sealed
rows. A page with a missing field fails the read. Two helpers read or count a
whole table and check the page sequence. The helpers are `all_evidence_rows` /
`count_evidence_rows` in Rust, `all_rows` / `count_rows` in Python,
`AllRowsAsync` / `CountRowsAsync` in .NET and `allEvidenceRows` /
`countEvidenceRows` in Java. REST-only in v1; the gRPC transports raise the
typed `Unsupported` error rather than pretending. Guide:
[docs/guides/evidence.md](docs/guides/evidence.md#read-or-count-a-whole-table).

Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
error. During a rolling upgrade, one read can mix pages from old and new
replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
every replica.

**Sealing requires actual provenance.** The existing typed evidence facade is
read-only. The complete `ServerApiClient` exposes the Server's authenticated
sealing operation on both transports; callers must supply manifests for work
they actually performed. For readers, an answer cites
`[evidence/<id>#<row>]`, and the application resolves that citation to show a
reader what the number was computed from. Access is checked per artifact
against the **session's** clearance, not the sealer's — expect
`evidence-forbidden` (403), `evidence-expired` (410, retention purged the
bytes and the citation was real) and `evidence-not-committed` (409).

The manifest comes back as a raw JSON value in every language
(`serde_json::Value`, `dict`, `JsonElement`, `JsonNode`) rather than a
hand-written mirror. It is defined by the cross-tree contract
([Matrix contract](../matrix/contract/evidence-manifest.schema.json))
and returned verbatim; a
mirror per language would be four more definitions of a schema these clients
do not own, and the first thing to drift when the contract adds an optional
field.

**Connector origin.** Every client carries the connector
`origin` block on `Claim` and on the propose input (`ClaimOrigin`), on both
transports, and each ports the server's `ledger.origin-round-trips` scenario
(Rust inherits it verbatim). The block is optional and `null`/absent on every
model-extracted claim; a connector — Munarium Matrix — sets it, nothing else
should.

The invariants:

1. **Disputed ≠ error.** A gate-blocked claim returns SUCCESS with
   `is_disputed` + findings (governance records, never drops).
2. **Head conflicts are normal.** Each client ships a
   `propose_claim_with_retry` write loop: re-read → rebuild → retry, fresh
   idempotency key per attempt.
3. **One pin bounds everything.** `as_of_seq` threads through every query;
   digests are rebuilt under a pin, never served stored.
4. **Every retrieval answer carries a ProvenanceEnvelope** — a required,
   non-optional member.
5. **Append-only.** No update/delete methods against ledger data;
   corrections name `supersedes_id` explicitly. (The one DELETE on the whole
   surface is `authoring.delete_draft` — workspace cleanup, never canon.)
6. **Idempotency keys** auto-generate per command and are caller-overridable.
   Source uploads take a replayable chunk **source** (a factory, not a
   stream), so the transports retry transient failures for you — safe because
   uploads are idempotent by content address. A one-shot iterator is a typed
   error, not a silent empty upload on the second attempt.
7. **Commands are never auto-retried once the request may have been
   delivered.** The server records an idempotency key only AFTER a command
   completes, so a retry that overtakes an in-flight attempt would execute it
   twice. Reads retry any transient failure; commands re-send the SAME
   idempotency key in exactly two cases — the request provably never left
   (a connect-phase failure on REST: refused, DNS, TLS handshake, connect
   timeout) or the server answered the typed `overloaded` (shed BEFORE
   executing). A transient 502/504 from a gateway is NOT one of them: the
   command may still be executing upstream, so it surfaces to you. On gRPC
   no transport failure is provably undelivered (a failed reconnect and a
   broken established stream both read UNAVAILABLE), so commands there
   re-send only on the typed `overloaded` — never on any transport failure.
   The rule is identical in all four clients. Everything else surfaces to
   you — and a session **turn** is never retried and never deadlined,
   because it spends provider tokens a client-side abort cannot stop.
8. **Governance enums decode fail-closed.** An unknown or unset claim status,
   severity, or provenance on the gRPC wire decodes as the CONSERVATIVE value
   (`disputed` / `block` / `emergent`), so a tag this client build cannot name
   can never read as "the gates passed".
   Java and .NET retain raw REST status strings; their `isDisputed` /
   `IsDisputed` helpers return false only for explicit `accepted`. An unknown,
   empty or null status therefore remains disputed.
9. **Typed errors keyed on the problem-slug registry**
   (errors.md) on both transports — no
   English message text is ever parsed.

## Quickstarts

Every snippet sets a `uid` — the acting end-user id, stamped into audit
records — because the server **requires one by default**
(`MUNARIUM_REQUIRE_UID=true`): a call without it draws the typed `uid-required`
error, so treat `uid` as part of connecting, not an extra.

### Connect to a Server with a private CA

Server 1.6 starts its REST and gRPC listeners with TLS by default. Use an
`https://` URL whose host appears on the Server certificate. If the Server
uses a private CA, pass its PEM CA bundle to the SDK. A bare host and port
use TLS, and the SDK accepts the URL scheme in any case. For a certificate set
from `munarium-server tls-init`, pass the generated `ca.crt`.

| SDK | Connection option |
|---|---|
| Rust | `MunariumClientOptions::new(url).with_ca_bundle_file("ca.crt")` |
| Python | `ClientOptions(url, ca_bundle_file="ca.crt")` |
| .NET | `new MunariumClientOptions { Endpoint = url, CaBundleFile = "ca.crt" }` |
| Java | `MunariumClientOptions.of(url).withCaBundleFile(Path.of("ca.crt"))` |

The bundle adds trust anchors to the SDK-owned REST and gRPC connections.
The SDK verifies both the certificate chain and the host name. Configure
trust on the transport itself when supplying a caller-owned client or
channel. For local plaintext testing, start Server with
`MUNARIUM_TLS=disabled` and use explicit `http://` URLs like the examples
below. [Server deployment guide](../server/README.md)

When a client refuses the certificate, it raises its transport error and sends
no request. All four SDKs use these messages for certificate failures:

| Message | What to check |
|---|---|
| `server certificate verification failed: the authority is untrusted` | Pass the PEM bundle of the CA that issued the Server's current certificate. |
| `server certificate verification failed: the host name does not match` | Use a host name or address that the Server certificate lists. |
| `server certificate verification failed` | The library reported another cause, such as an expired certificate, or no cause. Check the certificate's dates and its issuer. |

.NET can report both causes in one message. If the TLS library identifies
a certificate failure without a recognized reason, the message omits the
cause. A transport that reports only a connection failure cannot identify
a certificate problem. Handle the transport error by type in code.

**Rust**

```rust
use munarium_client::{MunariumClient, MunariumClientOptions};

let client = MunariumClient::rest(
    MunariumClientOptions::new("http://127.0.0.1:8080").token("devtoken").uid("user-1"))?;
let v = client.commands.create_version(Default::default(), None).await?;
let head = client.query.head(&v.version_id).await?;
```

**Python**

```python
from munarium_client import MunariumClient, ClientOptions

client = MunariumClient.rest(
    ClientOptions("http://127.0.0.1:8080", token="devtoken", uid="user-1"))
v = client.commands.create_version()
outcome = client.commands.propose_claim(v, subject="hero", key="eyes", value="green")
```

**.NET**

```csharp
using Ioka.Munarium.Client;

await using var client = MunariumClient.Rest(new MunariumClientOptions
    { Endpoint = "http://127.0.0.1:8080", Token = "devtoken", Uid = "user-1" });
var v = await client.Commands.CreateVersionAsync();
var head = await client.Query.HeadAsync(v);
```

**Java**

```java
import io.ioka.munarium.client.*;
import io.ioka.munarium.client.model.Ledger;

try (var client = MunariumClient.rest(
        MunariumClientOptions.of("http://127.0.0.1:8080")
                .withToken("devtoken").withUid("user-1"))) {
    String v = client.commands.createVersion();
    var outcome = client.commands.proposeClaim(
            v, Ledger.ClaimInput.fact("hero", "eyes", "green"), null, null);
}
```

## Guides

Per-plane usage guides with snippets in all four languages live under
[docs/guides/](docs/guides/):

- [write-loop.md](docs/guides/write-loop.md) — expected_head, the retry
  helper, idempotency keys, disputed-is-success
- [pins.md](docs/guides/pins.md) — point-in-time reads, one pin bounds all
  stores, supersession
- [ingest.md](docs/guides/ingest.md) — streamed content-addressed uploads +
  ingest events
- [ingest-v2.md](docs/guides/ingest-v2.md) — the file/batch plane,
  collection auto-binding, and bulk upload sessions
- [retrieval.md](docs/guides/retrieval.md) — hybrid search and rendering the
  ProvenanceEnvelope
- [Python evidence packages](python/README.md#evidence-packages) — export and
  verify checked answers, citations and sealed Matrix results, with optional Office files
- [runbooks.md](docs/guides/runbooks.md) — shapes, runbook runs, the approve
  flow
- [sessions.md](docs/guides/sessions.md) — multiturn sessions, streaming
  turns, model overrides, transcripts
- [providers.md](docs/guides/providers.md) — the BYOK provider gateway
- [tokens-and-reports.md](docs/guides/tokens-and-reports.md) — capability
  JWTs, the uid contract, and management reports including console actions
  and inference
- [authoring.md](docs/guides/authoring.md) — guided runbook authoring, from
  pattern to hosted

## Certified answers

Use the complete Server API over REST or gRPC in each client to enable
a collection, list candidates, read a record, certify it or withdraw it.
The [walkthrough](../server/docs/guides/certified-answers.md) gives the
request bodies. Pass `decline_certified` to request a fresh answer. Check
`certification` on a query or inside the turn completion for the review
ID and date. Upgrade the Server before sending the new option. An absent
review operation on an older replica is an error.

## Review queue

Use `ServerApiClient` with REST or gRPC and a named reviewer. Check
`server.review.1` in the capability report before enabling a review UI.
The [review API](../server/docs/api/rest.md#review-queue) defines credentials,
filters, decision codes and the subjects available with each credential.

| Operation | Rust and Python | .NET | Java |
|---|---|---|---|
| List | `list_reviews` | `ListReviewsAsync` | `listReviews` |
| Read an item and history | `get_review` | `GetReviewAsync` | `getReview` |
| Append an action | `change_review` | `ChangeReviewAsync` | `changeReview` |

Pass filters as query parameters and copy `next_cursor` to `cursor` with
the same identity and filters until it is null. Supply the returned item
`id` as a path parameter. For example, send
`{"action":"assign","expected_head":0}` with a new idempotency key to
take an untouched item. Use the returned `head` for the next action.
Keep the same key and body for a transport retry. On `head-conflict` read
the item again and ask the reviewer to reconsider. If an item becomes
unavailable, discard any cached subject and history. Show the recorded
`author_kind` and `actor_kind` alongside the names. A missing kind is
unknown. Only two distinct capability identities can yield
`separation_checked: true`.

## Answer feedback and vocabulary proposals

Use the complete `ServerApiClient` on REST or gRPC with a named uid. The
[Server contract](../server/docs/api/rest.md#answer-feedback-and-vocabulary-proposals)
defines request bodies, collection access, limits, corrections and withdrawals.

| Operation | Rust and Python | .NET | Java |
|---|---|---|---|
| Flag a turn | `create_answer_feedback` | `CreateAnswerFeedbackAsync` | `createAnswerFeedback` |
| Read flags | `list_answer_feedback` | `ListAnswerFeedbackAsync` | `listAnswerFeedback` |
| Suggest vocabulary | `create_vocabulary_proposal` | `CreateVocabularyProposalAsync` | `createVocabularyProposal` |
| Read proposals | `list_vocabulary_proposals` | `ListVocabularyProposalsAsync` | `listVocabularyProposals` |

Supply a stable idempotency key on the request when retrying a create.
Reuse it only with the same body, uid and protocol. For lists, pass the
returned `next_after` as `after` until it is null. A bare HTTP 404 or gRPC
`UNIMPLEMENTED` from an older Server produces an unexpected-server error
with the detail “Server does not provide this route”. A Server problem
with type `not-found` still identifies a missing or unavailable target.

## Existing typed-facade transport limitations

The documented Server operations are available through `ServerApiClient`
on REST and gRPC, including Datastore administration, budget reports and
streaming turns. The [generated catalog](server-api.json) is authoritative.
The historical typed `MunariumClient` facade still raises `Unsupported` for
the following gRPC calls; use the corresponding complete API client method:

- **`sessions.turn_stream`** — use `ServerApiService/TurnStream`.
- **The four bulk-upload session routes** (open/chunk/status/complete) and
  **`ingest.get_source`**.
- **`query.findings`** (QueryService has no findings RPC).
- **Chronology-rules** put/get on the runbooks plane.
- **`providers.list`** (the free `GET /v1/providers` disclosure) and
  **`health_ai`** (the live nine-model cloud-default probe; named Ollama health uses the provider health operation on either transport).
- **`providers.max_tokens` / `providers.replace_max_tokens`** (`GET`/`POST /v1/max-tokens`, the per-call output-token ceilings read and
  replaced as a whole — an operator setting beside the provider configs).
- **The entire reports plane** (all nine — AdminService.Usage is declared
  but UNIMPLEMENTED, so the clients don't pretend).
- **The entire authoring plane**.
- **Index builds**.
- **`server_version()`** (`GET /version` is a REST meta route; use server
  reflection on gRPC).

**proto3 zero sentinels**: explicitly-zero `as_of_seq`/`limit`/`top_k`/
`fact_limit`/`budget_tokens`/`max_tokens`/counter `budget`/token `ttl_secs`
and `confidence`/`temperature` of 0.0 cannot ride the older typed gRPC messages and are
rejected with a typed invalid-input error (REST carries them faithfully).
The same applies to an **explicit empty list** where REST and proto3
disagree about what "empty" means: `collections: []` on an ingest file
(REST: bind to nothing; proto3 empty = matcher auto-bind) and
`runbook_refs: []` on a token mint (REST: no runbook allowed; proto3 empty
= any runbook) are refused on gRPC with the typed invalid-input error.
Omit the field (`None`/`null`/`Option::None`) or use REST.

**gRPC ABORTED without details**: the server answers `ABORTED` for both a
head conflict (reason `head-conflict`) and a held run lock (reason
`run-locked`); the clients tell them apart by the `google.rpc.ErrorInfo`
detail in `grpc-status-details-bin`. When an intermediary strips that
detail, an `ABORTED` decodes as a head conflict with `expected`/`actual`
0/0 — a run-lock rejection is then indistinguishable from a head conflict
(the write loop re-reads the head and retries; a held lock keeps
conflicting until it clears). Identical in all four clients; the REST
problem+json body never has this ambiguity.

Server REST responses include `Retry-After`: 429 rate limits use 60 seconds,
except daily caps, which use the time to the next UTC midnight. Load shedding
returns 503 `overloaded` with a one-second hint. Both gRPC surfaces carry
the same delay in `google.rpc.RetryInfo` alongside `ErrorInfo`. Inspect the
typed error's delay using Rust `retry_after()`, Python `retry_after` (seconds),
.NET `RetryAfter` or Java `retryAfter()`. Rust uses the overload delay for
retries but returns `Overloaded` directly, without exposing that delay on
the error. A held run lock has no delay.

For a retry permitted by rule 7, the SDK waits for the longer of the Server
delay and its usual jittered backoff. The four clients set timeouts per
attempt. If the wait exceeds that timeout, the SDK returns the error
immediately. Deadline-exempt uploads have no attempt limit on
the wait. Java gRPC also checks the remaining context deadline. Caller
cancellation still applies. Missing, malformed, negative and greater-than-one-day
delays leave the usual backoff in place. A day covers the longest Server
window. Older Servers may omit `RetryInfo`. Older clients ignore the extra
detail. Rate limits, daily caps and held locks always return to the caller.
Turns, provider calls and the complete `ServerApiClient` remain single-send.

Upload ceiling: `PUT /v1/sources` and the gRPC `PutSource` accept one document
up to `document.bytes` of `GET /v1/limits`: **256 MiB** before Server 1.7.3 and
with the PostgreSQL store, otherwise **1 GiB** by default. The chunk helpers
frame at 1 MiB so no single message approaches the gRPC limit. One request of the
file, batch and bulk ingest planes takes at most **5,000 files**, and **500**
before Server 1.7.3. The clients refuse a list of more than 5,000 files
before they send it.

## Development

After changing a Server endpoint or proto, run
`python server/tools/gate_catalog.py regenerate` from the repository root.
The [generation order and check](../server/docs/guides/validation.md#regenerate-the-server-api-files)
cover the four Server API clients, their shared catalog, the committed
Python stubs and the OpenAPI models. See the guides for
[Python](python/README.md#openapi-models-in-this-checkout),
[Rust](rust/README.md#openapi-models-in-this-checkout),
[.NET](dotnet/README.md#openapi-models-in-this-checkout) and
[Java](java/README.md#openapi-models-in-this-checkout) for the types retained
by each client and how they handle new fields and enum values.

CI: [clients-ci.yml](../.github/workflows/clients-ci.yml) — lint/type/unit gates per
language, then the full `{rust, python, dotnet, java} × {rest, grpc}` conformance matrix
against a Server built from the same commit. The full suites use Server's
explicit plaintext opt-out. The operator-route scenarios also run against a
TLS Server with a private CA generated by `tls-init`. They exercise the right
host and bundle, an untrusted certificate, and a wrong host at the same listener.

On both listeners, each operator suite also checks [1,001 sealed evidence
rows](docs/concepts/conformance-as-spec.md#sealed-evidence-across-pages).
It reads and counts the table with the typed REST helpers and compares the
same rows over gRPC through `ServerApiClient`.

Two stdlib checks run first in CI and take a second locally, all from this directory:
`python3 check_compatibility.py` (`compatibility.json` matches every client manifest) and
`python3 check_license.py` (every manifest says Apache-2.0; every Ioka-authored source
file carries `SPDX-License-Identifier: Apache-2.0` on its first line — protoc output and
Gradle's wrapper are the named exemptions; every `LICENSE` copy is the canonical text and
every `NOTICE` copy matches the root one; nothing under `clients/` names the retired
proprietary identifier). The same script then scans each language's built package in its
CI job — wheel and sdist, nupkg, jar, and `cargo package --list` — for the license files,
the Apache-2.0 metadata, and anything that is not this tree's own: the proof that a
published package carries no server material.

Run each command below separately from the repository root. First start a
Munarium Server built from [server/](../server/) with `MUNARIUM_TLS=disabled`,
REST on 18080, gRPC on 15051, and static tokens `devtoken` (rw) and `devmgmt`
(mgmt) for the same tenant.

```bash

(cd clients/rust && cargo run -p munarium-client-conformance -- \
  --rest http://127.0.0.1:18080 --grpc http://127.0.0.1:15051 \
  --token devtoken --mgmt-token devmgmt --smoke)
(cd clients/python && MUNARIUM_REST_URL=http://127.0.0.1:18080 \
  MUNARIUM_GRPC_URL=http://127.0.0.1:15051 MUNARIUM_TOKEN=devtoken \
  MUNARIUM_MGMT_TOKEN=devmgmt pytest conformance)
(cd clients/dotnet && MUNARIUM_REST_URL=http://127.0.0.1:18080 \
  MUNARIUM_GRPC_URL=http://127.0.0.1:15051 MUNARIUM_TOKEN=devtoken \
  MUNARIUM_MGMT_TOKEN=devmgmt dotnet test tests/Ioka.Munarium.Client.Conformance)
(cd clients/java && MUNARIUM_REST_URL=http://127.0.0.1:18080 \
  MUNARIUM_GRPC_URL=http://127.0.0.1:15051 MUNARIUM_TOKEN=devtoken \
  MUNARIUM_MGMT_TOKEN=devmgmt ./gradlew conformanceTest)
```


## Trying it

Run a server from [server/](../server/) — `docker compose up --build` is the whole
evaluation — and point any client at it. Without a server you can still run every offline
unit test in every language here, and the conformance scenarios against a local server
build (above).

To exercise 64-, 768- and 4,096-dimension inference bindings in the Python REST and gRPC
conformance suite, enable inference on the disposable Server and set
`MUNARIUM_SEMANTIC_ENDPOINT` to a disposable OpenAI-compatible fixture that
advertises `fixture-64`, `fixture-768` and `fixture-4096` and returns matching
embeddings. The suite skips those checks when the endpoint is unset. The repository's
[`semantic_stub.py`](../server/deploy/publication/semantic_stub.py) implements
that fixture; bind it to loopback or an isolated test network.

Questions go to GitHub Discussions, defects to Issues, and suspected
vulnerabilities to the private channel [SECURITY.md](../SECURITY.md) names; the support
boundary is [SUPPORT.md](../SUPPORT.md).

## Multi-collection answers

When a [runbook opts in](../server/docs/guides/multi-collection.md), read
`completion.multi_collection` in Python or Rust, `Completion.MultiCollection`
in .NET or `completion().multiCollection()` in Java. REST and gRPC return
statement citations and verified pairs of quotations. Older Servers omit
the report. An empty conflict list cannot establish agreement.

For a [single question](../server/docs/guides/multi-collection.md#ask-a-single-question),
set `multi_collection` to true in the JSON body of the `query_collections` or
`compose_answer` operation of `ServerApiClient`, over REST or gRPC.
The generated models have the field in the request and the report in the response.
Servers before 1.7.3 refuse the field.

## Statement support

Runbook authors can [enable statement support](../server/docs/guides/statement-support.md).
Read the warning there first. `supported` is a score, not a check of the statement.
A completing turn may carry `completion.statement_support` in Python and Rust,
`Completion.StatementSupport` in .NET or `completion().statementSupport()` in
Java. Handle absence on older Servers or when checking is off. Offsets count
UTF-8 bytes. Older clients can still make the same calls but may ignore the
receipt. A strict refusal is a failed turn response on every client.
