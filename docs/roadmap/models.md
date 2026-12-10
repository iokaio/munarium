<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Model access

## Microsoft Foundry model access

An optional integration with Microsoft Foundry (formerly Azure AI Foundry)
for model access is planned for 1.7. Operators could point Server at
embedding, rerank and completion models deployed in their own Foundry
project. Server would authenticate with Microsoft Entra ID, using the
identity described in [Cloud identity for Server
deployments](identity.md#cloud-identity-for-server-deployments), or with a Foundry
API key supplied through a credential reference.

The integration would be off by default. Foundry embedding and rerank
models would use the existing governed inference path, with the same
enrollment, conformance probe, daily token budgets, outbound TLS rules and
audit as any other inference endpoint. Foundry completion models would be
a provider configuration like the existing hosted providers. Server would
send nothing to Foundry unless an operator configures it.

**1.6 today.** Server calls the operator's own model endpoints:
Anthropic, OpenAI, OpenRouter, native Ollama and `openai-compatible`
endpoints such as Lens. An `openai-compatible` endpoint accepts an
optional static bearer credential, not an Entra token.
[Inference endpoints](../../server/docs/guides/inference-endpoints.md)

**Workaround.** Use Lens or another `openai-compatible` endpoint inside
your network.
