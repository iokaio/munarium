# Server reference

Material to look up: formats, compatibility rules and the experimental platform profiles. The
API reference itself is in [../api](../api/rest.md), which keeps its path because tests, CI and
the console read it there. The index of all Server documentation is [../README.md](../README.md).

| Document | What it is |
|---|---|
| [settings.md](settings.md) | Generated Server environment settings with types, defaults, secret handling and restart requirements |
| [citation-locators.md](citation-locators.md) | The precision each response surface gives a citation, and the gaps |
| [wire-compatibility.md](wire-compatibility.md) | Integer carriers and store limits, the unknown-field and presence policy, and SDK boundaries |
| [platform-stage1.md](platform-stage1.md) | The experimental `platform-v1` authority profile: mTLS peers, tenants, decision records |
| [platform-stage2.md](platform-stage2.md) | Experimental Stage 2 action records: archives, lifecycle events and exact acknowledgements |

Reference pages that stay elsewhere:

| Document | What it is |
|---|---|
| [Capability report](../api/capabilities.md) | Versioned observations and catalogue |
| [../api/rest.md](../api/rest.md) | REST guide and route map |
| [../api/grpc.md](../api/grpc.md) | gRPC connections, metadata and transport gaps |
| [../api/grpc-reference.md](../api/grpc-reference.md) | Generated gRPC reference |
| [../api/errors.md](../api/errors.md) | Problem-slug registry |
| [../api/openapi.json](../api/openapi.json) | Generated OpenAPI document |
| [../tokenbudgets.md](../tokenbudgets.md) | The eight per-call output ceilings and how to set them |
| [../embedded-support.md](../embedded-support.md) | Which crates are supported as Rust libraries |
| [The configuration table](../../README.md#configuration-env-vars) | Common Server settings and deployment notes |
