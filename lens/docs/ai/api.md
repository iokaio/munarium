# HTTP API

This is a summary. The authoritative description, including every edge case,
is the [endpoint profile](../reference/endpoint-profile.md); the implementation
is `src/lib.rs` and the tests are `tests/reference.rs` and `tests/scaffold.rs`.
The profile is marked "proposed" until the platform hub exports it.

Base URL: `https://<host>:8787` from Lens 1.6.0, where `<host>` is a name the
listener's certificate lists; `http://<host>:8787` only when the listener sets
`LENS_TLS=disabled`, and for Lens 1.5.3 and earlier. Paths are absolute; do not
append `/v1` twice. Lens serves HTTP/1.1, over TLS with ALPN `http/1.1` by
default. A TLS port does not answer plain HTTP. In the examples, `ca.crt` is the
CA that signed the listener's certificate. There is no OpenAPI or protobuf
definition in this repository.

## Routes

| Route | Bearer when configured | Result |
|---|---|---|
| `GET /healthz` | No | 204, no body. Process liveness only. |
| `GET /readyz` | Yes | 200 with a stage report, or 503 `{"code":"backend_not_ready"}` |
| `GET /metrics` | Yes | 200 with [stage counters](../operations/serving.md#stage-metrics). Scrapers need the service bearer when configured. Older Lens versions return 404. |
| `GET /v1/models` | Yes | 200 OpenAI-style list of ready stages; empty `data` when none is ready |
| `POST /v1/embeddings` | Yes | Embedding rows |
| `POST /v1/rerank` | Yes | Scores for every document |

Authentication is `Authorization: Bearer <64 lowercase hex characters>`,
checked only when `LENS_SERVICE_BEARER_FILE` is set. A missing or wrong bearer
returns 401 `{"code":"service_auth_required"}` with `WWW-Authenticate: Bearer`
and `Cache-Control: no-store`. Unknown routes return 404 even without a bearer.

Server sends its remaining time in the optional `x-munarium-deadline-ms`
header. Lens ignores it and applies its configured queue timeout.

## Discovery

Example `GET /v1/models` response for the 1.6.0 CPU image.

```json
{"object":"list","data":[
  {"id":"gte-modernbert-base-int8","object":"model","owned_by":"munarium-lens","stage":"embedding","backend":"gte","retrieval_model":true,"dimensions":768},
  {"id":"gte-reranker-modernbert-base-int8","object":"model","owned_by":"munarium-lens","stage":"reranking","backend":"gte","retrieval_model":true}]}
```

A successful `GET /readyz` reports `"status":"ready"` and a nonempty `stages`
array. It adds `manifest_sha256` and the request `limits` for each stage,
and, from Lens 1.6.0, a top-level `version` with the running Lens release.
Read model names and limits from these routes instead of hard-coding them.

## Embeddings

Request: a JSON object with exactly `model` and `input`. `input` is a non-empty
array of strings. A bare string, `encoding_format`, `dimensions`, `user` and
any other field are refused with 400 `invalid_request`.

```sh
curl -s --cacert ca.crt -H "Content-Type: application/json" \
  -d '{"model":"gte-modernbert-base-int8","input":["An orchard grows fruit."]}' \
  https://localhost:8787/v1/embeddings
```

Response:

```json
{"object":"list","model":"gte-modernbert-base-int8",
 "data":[{"object":"embedding","index":0,"embedding":[-0.0010832535, 0.033037953]}],
 "usage":{"prompt_tokens":8,"total_tokens":8}}
```

The `embedding` array is shortened here and the `usage` numbers are
illustrative. Rows come back in input order, each with 768 values for the gte
model.

## Rerank

Request: exactly `model`, a non-empty `query` string and a non-empty
`documents` array of strings. `top_n` and `return_documents` are refused; every
document is always scored.

```sh
curl -s --cacert ca.crt -H "Content-Type: application/json" \
  -d '{"model":"gte-reranker-modernbert-base-int8","query":"What grows in an orchard?","documents":["A library lends books.","An orchard grows fruit."]}' \
  https://localhost:8787/v1/rerank
```

Example response, captured on the 1.5.3 CPU image. The response shape still applies in 1.6.0.

```json
{"model":"gte-reranker-modernbert-base-int8",
 "results":[{"index":1,"relevance_score":2.6573174},{"index":0,"relevance_score":-1.3947048}],
 "usage":{"prompt_tokens":32,"total_tokens":32}}
```

`results` holds every input index once, sorted by descending score with ties in
input order. Scores are raw logits: compare them only within one response.
Document text is not returned; map results back by `index`.

## Refusals

Refusal bodies contain a fixed `code` and no request text. Stage refusals
include `stage` (`embedding` or `reranking`). Both a 401 and a readiness
refusal omit `stage`. The first failed check determines the response.

| Status | `code` | Cause | Caller action |
|---|---|---|---|
| 401 | `service_auth_required` | Bearer missing or wrong | Fix the credential |
| 415 | `unsupported_media_type` | Content type is not JSON | Send `application/json` |
| 413 | `body_too_large` | Body above `max_body_bytes` | Split the request |
| 400 | `invalid_request` | Malformed JSON, unknown or missing field, wrong type, empty value | Fix the request |
| 503 | `inference_unavailable` | Stage disabled or failed at startup | Do not retry until readiness changes |
| 404 | `model_not_found` | `model` is not the exact served name | Read the name from `/v1/models` |
| 413 | `too_many_items` | More items than `max_items` | Split the batch |
| 413 | `input_too_long` | One input or query-document pair above `max_input_tokens` | Shorten that input; Lens never truncates |
| 413 | `batch_too_large` | Total tokens above `max_batch_tokens` | Split the batch |
| 503 | `overloaded`, with `Retry-After: 1` | No slot and the queue is full or timed out | Retry later |
| 503 | `inference_unavailable` | Backend unavailable during execution, after admission | Wait for readiness to change |
| 500 | `inference_failed` | Backend fault; no partial result | Treat the stage as failed |

Default limits are in [Configuration](configuration.md).
