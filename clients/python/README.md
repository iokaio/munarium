# munarium-client (Python)

The client source at **1.6.0** targets **Munarium Server 1.6.0** and declares support for
Server minors **1.6 and 1.5**. See the [compatibility record](https://github.com/iokaio/munarium/blob/main/clients/compatibility.json).

The complete API carries inference bindings as JSON. Server 1.5.2 supports
semantic endpoint dimensions from 64 through 4,096, including Lens at 768.

Official Python client for munarium-server: the full ten-plane surface
(`commands`, `query`, `ingest`, `retrieval`, `runbooks`, `providers`,
`sessions`, `tokens`, `reports`, `authoring`), sync **and** async, both
transports, typed exceptions, the head-conflict write loop built in. See the
[clients front door](https://github.com/iokaio/munarium/blob/main/clients/README.md) for the invariants, the transport-gap
ledger, and guides.

Python ≥ 3.11 · fully typed (`py.typed`, mypy --strict clean).

## OpenAPI models in this checkout

The facade continues to return [the released models](https://github.com/iokaio/munarium/blob/main/clients/python/src/munarium_client/models.py).
[The signature list](https://github.com/iokaio/munarium/blob/main/clients/python/models_kept.txt) records their field types and defaults.
If a newer Server sends an unknown claim status, the facade treats the claim as
disputed. It uses the same conservative defaults as gRPC for unknown claim
types, provenance and finding severity. Request validation stays strict.

For the original wire labels, import `models_generated` from `munarium_client`.
These separate OpenAPI views keep extra fields and use strings for open enums.

```python
from munarium_client import models_generated

finding = models_generated.GateFindingDto.model_validate(
    {"rule_id": "example", "severity": "future", "message": "sample"}
)
assert finding.model_dump(by_alias=True, exclude_unset=True)["severity"] == "future"
```

Use `python tools/gate_catalog.py regenerate --only models` in `server/` to
refresh these views from the checked-in schema. The full command and
[drift check](https://github.com/iokaio/munarium/blob/main/server/docs/guides/validation.md#regenerate-the-server-api-files)
also cover them.

## Install

The registry example below pins the published **1.6.0** client release, which
supports Server 1.6 and 1.5. Published 1.4.0 retains its Server 1.4/1.3 range.

Install [munarium-client from PyPI](https://pypi.org/project/munarium-client/)
with Python 3.11+:

```console
python -m pip install munarium-client==1.6.0
```

Or install from the repository root of a complete checkout:

```console
python -m pip install ./clients/python
# For client development:
python -m pip install -e "./clients/python[dev]"
```

Published versions are recorded in the
[clients front door](https://github.com/iokaio/munarium/blob/main/clients/README.md#installation-and-publication).

## Use

Server 1.6 starts with TLS on REST and gRPC. Use an `https://` URL
whose hostname matches the Server certificate. For a private CA, use `ClientOptions(url, ca_bundle_file="ca.crt")`.
The examples use `ca.crt` from `munarium-server tls-init`. A bare host and
port also use TLS. For a plaintext test Server, set `MUNARIUM_TLS=disabled`
and use an explicit `http://` URL.

For management reads over either transport, `ServerApiClient` exposes
`console_actions_report`, `inference_status`, and `inference_report`. Supply a tenant management token and use
the provider configuration name as the `name` path parameter for inference
status. [Management report reference](https://github.com/iokaio/munarium/blob/main/server/docs/api/rest.md#console-actions-report)

```python
from munarium_client import (
    AsyncMunariumClient,
    ClientOptions,
    HeadConflictError,
    MunariumClient,
)

# sync + REST
client = MunariumClient.rest(
    ClientOptions("https://127.0.0.1:8080", token="devtoken", uid="user-1", ca_bundle_file="ca.crt")
)
# …or sync + gRPC / async + REST / async + gRPC
client = MunariumClient.grpc(
    ClientOptions(
        "https://127.0.0.1:50051", token="devtoken", uid="user-1", ca_bundle_file="ca.crt"
    )
)
aclient = AsyncMunariumClient.rest(
    ClientOptions("https://127.0.0.1:8080", token="devtoken", uid="user-1", ca_bundle_file="ca.crt")
)

v = client.commands.create_version()

# Disputed is SUCCESS — the governance record, not an error.
outcome = client.commands.propose_claim(v, subject="hero", key="eyes", value="blue")
if outcome.is_disputed:
    for f in outcome.findings:
        print(f.rule_id, f.message)

# The write loop: expected_head + fresh idempotency key per attempt.
outcome = client.propose_claim_with_retry(
    v, lambda head: {"subject": "hero", "key": "home", "value": "harbor"}
)

# One pin bounds all stores.
page = client.query.facts(v, as_of_seq=1)
```

`uid` is the acting end-user id (audit attribution), required by the server's
default posture (`MUNARIUM_REQUIRE_UID=true`) — omit it and every call draws the
typed `uid-required` error.

The platform surface stays Pythonic: `sessions.turn_stream(...)` is a plain
`Iterator` (async: an async generator) of `TurnProgress` events whose **last
item is the `TurnResult`** — typed errors raise during iteration, and a
stream that ends without a terminal event raises `TransportError`. If you
may leave the ASYNC stream early, wrap it in `contextlib.aclosing(...)` so
the pooled connection is released deterministically instead of whenever the
garbage collector finalizes the abandoned generator:

```python
from contextlib import aclosing
from munarium_client.models import TurnProgress

async with aclosing(aclient.sessions.turn_stream(sid, query="vacation policy")) as events:
    async for event in events:
        if isinstance(event, TurnProgress) and event.stage == "model":
            break
```

On gRPC `turn_stream` is REST-only: the sync plane raises `UnsupportedError`
when called, and `AsyncMunariumClient.grpc(...).sessions.turn_stream` is a real
async generator that raises it on the first iteration. When the 60 s SSE
idle watchdog fires, the `TransportError` says the turn may still be
executing server-side (the completion was paid) — read the transcript with
`sessions.get` before re-sending. Unary turns are deadline-exempt and never
auto-retried (they spend provider tokens a client abort cannot stop); bulk
upload sessions ride `ingest.bulk_open/bulk_chunk/bulk_complete`;
`tokens`/`reports`/`authoring` cover the management plane (mint with a
mgmt-role bearer).

`providers.max_tokens()` / `providers.replace_max_tokens(budgets)` read and
replace the tenant's per-call output-token budgets (`GET`/`POST
/v1/max-tokens`). `MaxTokensResponse` is the eight `MaxTokensBudgets` fields
flattened beside `source` (`tenant` | `environment`) and `updated_at`, and
it subclasses the budgets model, so a read result edited in place
round-trips into the replacement — only the eight budget fields go on the
wire. There is no partial update: a dict missing a field is refused before
it is sent, an out-of-range value is the server's `InvalidInputError`, the
replace needs the static **rw** role (`ForbiddenError` otherwise), and both
are REST-only (`UnsupportedError` on gRPC).

With a Server supporting [document filters](https://github.com/iokaio/munarium/blob/main/server/docs/api/rest.md#document-filters),
pass `filter={"source_path_prefixes": ["notes/"]}` to `sessions.turn` or
`sessions.turn_stream` for each document-only turn. Check the returned
`filter` before using the result. Earlier servers may ignore this option.

`sessions.turn`/`turn_stream` take an optional `research_profile=`: the
turn runs through a named evidence hierarchy and `TurnResult.hierarchy`
carries the decision — which layers ran, which refused, whether a
completeness claim was permissible at all. Omit it and nothing changes:
the request body grows no key and the response carries no `hierarchy`.
A streamed turn under a profile adds the `profile` / `layer_start` /
`layer_source` / `layer_complete` / `coverage` / `compose` stages after
the existing ones (`TurnProgress` declares only `stage`, so per-stage
fields ride as extras). On the operator side `reports.evidence(window=)`
shows which layer is quietly refusing — those turns still return 200, so
no error rate reveals them — and `reports.matrix()` reports Matrix's
reachability, keeping `configured=False` (never wired) distinct from
`circuit_open=True` (tripped).

Exceptions mirror the problem-slug registry (`HeadConflictError`,
`PolicyRejectionError` with findings + truncation markers, `RunLockedError`
— typed but NOT transient, pace it like a rate limit —
`RateLimitedError.retry_after` in seconds). All Server errors expose
`retry_after` from REST `Retry-After` or gRPC `RetryInfo` when available. `UnsupportedError` marks the documented
gRPC gaps.

Command retry is deliberately narrow: on REST a command re-sends its SAME
idempotency key only after a connect-phase failure (`httpx.ConnectError` /
`ConnectTimeout` / `ProxyError` — the request never left) or the typed
`OverloadedError` (shed before executing); a gateway 502/504 is transient
for reads but never re-sent as a command, because it may still be executing
upstream. On gRPC commands re-send only on `OverloadedError` — never on a
transport failure. Two gRPC input rules beyond the proto3 zero sentinels:
`ingest()` mirrors REST `POST /v1/ingest` (a locally undecodable
`content_base64` raises `InvalidInputError`; a server-side per-item error on
that one file raises `UnexpectedError` with the text — the wire has no slug;
`ingest_batch` keeps per-item results), and an explicit `collections=[]` on
an ingest file or `runbook_refs=[]` on `tokens.mint` raises
`InvalidInputError` (proto3 cannot carry "explicitly empty"; pass `None` or
use REST). Both transports accept base64 with surrounding whitespace.

The async gRPC variant drives the thread-safe sync stubs via
`asyncio.to_thread` (documented implementation choice); async REST is native
httpx.

## Evidence packages

The experimental `v0` exporter writes a ZIP from fresh Server reads under one
caller's credentials. Set `MUNARIUM_TOKEN` and `MUNARIUM_UID` in the environment
before you run the CLI.

```console
munarium-evidence create launch.zip --endpoint https://127.0.0.1:8080 --ca-bundle-file ca.crt --collection manuals --query "What is the launch window?"
munarium-evidence verify launch.zip
```

The default `answer` mode runs a governed collection query and can spend
provider tokens. Repeat `--collection` to query more than one collection and
use `--effective-on YYYY-MM-DD` to set the governing business date. Use
`--mode search` for retrieved passages without a generated answer. Search
takes one collection and supports `--index-version` and `--top-k` (1–100).
`--grpc` selects the named gRPC Server API. Pass `--evidence-id` for each
sealed Matrix artifact you want to include. Server checks access separately
for each artifact. A refused read stops export before a file is published.

Install the optional extra to add Word, Excel and PowerPoint output. From a
source checkout, run `python -m pip install "./clients/python[office]"`.
For the published package, use `python -m pip install "munarium-client[office]"`.
Add `--office` to the create command to include all three formats.

```python
from datetime import datetime

from munarium_client.evidence_package import create_package, verify_package

# options is the ClientOptions for the caller who is allowed to read the sources.
path = create_package(
    options,
    "launch.zip",
    query="What is the launch window?",
    collections=["manuals"],
    timestamp=datetime.fromisoformat("2026-12-04T17:30:00Z"),
)
assert verify_package(path) == []
```

The ZIP contains `manifest.json`, `evidence.json`, and `excerpts.txt`.
The [v0 manifest schema](https://github.com/iokaio/munarium/blob/main/clients/python/src/munarium_client/evidence_package/manifest-v0.schema.json)
ships with the package. The manifest records the query, parameters, generator
and Server versions, export time and SHA-256 of every other member. Verification
detects changes against that manifest. It cannot establish who produced the
ZIP or detect coordinated changes to both a file and its manifest.
Supply `--timestamp` with a UTC offset to rebuild identical bytes from the same
SDK responses and library versions on the same platform zlib build. Office
digests include deflated bytes. Different zlib builds, including zlib-ng,
can produce different bytes from the same document. The generator version is
recorded as `unknown` when installed package metadata is unavailable.

`evidence.json` records the answer status, authorized citation references and
available source, index and ledger pins. The separate text file pairs each
excerpt with its chunk location. A missing location stays unknown. A chunk
location describes extracted text and may not pinpoint an individual quote.
Source references identify indexed content. The package omits original files.
To [download a retained original](https://github.com/iokaio/munarium/blob/main/server/docs/api/rest.md#download-an-original),
pass the citation pin in an `ApiRequest` to `ServerApiClient.download_original`
or `AsyncServerApiClient.download_original`. Server checks current access on
every request. Keep the output private until iteration ends successfully.
The client verifies the byte count and SHA-256 at the end of the stream.

Matrix entries record the sealed identity and completeness. A CSV is included
only if the public row projection can reproduce the original sealed length and
digest. When the projection loses information, the package records the decoded
rows or the reason they are unavailable. Without a verified CSV, an empty
nullable cell may represent a null or an empty string. The public rows API
exposes column values and row order. Stable row IDs are available only if
returned as a column. Parquet is recorded as metadata. The exporter accepts up
to eight evidence IDs and 1,000 rows per artifact, with a 32 MiB total
uncompressed package limit and a 1 MiB manifest limit. Choose a new filename in
an existing directory that supports hard links or an atomic rename that fails
if the destination already exists.

The Office files present status and citations as text. The PowerPoint shows up
to four citations. The Word report lists them all. Every written Excel cell
uses text format and the workbook's quote-prefix flag. This keeps formula-like
content literal in Excel and preserves the stored text without inserting an
apostrophe. **Open `matrix/NN.csv` files and any CSV re-export from XLSX in a
text editor.** They contain raw values, including any formula-like text, and
Excel's quoting protection does not travel with CSV. Use the XLSX for
spreadsheet viewing. Server cannot revoke a downloaded copy. Treat the ZIP and
its contents as sensitive as the underlying sources, and confirm you have
permission to share them. [Office dependency notices](https://github.com/iokaio/munarium/blob/main/clients/python/THIRD_PARTY_NOTICES.md)

## Regenerating the gRPC stubs

The committed stubs under `src/munarium_client/_proto/` must match the
Server protos. CI checks for drift. From the repository root, run the
[API regeneration command](https://github.com/iokaio/munarium/blob/main/server/docs/guides/validation.md#regenerate-the-server-api-files)
with the Python development dependencies installed.

```console
python server/tools/gate_catalog.py regenerate
```

Use `--only python` to rebuild just the stubs from the protos on disk.
The exact `grpcio-tools` version matters because it stamps its version
into generated code.

## Tests

```bash
pytest tests                                # offline unit tests
MUNARIUM_REST_URL=http://127.0.0.1:18080 MUNARIUM_GRPC_URL=http://127.0.0.1:15051 \
MUNARIUM_TOKEN=devtoken MUNARIUM_MGMT_TOKEN=devmgmt \
pytest conformance     # scenarios x {rest,grpc} x {sync,async} + smokes
                       # + the platform tests (skipped without the mgmt token)
```

## Sentence matches

On a completing runbook turn, read `turn.completion.statement_support` if
`turn.completion` is present. Older Servers and runbooks with checking off
return `None` for this field. [Offsets and refusal rules](https://github.com/iokaio/munarium/blob/main/server/docs/guides/statement-support.md).
