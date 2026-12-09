# Overview: what Munarium is and why it exists

Part of the [agent documentation](README.md). Describes published Server 1.6.0.

## What it is

Munarium Server stores what an AI application knows and can show where each answer came from.
It combines three things in one service:

- **A fact ledger.** Applications propose claims (subject, key, value). The Server records every
  claim, applies governance rules as it writes, and keeps history. A correction is a new row
  that supersedes the old one.
- **Document retrieval.** Applications upload documents, declare how to chunk and index them (a
  *shape*), and declare which collections an application may search and how (a *runbook*). A
  question is a *turn* in a *session*; it returns matching passages with a provenance envelope,
  and optionally a model-written answer that cites them.
- **A provider gateway.** Model calls go through the Server using the operator's own provider
  keys (Anthropic, OpenAI, OpenRouter, or a local Ollama), with token budgets and a record of
  each invocation.

## Why it exists

An application that answers from documents and remembered facts has to be able to say what it
knew at a given moment, who was allowed to see it, and which source supports each statement.
Munarium puts those guarantees below the application, in the service's write and read paths, so
that application code cannot skip them. Source: [README.md](../../README.md),
[server/README.md](../../server/README.md).

## Components and repositories

| Component | Repository and path | Role |
|---|---|---|
| Server | `iokaio/munarium`, `server/` | The service. Rust. Published as `docker.io/iokaio/munarium` |
| Clients | `iokaio/munarium`, `clients/` | SDKs for Rust, Python, .NET and Java over REST and gRPC |
| Matrix | [iokaio/munarium-matrix](https://github.com/iokaio/munarium-matrix/blob/6c1a506859f5e3fb2a67d5980fef319e44c227fd/README.md) | Optional. Structured evidence from databases and file exports, and since Matrix 1.5.2 a local folder source and dated query documents. Published separately as `docker.io/iokaio/munarium-matrix` |
| Lens | [iokaio/munarium-lens](https://github.com/iokaio/munarium-lens/blob/1f9e7fc2ba6c85313fc9d8b5930f02717770b468/README.md) | Optional. A self-hosted embedding and reranking endpoint, published as `docker.io/iokaio/munarium-lens`. The recommended companion for semantic search |
| Demo | [iokaio/munarium-demo](https://github.com/iokaio/munarium-demo) | Example applications and datasets |

Use Server alone for document search, grounded chat and the fact ledger. Add Matrix when answers
also need rows from a database. Add Lens when questions use different words from the source
documents. See [integrations.md](integrations.md).

## Key concepts

| Term | Meaning |
|---|---|
| Tenant | The isolation boundary. A bearer token selects exactly one tenant; there is no cross-tenant read path outside the Admin API |
| uid | The end user on whose behalf a call is made, sent as `X-Munarium-Uid`. It attributes audit rows. The Server does not authenticate users; the layer in front of it does |
| Version | A ledger lineage (`version_id`). Claims, facts, anchors and promises belong to one |
| Claim, fact | A claim is a proposed statement. An accepted claim becomes a fact. A claim that governance blocks is recorded as `disputed`, not dropped |
| Pin (`as_of_seq`) | A sequence number that bounds a read. One pin bounds facts, anchors, promises, counters and entities together |
| Shape | A versioned YAML document that declares chunking and indexing for a collection |
| Runbook | A versioned YAML document that declares collections, their access levels, retrieval settings, model policy and the steps that build and approve an index |
| Collection | A set of indexed documents with an access level and compartments |
| Session, turn | A session pins a runbook version and the caller's access. A turn is one question in it |
| Provenance envelope | The record returned with retrieval results: which index version and sources produced them |
| Source | The bytes of one uploaded document, stored per tenant and logical path. Uploading changed bytes to the same path replaces the current source; earlier text survives only in retained index versions |
| Capability token | A short-lived signed token carrying an access level, compartments and scopes, minted by `POST /v1/access-tokens` |

The language-independent explanations are in
[clients/docs/concepts](../../clients/docs/concepts/README.md).

## Invariants

These hold on every path and are enforced by the conformance suite under `server/conformance/`.
Code you write must not assume otherwise.

1. **The ledger is append-only.** A correction supersedes; nothing is updated in place.
2. **Governance is in the command path.** A blocked claim is stored with status `disputed`. An
   HTTP success on a write does not mean the claim was accepted: read the claim's status.
3. **One pin bounds everything.** A read at `as_of_seq` sees a consistent point in time.
4. **Every retrieval answer carries a provenance envelope.**
5. **Access narrows and never widens.** A session snapshots the caller's level and compartments;
   a turn cannot reach a collection the session could not.
6. **Tenants are isolated** by the token on every request.
7. **Migrations are additive.** An older image cannot open a database that a newer one migrated.
   Roll back by restoring a backup taken before the upgrade.

Source: [README.md](../../README.md#the-invariants),
[server/docs/security-posture.md](../../server/docs/security-posture.md),
[server/conformance/SCENARIOS.md](../../server/conformance/SCENARIOS.md).

## Compatibility promises

Since 1.0.0 the project commits to a stable wire contract (the Munarium Memory Protocol under an
N and N−1 policy), a stable `MUNARIUM_*` configuration contract and additive-only migrations.
Client libraries support the current Server minor and the one before it; 1.6.0 clients support
Server 1.6 and 1.5. Source: [server/CHANGELOG.md](../../server/CHANGELOG.md),
[clients/compatibility.json](../../clients/compatibility.json).

## Licence

Apache-2.0. Munarium Enterprise is a separate proprietary distribution and is not in this
repository. Source: [README.md](../../README.md#licensing).
