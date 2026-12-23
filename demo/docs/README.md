# Documentation

This index covers `demo/docs/`. Run commands from [demo/](../README.md) unless
a guide specifies another directory. See the [Munarium documentation index](../../docs/README.md)
for the other components. The web application's three reference pages sit beside this file;
everything else is in a folder named for its purpose.

| Folder | Contents |
|---|---|
| `docs/` | Web application reference, repository history and the reorganization map |
| [`guides/`](guides/README.md) | Running, developing and adapting the web application |
| [`ops/`](ops/README.md) | Hosting and operating a web deployment |
| [`demos/`](demos/README.md) | The 15 additional applications: one walkthrough folder each, plus their plan and qualification guide |
| [`releases/`](releases/README.md) | Compatibility with Munarium service releases and dated validation records |
| [`ai/`](ai/README.md) | Condensed pages written for coding agents |
| `images/` | Images used by the root README |

## Where to start

- **Business evaluation:** start with [what the demo shows](../README.md),
  [the bundled datasets](guides/corpora.md) and
  [release compatibility and recorded validation](releases/README.md).
- **Technical evaluation:** follow the [quickstart](guides/quickstart.md), then
  read [architecture](architecture.md) and [configuration](configuration.md).
- **Hosting:** start with [deployment](ops/deployment.md) and
  [security boundaries](security.md), including the selectable-persona model.
- **Reviewing a change:** read the [repository history](HISTORY.md) for the
  current structure and earlier work, then
  [development and checks](guides/development.md).
- **Coding agents:** start with the [agent documentation](ai/README.md) or the
  root [llms.txt](../llms.txt).

## Web application reference

- [Architecture](architecture.md)
- [Configuration reference](configuration.md)
- [Security boundaries](security.md)

## Guides: build and customize the web application

- [Guides index](guides/README.md)
- [Quickstart](guides/quickstart.md)
- [Development and checks](guides/development.md)
- [Corpora and data rights](guides/corpora.md)
- [Runbooks, shapes, and providers](guides/runbooks.md)
- [Customize the demo](guides/customize-demo.md)

## Operations: host and run a web deployment

- [Operations index](ops/README.md)
- [Hosting](ops/deployment.md) and [Azure](ops/azure.md)
- [Corpus loading and recovery](ops/corpus-loading.md)
- [Local models](ops/ollama.md)
- [Access and email](ops/access-and-email.md)
- [Backup and restore](ops/backup-restore.md)
- [Upgrade and rollback](ops/upgrade-rollback.md)
- [Troubleshooting](ops/troubleshooting.md)

## Additional demo applications

Each application has its source under `src/<demo-name>/` and its walkthrough
under `docs/demos/<demo-name>/`.

- [Demo application index](demos/README.md)
- [Demo plan: non-web enterprise applications](demos/plan.md)
- [Qualification profiles and resource checks](demos/qualification.md)

| Walkthrough | Language and form | Services |
|---|---|---|
| [Invoice exception batch](demos/invoice-exception/README.md) | Python batch | Server |
| [Employee policy assistant](demos/employee-policy-assistant/README.md) | C# desktop | Server |
| [Order exception triage](demos/order-exception-triage/README.md) | Java queue consumer | Server |
| [Maintenance procedure terminal](demos/maintenance-terminal/README.md) | Rust terminal UI | Server |
| [Records intake](demos/records-intake/README.md) | C# worker | Server |
| [Master-data reconciliation](demos/master-data-reconciliation/README.md) | Java CLI | Server |
| [Shift handover journal](demos/shift-handover/README.md) | Rust service and CLI | Server |
| [Policy change digest](demos/policy-change-digest/README.md) | Python scheduled job | Server |
| [Meeting commitments](demos/meeting-commitments/README.md) | C# console | Server |
| [Quality investigation](demos/quality-investigation/README.md) | Java job | Server |
| [Engineering change review](demos/engineering-change-review/README.md) | Rust CI executable | Server |
| [Retrieval evaluation bench](demos/retrieval-evaluation/README.md) | Python CLI | Server |
| [Inventory replenishment briefing](demos/inventory-replenishment/README.md) | Python CLI | Server and Matrix |
| [Support search with Munarium Lens](demos/lens-semantic-search/README.md) | Python, C# and Rust CLIs | Server and Lens |
| [Time-slice evidence](demos/time-slice-evidence/README.md), with its [Python and Rust walkthrough](demos/time-slice-evidence/python-rust.md) | .NET, Python and Rust CLIs | Server, Matrix and Lens |

## Releases and compatibility

The compatibility page states which service versions each stack pins. The
other pages are dated records, newest first; each describes the versions
tested at the time it was written.

- [Compatibility: versions in this checkout](releases/README.md)
- [Server, Matrix and Lens 1.5.3 compatibility](releases/server-1.5.3.md)
- [Server 1.5.2 additional-demo compatibility](releases/server-1.5.2.md)
- [Web integration with Server 1.4.0](releases/server-1.4.0.md)
- [Historical Server 1.3.0 demo upgrade and validation](releases/server-1.3.0.md)
- [Server 1.2.1 release and demo integration](releases/server-1.2.1.md)
- [Server 1.2.1 candidate transition record](releases/server-1.2.1-candidate.md)
- [Server 1.2 upgrade](releases/server-1.2.md)
- [Standalone deployment validation on Server 1.1.1](releases/server-1.1.1-standalone-validation.md)

## Repository history and structure

- [History](HISTORY.md): the current structure of the code and documentation,
  and a summary of each significant effort.
- [Reorganization map](reorg-map.md): every documentation move, with old and
  new paths.

## Documentation for coding agents

These pages restate the human documentation in a compact form and link back to
it. The human pages and the code remain authoritative.

- [Agent documentation index](ai/README.md)
- [How the web application works](ai/web-app.md)
- [The additional demos](ai/demos.md)
- [Using the Server, Matrix and Lens images](ai/service-images.md)
- [llms.txt](../llms.txt), the root entry point
