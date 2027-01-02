# APIs and common tasks

Part of the [agent documentation](README.md). Describes published Server 1.6.0. The commands
below are taken from [getting started](../../server/docs/guides/getting-started.md) and the
[platform walkthrough](../../server/docs/guides/platform-features.md), rewritten for `curl`. For
anything not shown here, use the [REST route map](../../server/docs/api/rest.md) or the
[OpenAPI document](../../server/docs/api/openapi.json); do not guess a route.

## Entry points

| Plane | Address | Use |
|---|---|---|
| REST | `https://<host>:8080/v1/...` and `/v1.2/...` | JSON. Errors are `application/problem+json` |
| gRPC | `<host>:50051` (TLS), package `mmp.v1` | The same operations. `ServerApiService` covers every documented REST operation |
| MCP | `POST https://<host>:8080/mcp` | Off by default. Server 1.7 source also supports named sets at `/mcp/{set}`, including [Code Mode, compiled by default and disabled per tenant](../../server/docs/ops/code-mode.md). See [integrations.md](integrations.md) |
| Unauthenticated | `GET /healthz`, `/readyz`, `/version`, `/openapi.json`, `/docs` | Health, version, API description |

gRPC services, defined in `server/proto/mmp/v1/`: `CommandService`, `QueryService`,
`IngestService`, `RetrievalService`, `RunbookService`, `SessionService`, `ProviderService`,
`AdminService` and `ServerApiService`.

## Headers

| Header (REST) | gRPC metadata | When |
|---|---|---|
| `Authorization: Bearer <token>` | `authorization` | Every `/v1` and `/v1.2` request. The token selects the tenant |
| `X-Munarium-Uid: <uid>` | `munarium-uid` | Every `/v1` and `/v1.2` request. With a capability token it may be omitted, and if present must equal the token's subject |
| `Idempotency-Key: <unique>` | see [grpc.md](../../server/docs/api/grpc.md) | Required on core ledger writes: versions, claims, events, promises, anchors, counters. Use a new key for each distinct write and the same key to retry one |
| `Content-Type: text/yaml` | | When applying a shape, runbook or provider configuration as YAML |

Two kinds of credential exist. A **static token** maps to a tenant and a role (`rw`, `ro` or
`mgmt`) and is for services and operators. A **capability token** is short-lived, carries an
access level, compartments and scopes, and is for calls made on behalf of an end user.

## Errors

A failure is a problem document with a stable slug, an HTTP status and a matching gRPC code.
Branch on the slug, not on message text. Common ones: `uid-required` (400), `uid-mismatch`
(403), `overloaded` (503, retry after the `Retry-After` interval), `session-not-open` (409).
The full list is the [error registry](../../server/docs/api/errors.md).

A write that returns success may still carry a claim with status `disputed`. That is the
governance record working, not an error. Check the status.

## Common tasks

Set these first. The token is the one registered in `MUNARIUM_STATIC_TOKENS`.

```console
BASE=https://127.0.0.1:8080
CA=munarium-tls/ca.crt
AUTH="Authorization: Bearer $MUNARIUM_API_TOKEN"
UID_H="X-Munarium-Uid: user-1"
```

### Check that the Server is ready

```console
curl --cacert "$CA" -fsS $BASE/readyz
curl --cacert "$CA" -fsS $BASE/version
```

### Write and read a fact

```console
curl --cacert "$CA" -fsS -X POST $BASE/v1/versions -H "$AUTH" -H "$UID_H" \
  -H "Idempotency-Key: $(uuidgen)" -H "Content-Type: application/json" -d '{}'
# -> {"version_id": "..."}

curl --cacert "$CA" -fsS -X POST $BASE/v1/versions/$VERSION_ID/claims -H "$AUTH" -H "$UID_H" \
  -H "Idempotency-Key: $(uuidgen)" -H "Content-Type: application/json" \
  -d '{"claim_type":"fact","subject":"starter","key":"purpose","value":"corpus evaluation"}'

curl --cacert "$CA" -fsS $BASE/v1/versions/$VERSION_ID/facts -H "$AUTH" -H "$UID_H"
```

Add `?as_of_seq=<n>` to the facts read for a point-in-time view.

### Declare a collection: apply a shape, then a runbook

`starter-shape.yaml`:

```yaml
apiVersion: munarium.ioka.io/v1
kind: Shape
metadata: { name: starter-documents, version: 1 }
spec:
  chunking: { strategy: para@1, max_chars: 800 }
  indexing: { rrf_k: 60, candidate_n: 50 }
```

`starter-runbook.yaml`:

```yaml
apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: { name: starter, version: 1 }
spec:
  sources: { prefix: "starter/" }
  collections:
    - name: starter-documents
      shape: starter-documents@1
      accessLevel: 0
      sources: { filenamePrefix: "starter/", mediaTypes: [text/plain] }
  retrieval: { topK: 4, rrfK: 60, candidateN: 50 }
  steps:
    - resolveSources: {}
    - buildIndex: {}
    - verify: {}
    - cutover: { approval: required }
    - retireOld: { keep_versions: 2 }
```

These are teaching values for a tiny corpus. Size a real one with the
[retrieval sizing guide](../../server/docs/guides/retrieval-sizing.md).

```console
curl --cacert "$CA" -fsS -X POST $BASE/v1/shapes -H "$AUTH" -H "$UID_H" \
  -H "Content-Type: text/yaml" --data-binary @starter-shape.yaml

curl --cacert "$CA" -fsS -X POST $BASE/v1/runbooks/validate -H "$AUTH" -H "$UID_H" \
  -H "Content-Type: text/yaml" --data-binary @starter-runbook.yaml
# check "valid" and "findings" before applying

curl --cacert "$CA" -fsS -X POST $BASE/v1/runbooks -H "$AUTH" -H "$UID_H" \
  -H "Content-Type: text/yaml" --data-binary @starter-runbook.yaml
```

Apply the shape first; the runbook refers to its exact version.

### Ingest a document

The content is base64. The filename decides which collection the document binds to.

```console
curl --cacert "$CA" -fsS -X POST $BASE/v1/ingest -H "$AUTH" -H "$UID_H" \
  -H "Content-Type: application/json" \
  -d "{\"filename\":\"starter/billing.txt\",\"media_type\":\"text/plain\",\"content_base64\":\"$(printf 'Invoice questions are handled by the billing team.' | base64)\"}"
# -> filename, source_id, existed, bound_to
```

Check that `bound_to` names the collection you expect. A filename outside the runbook's prefix
binds to nothing.

### Build and approve the index

```console
curl --cacert "$CA" -fsS -X POST $BASE/v1/runbooks/starter/runs -H "$AUTH" -H "$UID_H"
# -> {"run_id": "..."}

curl --cacert "$CA" -fsS $BASE/v1/runs/$RUN_ID -H "$AUTH" -H "$UID_H"
# state is "awaiting_approval"; find the step named "cutover:starter-documents"
# whose state is "awaiting_approval" and read its "ordinal"

curl --cacert "$CA" -fsS -X POST $BASE/v1/runs/$RUN_ID/steps/$ORDINAL/approve -H "$AUTH" -H "$UID_H"

curl --cacert "$CA" -fsS $BASE/v1/runs/$RUN_ID -H "$AUTH" -H "$UID_H"
# state is "done"
```

Read the ordinal from the run status every time. It changes when collections or steps change.
Approval activates a verified index; do not approve a run whose build or verify step failed.

### Ask a question

```console
curl --cacert "$CA" -fsS -X POST "$BASE/v1/runbooks/starter@1/sessions" -H "$AUTH" -H "$UID_H"
# -> {"session_id": "...", "runbook_ref": "...", "permitted_collections": [...]}

curl --cacert "$CA" -fsS -X POST $BASE/v1/sessions/$SESSION_ID/turns -H "$AUTH" -H "$UID_H" \
  -H "Content-Type: application/json" \
  -d '{"query":"Who handles invoice questions?","complete":false}'
```

With `"complete": false` the turn returns retrieval only and needs no model provider. The
response includes `hits` (each with `source_path`, `text` and `score`), `collections_searched`,
`skipped` and `envelopes`. Hits are evidence, not a generated answer. For a model-written
answer, configure a provider, add a `completion:` block to the runbook and omit
`"complete": false`; see
[getting started, step 8](../../server/docs/guides/getting-started.md#8-add-model-generated-answers-when-you-are-ready).
`POST /v1/sessions/{id}/turns/stream` returns the same turn as server-sent progress events.

### Mint a capability token for an end user

Requires a static token with the `mgmt` role and `MUNARIUM_TOKEN_SECRET` set on the Server.

```console
curl --cacert "$CA" -fsS -X POST $BASE/v1/access-tokens -H "Authorization: Bearer $MGMT_TOKEN" -H "$UID_H" \
  -H "Content-Type: application/json" \
  -d '{"uid":"alice","access_level":0,"scopes":["query"]}'
# -> {"token": "eyJ...", "jti": "tok-...", "expires_at": "..."}
```

Scopes: `query` (sessions, search, checked answers), `ingest` (file upload), `vocabulary`,
and the service scopes `findings` and `evidence`. Optional fields include `compartments`,
`runbook_refs` and `ttl_secs`. The caller then sends the token as the bearer, with the same uid.

### Other routes worth knowing

| Route | Purpose |
|---|---|
| `GET /v1/providers` | Which model providers and models are configured. Makes no provider call |
| `POST /v1.2/search` | Search one collection directly, with its vocabulary |
| `POST /v1.2/query` | Ask a question of collections; the Server selects governing documents and composes the answer. `"multi_collection": true` adds attribution and possible conflicts between collections |
| `GET /v1/reports/usage`, `/audit`, `/cost` | Management reports. `mgmt` role, PostgreSQL store only |
| `GET`, `POST /v1/max-tokens` | Read or replace the per-call output ceilings |

There is no route that deletes a collection. Physical deletion is a database administrator's
procedure: [index deletion](../../server/docs/ops/index-deletion-runbook.md).

## Prefer an SDK

In application code, use a client library instead of raw HTTP. They handle the headers, typed
errors, idempotency keys and the write-retry loop. See [integrations.md](integrations.md).
