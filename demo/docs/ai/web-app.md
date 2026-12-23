# How the web application works

This page is a condensed description for coding agents. The authoritative
pages are [architecture](../architecture.md),
[configuration](../configuration.md) and [security boundaries](../security.md).

## Why it exists

The web application lets an evaluator try source retrieval, cited answers,
model selection and collection access on six bundled datasets before building
their own application. It shows one specific pattern: a backend that holds the
Server credentials and gives the browser only what a scoped capability allows.

## Components

| Component | Location | Role |
|---|---|---|
| Web application | `src/Demo.Web/` | ASP.NET Core 10 Razor Pages. Renders six workspaces and serves the `/api/` endpoints the browser calls. |
| Server | Root `docker-compose.yml`, service `server` | Munarium Server 1.6.0. Stores documents and indexes in PostgreSQL and enforces collection scope. |
| PostgreSQL | Service `postgres` | `pgvector/pgvector:pg16`. Holds raw documents and indexes. |
| Ollama | Service `ollama`, profile `local-model` | Optional local completion and embedding models |
| Visitor registry | SQLite at `DEMO_STORE_PATH` | Visitor emails, login-code hashes, blocking and allowance records |
| Loader | `tools/setup.py`, `tools/corpora/` | Verifies, uploads and indexes the bundled corpora using the tenant write token |

Matrix and Lens are not part of the web stack.

## Request path

1. The browser loads a workspace page such as `/support`. The six routes are
   `/revolution`, `/support`, `/dataroom`, `/advisory`, `/patents` and `/intel`.
2. Page JavaScript calls same-origin endpoints defined in
   `src/Demo.Web/Program.cs`: `POST /api/session/{corpus}`,
   `POST /api/search/{corpus}`, `POST /api/chat/{corpus}`,
   `POST /api/chat/{corpus}/stream` and `GET /api/models`.
3. `TokenCache` obtains a capability from Server for the requested runbook,
   access level, compartments and visitor uid. The cache key includes all
   four, so a capability is never reused across personas or visitors.
4. `MunariumClient` calls Server's `/v1` runbook sessions with that
   capability. Search submits a turn with `complete:false`. Chat may stream a
   completing turn over REST.
5. Server applies the collection permissions and returns sources, citations
   and, for chat, the answer.

The web application uses the published `Ioka.Munarium.Client` 1.6.0 package
for Server probes. `MunariumClient.cs` handles the scoped session calls,
streamed events and operator reports.

## Access model

- The management token (`MUNARIUM_MGMT_TOKEN`) stays in the web backend. The
  browser never receives it, a capability or a provider key.
- Visitor admission uses an email and a reusable login code. The browser holds
  an HMAC-signed pseudonymous cookie that expires at the next UTC midnight.
- `/admin` has separate operator credentials, a 30-minute signed cookie and
  antiforgery validation. Console proxies are disabled by default.
- Any admitted visitor can select any data-room persona. The selector
  demonstrates that Server enforces a chosen scope. It is not an authorization
  decision. An application for confidential data must derive the persona from
  its own authenticated authorization policy before minting a capability.
- Development mode can bypass the visitor gate and log delivery codes. It is
  for loopback use only. Production refuses to start with weak secrets.

## Operating constraints

- Run one web replica. Turn counters, failed-login counters and the global
  revocation cutoff are in memory and reset on restart.
- `/livez` reports web-process liveness. `/readyz` also checks Server
  readiness and must not be used as a restart probe. Neither proves that
  indexes, retrieval, citations or model completion work.
- A stream that times out or is interrupted has an unknown outcome. The web
  application does not resubmit it automatically, and Server work may still
  finish.
- Citation and quote badges name the checks performed. They do not assert
  that an answer is factually correct.

## Data and assets

| Asset | Location | Notes |
|---|---|---|
| Corpus packs | `data/packs/`, described in `data/manifest.json` | 70,415 documents across six corpora. Rights are in `data/RIGHTS.md`. |
| Runbooks and shapes | `vendor/runbooks/` | Six runbooks and six shapes. Checksums are in `vendor/assets.json`. |
| Provider definitions | `vendor/providers/` | `demo-anthropic`, `demo-openai`, `demo-openrouter`, `demo-ollama`. They hold secret references, never values. |

Setup and browser names differ. `tools/setup.py --corpus` takes manifest IDs
(`history`, `support`, `dd`, `fin`, `patents`, `intel`). The browser and
`tools/verify_demo.py` take route names (`revolution`, `support`, `dataroom`,
`advisory`, `patents`, `intel`). See the
[corpus mapping](../guides/corpora.md#corpus-names-and-browser-routes).

## Run and check

Start the stack with the commands in the [quickstart](../guides/quickstart.md).
The loading sequence is verify hashes, extract, upload, build indexes, approve
cutover, then verify. A completed upload proves storage only. See
[corpus loading and recovery](../ops/corpus-loading.md).

For a change to the web implementation, run the commands listed under "Web
implementation commands" in [AGENTS.md](../../AGENTS.md) and in
[development](../guides/development.md). The controlled regression suites
under `tools/test-*.cjs` need no cloud credentials.

## What to change together

Adding a corpus touches several places at once: provenance and rights, a
unique logical filename prefix, shapes, runbook collections, access levels,
the `Corpora` web configuration, a Razor workspace, navigation, token-scope
checks, the loader layout and the acceptance cases. See
[customize the demo](../guides/customize-demo.md).
