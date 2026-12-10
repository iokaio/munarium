<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Integrations with AI platforms and data governance

Munarium is most valuable as the governed memory and evidence layer under
the AI tools an organization already uses. This page proposes
integrations with:
- agent frameworks;
- Microsoft's AI and productivity platforms;
- agent-to-agent protocols;
- the data governance catalogs that already define who may see what.

Nothing on this page is decided. Model access through Microsoft Foundry is
covered separately in [Model access](models.md).

## 1.6 today

- **MCP.** Server has an opt-in MCP endpoint for agents, with six tools
  ([MCP operations](../../server/docs/ops/mcp.md)). Matrix has its own MCP
  endpoint. Any MCP-capable client can connect with a capability token.
- **SDKs.** Rust, Python, .NET and Java SDKs cover the REST and gRPC API
  ([clients](../../clients/README.md)).
- **No framework or platform packages.** There are no packages for agent
  frameworks, no Microsoft 365 or Copilot integration, no agent-to-agent
  protocol support, and no import of sensitivity labels from a data
  catalog.

## I1 Agent framework packages

**What.** Small packages that let developers use Munarium as the memory
and retrieval layer in popular agent frameworks, with a few lines of code.

**Design.** Python and .NET packages wrap the existing SDKs; JavaScript
and TypeScript packages call the REST API or MCP directly, because 1.6 ships
SDKs for Rust, Python, .NET and Java only.

| Framework | Language | Munarium provides |
|---|---|---|
| LangChain and LangGraph | Python, JavaScript | A retriever that returns cited documents, a memory store backed by ledger claims, and a tool kit over an MCP tool set |
| LlamaIndex | Python | A retriever and a query engine that keeps citations |
| Semantic Kernel and Microsoft Agent Framework | .NET, Python | A memory connector, a search plugin and MCP tool registration |
| OpenAI Agents SDK, and Claude Agent SDK and MCP clients | Python, TypeScript | Connection helpers for the MCP tool sets, with token handling |

Every package keeps Munarium's rules:
- **Authority.** Calls use the developer's capability token.
- **Citations.** Citations are returned as structured data, never flattened
  into text.
- **Memory writes.** Writes go through the governed ledger routes of the
  core [`memory` tool set](core.md#memory-new).

**Size.** M for the first two frameworks, S for each one after.

**Depends on.** The core `memory` set for memory stores. Retrievers work
with 1.6 APIs.

## I2 Microsoft 365 Copilot, Copilot Studio and Foundry Agent Service

**What.** Make governed Munarium answers available inside Microsoft's AI
assistants.

**Design.**
- **Copilot Studio and Microsoft 365 Copilot.** A connector or plugin that
  calls Munarium's ask and search operations, signing in with Microsoft
  Entra ID, so answers carry Munarium citations and the user's own
  permissions. Copilot Studio agents can use it as a knowledge source or
  an action.
- **Foundry Agent Service.** Register Munarium's MCP tool sets as tools for
  agents built in Microsoft Foundry, with one set of at most seven tools per
  endpoint.
- **Microsoft Graph connectors.** Not proposed. Pushing Munarium content
  into Microsoft's index would copy it outside Munarium's governance.
  Munarium is queried live instead.

Each integration depends on sign-in through Entra, which needs the
[direct sign-in and application credential](identity.md#direct-sign-in-for-the-console)
work, and on a gateway that turns OAuth tokens into Munarium capability
tokens ([core decision 6](core.md#decisions)).

**Size.** M each.

## I3 Agent-to-agent protocol

**What.** Let Munarium agents and outside agents delegate tasks to each
other through the Agent2Agent (A2A) protocol.

**Design.**
- **Inbound.** Munarium publishes an agent card for each enabled agent
  that allows outside callers. An outside agent can submit a task, which
  becomes a run under the caller's authority, never the agent owner's.
  See [agents](agentic.md#ag-03-agent-identity-and-credential-broker).
- **Outbound.** A Munarium agent may call outside A2A agents only from an
  allowlist in its definition. Their results are untrusted data.
- **Audit.** Every task exchange is recorded.

**Size.** M.

**Depends on.** Agents AG-01 to AG-05.

## I4 Data governance catalogs and sensitivity labels

**What.** Use the classifications an organization already maintains in its
data governance catalog to decide who may see what in Munarium, and report
Munarium's lineage back to the catalog.

**Design.**
- **Microsoft Purview.**
  - Read the sensitivity label on each document from SharePoint, OneDrive
    and files labeled by Microsoft Information Protection.
  - Map labels to Server access levels and compartments through a reviewed
    mapping, for example "Confidential – Finance" to an access level and a
    compartment.
  - A document whose label cannot be mapped is held back and reported.
  - Report Munarium collections and their sources to Purview's data map
    as lineage.
- **Collibra and Alation.**
  - Read classifications and owners for Matrix sources and tables.
  - Write back which reviewed queries and collections use each asset.
- **Enforcement stays in Munarium.** Labels set access classes, and
  Server's own checks enforce them. A catalog outage never opens access:
  documents keep their last known class.

**Size.** M for Purview labels, M for lineage, M for each other catalog.

**Depends on.** The [source permission](connectors.md#source-permissions-carried-into-server)
work for documents, and the Matrix identity crate.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| IN1 | LangChain, LangGraph and LlamaIndex packages (I1) | New `munarium-integrations` repository | M | None for retrieval; core C3 (`memory` set) for memory |
| IN2 | Semantic Kernel, Microsoft Agent Framework, OpenAI Agents SDK and Claude Agent SDK packages (I1) | `munarium-integrations` | M | As IN1 |
| IN3 | OAuth gateway and broker example | `munarium-integrations` | S | Core decision 6 |
| IN4 | Copilot Studio and Microsoft 365 Copilot connector (I2) | `munarium-integrations` | M | IN3, identity work |
| IN5 | Foundry Agent Service tool registration (I2) | `munarium-integrations` | S | IN3, core C1 (tool sets) |
| IN6 | A2A inbound and outbound (I3) | Server | M | Agents AG-01 to AG-05 |
| IN7 | Purview sensitivity labels to access classes (I4) | Matrix, Server | M | Source permissions |
| IN8 | Lineage to Purview, Collibra and Alation (I4) | Matrix, Server, `munarium-integrations` | M | IN7 |

## Decisions needed

1. **Where integration packages live.** **Recommendation:** a new
   `munarium-integrations` repository, with one package per framework and
   its own release cycle, so a framework's fast release pace does not
   drive Server releases.
2. **Graph connectors (pushing content into Microsoft's index).**
   **Recommendation:** no. Munarium is called live so its governance
   applies to every answer.
3. **Unmapped labels.** **Recommendation:** documents with a label that has
   no mapping are held back, never given the lowest class.
