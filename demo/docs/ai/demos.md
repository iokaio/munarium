# The additional demos

This page is a condensed catalog for coding agents. Each demo's walkthrough is
authoritative for its behavior, and the [demo index](../demos/README.md) lists
them for human readers.

## Why they exist

The web application is a browser backend that uses the official .NET client
for Server probes and an HTTP adapter for sessions. The 15 additional applications show the official Python, C#,
Java and Rust clients in other forms of software: batch jobs, desktop tools,
queue consumers, workers, terminal applications and CI executables. Each one
teaches a pattern that an application team can copy. Each walkthrough begins
with a business case and states which decisions remain with people.

The [demo plan](../demos/plan.md) records the portfolio's design rules. The
[qualification guide](../demos/qualification.md) records fixture profiles,
measurements and the platform checks that remain open.

## Shared layout

Every demo is self-contained.

| Item | Location |
|---|---|
| Source, fixtures, shapes and runbooks | `src/<demo-name>/` |
| Service stack | `src/<demo-name>/compose.yaml` |
| Wrappers | `src/<demo-name>/local.ps1` and `local.sh` |
| Walkthrough and recorded validation | `docs/demos/<demo-name>/README.md` |
| Run reports | `artifacts/<demo-name>/` (ignored) |

The thirteen original demos pin the official Server clients to 1.6.0.
The Java demos resolve the published client from Maven Central. The other ten
build the official clients from the pinned release source. Their wrappers take the
actions `test`, `cloud` and `stop`. `test` runs the keyless workflow against a
real Server and a controlled provider fixture. `cloud` calls real providers
and needs authorization and keys. The employee policy assistant adds
`desktop` and `publish`. The two newer demos install published
client packages, and their wrappers take `up`, `test`, `down` and `clean`.

Every wrapper runs the shared capacity preflight before building. Use a unique
project name with the prefix that demo's walkthrough requires.

## Catalog

| Demo | Language and form | Services | Pattern it teaches |
|---|---|---|---|
| [invoice-exception](../demos/invoice-exception/README.md) | Python batch | Server | Deterministic accounting checks beside cited explanations |
| [employee-policy-assistant](../demos/employee-policy-assistant/README.md) | C# Avalonia desktop | Server | Identity-scoped sessions, streaming progress, source inspection and export |
| [order-exception-triage](../demos/order-exception-triage/README.md) | Java queue consumer | Server | Durable inbox and outbox, duplicate events and transcript recovery |
| [maintenance-terminal](../demos/maintenance-terminal/README.md) | Rust terminal UI | Server | Revision-specific retrieval with optional cited completion |
| [records-intake](../demos/records-intake/README.md) | C# worker | Server | Ingestion with separately approved index activation |
| [master-data-reconciliation](../demos/master-data-reconciliation/README.md) | Java CLI | Server | Reviewed corrections with retained disputes and governed history |
| [shift-handover](../demos/shift-handover/README.md) | Rust service and CLI | Server | Reviewed events, durable write receipts and pinned historical briefs |
| [policy-change-digest](../demos/policy-change-digest/README.md) | Python scheduled job | Server | Revision comparison with cited candidate impacts and checkpoints |
| [meeting-commitments](../demos/meeting-commitments/README.md) | C# console | Server | Human review of candidates before a durable import |
| [quality-investigation](../demos/quality-investigation/README.md) | Java job | Server | Frozen observations and procedures with disagreements preserved |
| [engineering-change-review](../demos/engineering-change-review/README.md) | Rust CI executable | Server | Scoped, cited advisory findings with deterministic exit codes |
| [retrieval-evaluation](../demos/retrieval-evaluation/README.md) | Python CLI | Server | Comparing retrieval settings against independent source labels |
| [inventory-replenishment](../demos/inventory-replenishment/README.md) | Python CLI | Server and Matrix | Complete governed rows from a read-only source, with freshness and completeness checks |
| [lens-semantic-search](../demos/lens-semantic-search/README.md) | Python, C# and Rust CLIs | Server and Lens | Moving a collection from hash to semantic to reranked search, with shadow comparison and rollback |
| [time-slice-evidence](../demos/time-slice-evidence/README.md) | .NET, Python and Rust CLIs | Server, Matrix and Lens | Dated, sealed evidence from PostgreSQL, DynamoDB and a folder, found through search and resolved to rows |

The time-slice applications satisfy one
[shared contract](../../src/time-slice-evidence/CONTRACT.md), which defines the
stack, fixtures, assertions and exact standard output. The
[Python and Rust walkthrough](../demos/time-slice-evidence/python-rust.md)
covers the second and third implementations.

## Which demo to read for a task

| If you are building | Read |
|---|---|
| A first Server integration in Python | invoice-exception |
| An application that must not mix identities | employee-policy-assistant |
| A consumer that must survive retries and restarts | order-exception-triage, shift-handover |
| An ingestion pipeline with approval before activation | records-intake |
| An application that reads a governed database | inventory-replenishment, time-slice-evidence |
| Semantic search or reranking | lens-semantic-search |
| The same workflow in several languages | lens-semantic-search, time-slice-evidence |
| A retrieval quality comparison | retrieval-evaluation |

## Rules the demos follow

- Fixtures are synthetic and generated from declared seeds. Held-out cases
  come from an independent seed and are never used to tune prompts.
- Answer keys stay outside application, Server and provider-fixture mounts.
  The Lens demo scores results in a container with no network.
- A timeout or empty transcript does not prove that a turn never ran. The
  demos reconcile uncertain work before resubmitting it.
- Matrix-backed counts are exact only when the result is complete and fresh.
  Model prose never changes SQL or places an order.
- Recorded results describe the tested fixture, versions and host. They are
  not capacity guarantees or measured business outcomes.
