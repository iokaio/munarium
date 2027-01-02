# Configuration

Lens is configured only through environment variables, read once at startup by
`src/config.rs`. There is no configuration file and no command-line flag; any
argument to the binary is an error (`src/main.rs`). An invalid value stops
startup with a message that names the variable and not its value. The
maintained table is in the
[local development guide](../guides/local-development.md#reference-backend).

## Listener and authentication

| Variable | Default | Accepted values and effect |
|---|---|---|
| `LENS_HOST` | `127.0.0.1` | An IP address. A non-loopback address needs one of the next two settings or startup fails. |
| `LENS_PORT` | `8787` | 0 to 65535 |
| `LENS_SERVICE_BEARER_FILE` | unset | Path to a file holding 64 lowercase hexadecimal characters, with an optional final LF or CRLF. When set, all routes except `/healthz` require that bearer. An unreadable or malformed file stops startup. |
| `LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK` | `0` | `0` or `1`. `1` permits a non-loopback listener without a bearer, for isolated development only. A configured bearer still applies. |

## Transport (from 1.6.0)

| Variable | Default | Accepted values and effect |
|---|---|---|
| `LENS_TLS` | `enabled` | `enabled` or `disabled`. Any other value stops startup. `disabled` is the only way to serve plain HTTP; Lens then logs a warning at startup. |
| `LENS_TLS_CERT_FILE` | unset | Path to a PEM file holding the leaf certificate first, then any intermediates. Required unless `LENS_TLS=disabled`; setting it with `disabled` stops startup. |
| `LENS_TLS_KEY_FILE` | unset | Path to a PEM file holding one private key that matches the leaf. Required unless `LENS_TLS=disabled`; setting it with `disabled` stops startup. |

With TLS enabled, a missing, unreadable, non-PEM or over 1 MiB file, or a key
that does not match the certificate, stops startup with a message that names
the setting. Lens checks the files before it binds the port or loads a model.
The listener offers TLS 1.2 and 1.3 with ALPN `http/1.1` and does not answer
plain HTTP. Lens makes no outbound call, so there is no CA bundle setting.
Source: `src/config.rs`, `src/tls.rs`,
[serving guide](../operations/serving.md#tls).

## Stages, device and models

| Variable | Default | Accepted values and effect |
|---|---|---|
| `LENS_EMBEDDING_BACKEND`, `LENS_RERANKING_BACKEND` | `disabled` for a bare binary; `gte` in the release images, and whenever a `models` directory sits beside the executable | `disabled`, `reference` or `gte` |
| `LENS_DEVICE` | `auto` | `auto`, `cpu` or `cuda`. `auto` picks CUDA with FP16 only when the build has the `cuda` feature and the provider and a startup probe succeed, otherwise CPU with INT8. `cuda` never falls back; the stages stay unready when CUDA is unavailable. |
| `LENS_EMBEDDING_ARTIFACTS`, `LENS_RERANKING_ARTIFACTS` | unset | Directory of a gte stage, replacing the baked models. Set together with the digest below. Required for a gte stage when no bundled models exist. |
| `LENS_EMBEDDING_MANIFEST_SHA256`, `LENS_RERANKING_MANIFEST_SHA256` | unset | Lowercase hex SHA-256 of that directory's `lens-manifest.json`. It must equal the pinned manifest for the resolved device. |
| `LENS_REFERENCE_DIMENSIONS` | `1024` | 1 to 4096. Dimension of the reference backend's vectors and part of its served name. |

## Request limits and admission

Limits apply per stage and per process. The defaults are placeholders for local
checks, not measured capacity.

| Variable | Default | Range | Meaning |
|---|---|---|---|
| `LENS_MAX_BODY_BYTES` | `262144` | 1 to 16777216 | Largest request body |
| `LENS_MAX_ITEMS` | `64` | 1 to 4096 | Most embedding inputs or rerank documents per request |
| `LENS_MAX_INPUT_TOKENS` | `512` | 1 to 1048576; the gte models need 3 to 8192 or the stage does not load | Most tokens per input, or per query and document pair, including special tokens |
| `LENS_MAX_BATCH_TOKENS` | `16384` | 1 to 16777216 | Most tokens per request |
| `LENS_MAX_CALL_TOKENS` | Smaller of the input and request token limits (normally 512) | From that default to the request token limit | Most positions including padding per model call. |
| `LENS_MODEL_THREADS` | Available processors divided among configured GTE stages, at least one | 1 to 1024 | ONNX Runtime intra-operation threads per stage. |
| `LENS_MAX_IN_FLIGHT` | `4` | 1 to 1024 | Concurrent executions per stage |
| `LENS_MAX_QUEUE` | `16` | 0 to 65536 | Requests allowed in each preparation and execution queue per stage |
| `LENS_QUEUE_TIMEOUT_MS` | `1000` | 1 to 60000 | Applies separately to each wait for a tokenizer and for execution. Either timeout returns 503 `overloaded` |

## Variables that no longer exist

`LENS_*_BUNDLE`, `LENS_*_BUNDLE_REVISION`, `LENS_MODEL_CACHE_DIR`,
`LENS_MODEL_FETCH_TIMEOUT_SECS` and the `fetch` subcommand belonged to the
runtime fetcher removed in 1.5.2. The `qwen3`, `fetch` and `cross-encoder`
cargo features are also gone. Do not generate configuration that uses them.
Source: [changelog](../../CHANGELOG.md).
