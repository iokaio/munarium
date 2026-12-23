# Munarium Demo

Six working retrieval applications built with [Munarium](https://github.com/iokaio/munarium): an American Revolution archive, support knowledge base, acquisition data room, financial advisory workspace, patent collection, and threat intelligence library. Search sources, ask grounded questions, inspect citations, and compare the access granted to different personas.

The application is an ASP.NET Core 10 Razor Pages backend for the browser. It keeps Server credentials on the server and issues scoped capabilities for each corpus. The repository includes all six datasets, runbooks, shapes, provider definitions, and loading tools.

The repository also includes [15 additional demo applications](#additional-demo-applications) built with the official Python, C#, Java and Rust clients, covering desktop tools, batch jobs, workers, terminal applications and CI workflows.

Use it to evaluate source retrieval, answer citations, model selection and
collection access before building your own application. The data-room personas
are selectable demonstration roles; they are not assigned to visitors by an
organization's identity system. Local model results should be evaluated against
your own questions and acceptance criteria.

The default web deployment uses **Munarium Server 1.6.0**, PostgreSQL 16, **.NET 10**
and optional **Ollama 0.11.10**. The web app is built from this checkout; this
repository has no published GitHub release as of **2026-12-07**. See
[release compatibility](docs/releases/README.md) for the pinned Server digest
and recorded validation.

The web starts with **Claude / Fast**, using Haiku 5.5. See the
[1.4.0 web upgrade guide](docs/releases/server-1.4.0.md) for provider settings,
streaming behavior and migrations. The web app uses runbook sessions. The
thirteen original additional apps use Server 1.6.0 and pin official 1.6.0
clients. The Java demos resolve their client from Maven Central. Inventory
also uses Matrix 1.6.0. The Lens search and time-slice
evidence demos have their own 1.6.0 service and client pins.
See the [release compatibility](docs/releases/README.md)
and the historical [1.3.0 upgrade and database restoration guide](docs/releases/server-1.3.0.md).

![Munarium Demo overview](docs/images/overview.png)

## Run locally

Install Docker with Compose and Python 3.11 or newer. On Windows, `py` can replace `python`. Run from the repository root:

```console
python -m pip install -r tools/requirements.txt
python tools/setup.py init
python tools/setup.py start --provider ollama
python tools/setup.py load --corpus support --provider ollama --approve
python tools/setup.py verify --corpus support
```

Trust the generated CA before opening <https://localhost:5310/support>.
Other workspaces
become searchable after their corpora are loaded. To load all six, run
`python tools/setup.py load --provider ollama --approve`, then
`python tools/setup.py verify`.
[Browser CA setup](docs/guides/quickstart.md#trust-the-local-ca)

The full dataset has 70,415 documents; archive verification, extraction, and
indexing take longer than starting the containers. Ollama downloads approximately
1.5 GB of models. Allow additional disk for Docker images, database indexes, and
extracted documents. Setup verification checks active collections and document
counts; follow the [quickstart](docs/guides/quickstart.md) to test search and chat.

The default stack binds to loopback and bypasses the visitor gate in Development. Follow the [hosting guide](docs/ops/deployment.md) before exposing it externally. Cloud providers are optional and use your own credentials.

## Additional demo applications

Each walkthrough starts with a business case and includes isolated Docker setup, synthetic fixtures, usage instructions and recorded validation. Follow the linked README to build and test that application.

| Demo and walkthrough | Language and form | What it demonstrates |
|---|---|---|
| [Invoice exception batch](docs/demos/invoice-exception/README.md) | Python batch | Compare invoices, orders and receipts; produce cited exception packets. |
| [Employee policy assistant](docs/demos/employee-policy-assistant/README.md) | C# desktop | Ask policy questions under scoped identities, inspect sources and export answers. |
| [Order exception triage](docs/demos/order-exception-triage/README.md) | Java queue consumer | Enrich order events with procedures and recover durable inbox/outbox work. |
| [Maintenance procedure terminal](docs/demos/maintenance-terminal/README.md) | Rust terminal UI | Retrieve asset- and revision-specific procedures with optional cited completion. |
| [Records intake](docs/demos/records-intake/README.md) | C# worker | Ingest routed documents and require verification and approval before index activation. |
| [Master-data reconciliation](docs/demos/master-data-reconciliation/README.md) | Java CLI | Compare exports, review suggested corrections and preserve governed history. |
| [Shift handover journal](docs/demos/shift-handover/README.md) | Rust service and CLI | Record reviewed events, track promises and reconstruct pinned shift briefs. |
| [Policy change digest](docs/demos/policy-change-digest/README.md) | Python scheduled job | Compare policy revisions and export cited candidate impacts. |
| [Meeting commitments](docs/demos/meeting-commitments/README.md) | C# console | Review transcript candidates before importing commitments and corrections. |
| [Quality investigation](docs/demos/quality-investigation/README.md) | Java job | Combine frozen observations and procedures while preserving disagreements and corrections. |
| [Engineering change review](docs/demos/engineering-change-review/README.md) | Rust CI executable | Enforce required fields and produce scoped, cited advisory findings for supplied diffs. |
| [Retrieval evaluation bench](docs/demos/retrieval-evaluation/README.md) | Python CLI | Compare retrieval settings, access boundaries, grounding and repeated completions. |
| [Support search with Munarium Lens](docs/demos/lens-semantic-search/README.md) | Python, C# and Rust CLIs | Compare hash, semantic and reranked evidence against a fictional support corpus and verify rollback. |
| [Time-slice evidence](docs/demos/time-slice-evidence/README.md) | .NET, Python and Rust CLIs | Capture dated PostgreSQL and DynamoDB evidence through Matrix and find it through Server and Lens. |
| [Inventory replenishment briefing](docs/demos/inventory-replenishment/README.md) | Python with Matrix | Combine complete governed inventory rows with cited procedures for human planning. |

These additional demos use OpenAI, Anthropic and OpenRouter for real AI tests, with more cases on OpenAI and Anthropic. Their keyless controlled fixtures perform no model inference. See the [demo plan](docs/demos/plan.md) and [qualification guide](docs/demos/qualification.md) for fixture profiles, resource measurements and remaining platform checks.

## Learn and contribute

Join the [Ioka Discord server](https://discord.gg/YdDsb8Eeb) to ask questions,
share your experiences with the demos, and connect with the community.

- [Documentation index](docs/README.md) for full navigation of every page, including the [repository history](docs/HISTORY.md)
- [Quickstart](docs/guides/quickstart.md) and [configuration](docs/configuration.md)
- [Documentation for coding agents](docs/ai/README.md) and [llms.txt](llms.txt): how the web app and demos work, and how to use the Server, Matrix and Lens images in new code
- [Data and provenance](data/README.md), [data rights](data/RIGHTS.md), and [runbooks](docs/guides/runbooks.md)
- [Development](docs/guides/development.md), [contributing](CONTRIBUTING.md), [security reporting](SECURITY.md), and [support](SUPPORT.md)

Application code is licensed under [Apache 2.0](LICENSE). Preserve [NOTICE](NOTICE), [third-party notices](THIRD_PARTY_NOTICES.md), and the original rights in bundled data. [Trademarks](TRADEMARK.md) are separate from the software license.
