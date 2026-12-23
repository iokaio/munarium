# Architecture

```mermaid
flowchart LR
    Browser -->|same-origin requests| Demo[ASP.NET Core demo]
    Demo -->|scoped capabilities| Server[Munarium Server]
    Loader[Bundled corpus loader] -->|tenant write token| Server
    Server --> PostgreSQL
    Server --> Provider[Ollama or operator-selected cloud provider]
    Demo --> SQLite[Visitor registry]
    Demo --> Mail[Optional SendGrid delivery]
```

Razor pages render the six workspaces. JavaScript calls the demo's `/api/` endpoints; it does not receive the Server management token or cloud-provider credentials. `TokenCache` obtains corpus-scoped capabilities, and persona selection further restricts the data-room scope. The Server enforces collection permissions for retrieval and completion.

Raw documents and indexes live in PostgreSQL in the supplied Compose deployment. YAML runbooks define collection bindings, retrieval, query expansion, model policy, and index/cutover steps. The loader verifies bundled documents, uploads them, and drives only its own recorded indexing runs.

The root Compose stack pins Server 1.6.0. The web app uses the public
`Ioka.Munarium.Client` 1.6.0 SDK for Server probes and a web adapter for
scoped sessions, streamed events and operator reports. Both search and chat use `/v1` runbook sessions; search submits
`complete:false`, while chat may stream a completing turn over REST.
Matrix is not part of the local Compose stack.

Every Razor page includes a footer showing the connected Server's `/version`
response. The web backend reads this public endpoint without credentials, with a
one-second timeout, on each page render. Only a validated Server version is shown;
an unavailable or malformed response displays “Munarium Server · version unavailable”.
This identifies the responding Server, not the web build or configured image pin.

Server's collection query,
publication governance and original-file authorization operations are separate
interfaces that this web adapter does not call. Installing the image does not
add those workflows or a vocabulary editor to the UI. Session retrieval on
Server 1.2 can apply collection vocabulary while retaining runbook model policy.
See [the 1.4.0 web integration guide](releases/server-1.4.0.md).

The thirteen additional applications have separate Compose files and SDK builds:
they pin Server and the official clients to 1.6.0. The Java applications use
Maven Central. The inventory example also uses the Matrix 1.6.0 image and its
official Python client. [Compatibility record](releases/server-1.6.0.md)

The web app stores visitor emails, code hashes, blocking and allowance records in SQLite. Turn counters and some revocation state remain in memory. Operate a single web replica. Matrix is an optional integration, and is not needed for any bundled corpus.

`/livez` checks web-process liveness. `/readyz` also checks Server readiness and must not be used as a restart probe. Search and chat depend on active corpus indexes and an available model for completion; web readiness alone does not certify them.
