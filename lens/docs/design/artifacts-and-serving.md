# Artifacts and offline serving

Each stage has an immutable manifest. Release images include the
verified models; operators may replace a stage with a read-only verified mount.
The shipping image pins its base image and runtime dependencies. Lens makes no
runtime downloads. The 1.5.2 distribution decision supersedes the earlier
verified-fetch and separate-bundle design.

| Manifest section | Required fields |
|---|---|
| Schema and identity | Format version, stage, immutable served model name, canonical manifest digest method and expected digest. |
| Upstream | Model and tokenizer repositories and exact revisions, format, attribution, license and redistribution decision for every artifact. |
| Files | Relative paths, byte sizes and SHA-256 per file. Include tokenizer, templates, configuration and all weight parts. |
| Execution | Runtime version and build, precision and quantization parameters, device class, embedding dimensions/truncation and normalization, query and passage instructions, rerank template and tie policy. |
| Checks | Content-free cold-start probe revision, length and batch limits, expected shape and applicable numerical tolerance. Record image digest and qualification receipt references alongside the verified profile. |

The model artifact owner freezes canonical serialization and digest vectors
before exporting the manifest format. A change to weights, tokenizer, precision,
instructions or vector interpretation gets a distinct identity. Key caches,
readiness, enrollment and routing by the full approved binding. A new embedding
identity requires a new compatible index.

For the shipped gte pair, bind Server to the names advertised by `/v1/models`
and omit query, passage and rerank instructions. The 768-dimensional
embedding needs Server 1.5.2 or later; Server 1.5.1 can use the reranker.
See the [compatibility and binding example](../../README.md#using-lens-with-munarium-server).

1. Use the bundled models or provide an operator-managed directory and pinned
   manifest digest. Keep operator mounts read-only.
2. Validate the configured manifest and all referenced bytes before loading.
   Load only the permitted format, with remote or artifact-supplied code disabled.
3. Run the synthetic probe against the loaded instance. Report ready only when
   load, identity and response validation all pass. Keep startup diagnostics
   limited to approved identifiers and fixed error categories.

Terminate authenticated transport at the service or a trusted, scoped ingress
with protected forwarding. Choose the deployment credential scheme with IR-1,
verify rotation and revocation, and restrict network access to approved Server
replicas/builders and control probes. Never emit credentials, input text,
returned embeddings or passages in logs. [Serving guide](../operations/serving.md)
