# Third-party notices

The scaffold source includes a LICENSE and Apache-2.0 governance material
adapted from [Munarium](https://github.com/iokaio/munarium). The
[Contributor Covenant attribution](CODE_OF_CONDUCT.md#attribution) records
the conduct policy's upstream source.

Cargo resolves the dependencies listed in [Cargo.lock](Cargo.lock). The
direct dependencies are Axum (MIT), Serde (MIT OR Apache-2.0), subtle
(BSD-3-Clause), Tokio (MIT) and tokio-rustls (MIT OR Apache-2.0).
tokio-rustls brings the TLS listener's stack: rustls (Apache-2.0 OR ISC OR
MIT), rustls-webpki (ISC), rustls-pki-types (MIT OR Apache-2.0), ring
(Apache-2.0 AND ISC), untrusted (ISC) and zeroize (Apache-2.0 OR MIT). ring
is the only cryptography provider; aws-lc-rs and OpenSSL are not in the graph.
The tests also use serde_json (MIT OR Apache-2.0), which Axum already
brings into the graph, and rcgen (MIT OR Apache-2.0) to generate a
certificate set for each test run; rcgen and its dependencies are not linked
into the binary. The transitive pin-project-lite crate is MIT OR Apache-2.0.
Upstream crate notices apply to downloaded sources.
The repository ships synthetic fixtures and no dependency source archive or
model assets. The deterministic reference backend is original code and uses
no model, tokenizer or dataset.

The default `gte` feature adds `ort` and `ort-sys` (MIT OR Apache-2.0),
`libloading` (ISC), Hugging Face `tokenizers` (Apache-2.0), `sha2` and
`serde_json` (MIT OR Apache-2.0), and their transitive dependencies. Review
the exact locked graph and its upstream notices before distribution.

[Alibaba-NLP/gte-modernbert-base](https://huggingface.co/Alibaba-NLP/gte-modernbert-base/tree/e7f32e3c00f91d699e8c43b53106206bcc72bb22)
and [Alibaba-NLP/gte-reranker-modernbert-base](https://huggingface.co/Alibaba-NLP/gte-reranker-modernbert-base/tree/f7481e6055501a30fb19d090657df9ec1f79ab2c)
are attributed to Alibaba-NLP. Both cards declare Apache-2.0; neither
upstream repository contains a LICENSE file. The [Apache-2.0 license](LICENSE)
is included here. Training-data provenance review remains pending, with the
maintainer's acceptance of shipping before it. The repository contains no weights. Release images redistribute
the Alibaba-NLP weights and tokenizers and carry this attribution and the
Apache-2.0 licence text.

The CPU INT8 and CUDA FP16 exports come from those same model
repositories and carry the same stated model-card attribution and licence.
INT8 and FP16 model manifests are included; the backend serves INT8 on
CPU. CUDA FP16 has passed a local pilot; production qualification remains pending.

Microsoft [ONNX Runtime](https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime/1.31.0)
1.31.0 is licensed under MIT. The CPU NuGet package SHA-256 is
`7e35fdb4f5adb62f01e60798e2e5ed05108f5fbbe1cca03fbcc37903cf7c5e3b`.
`dotnet nuget verify --all` verified both Microsoft author and NuGet repository
signatures on 5 December 2026. The installer retains the package's `LICENSE`
and `ThirdPartyNotices.txt` with the extracted library. The nuget.org
`Microsoft.ML.OnnxRuntime.Gpu.Linux` 1.31.0 package tested here has SHA-256
`7cd256a2b6a0713a55bbb7f60b175ff004d462d56a07572a15a2ed07456514d7`;
its Microsoft author and NuGet repository signatures also passed
`dotnet nuget verify --all`; its provider requires CUDA 13.

The CUDA container uses NVIDIA's CUDA 13.1.1 and cuDNN runtime image, pinned
at `sha256:bcc2ddb358d2a64ee3379b184ea3bc46a0926f1b1ec63df136ba61cd4d85f30d`,
with Ubuntu security updates from the 2026-12-05 00:00 UTC snapshot.
NVIDIA distributes those components under the [NVIDIA Deep Learning Container
License](https://developer.nvidia.com/ngc/nvidia-deep-learning-container-license)
and accompanying component terms; NVIDIA proprietary components are licensed
for use on systems with NVIDIA GPUs. The CUDA image has been tested locally;
production qualification remains pending.

The release workflows use `crane` from
[google/go-containerregistry](https://github.com/google/go-containerregistry)
v0.21.2 (Apache-2.0) to copy certified images between registries. The Linux
x86_64 release archive is pinned to SHA-256
`897e7c342db072ba76531246fc18fbf3e8e298688b6ecf98916770984b263866`.
This build-time tool is not included in Lens images or binaries.

The [Dockerfile](Dockerfile) builds on `rust:1.100.1-bookworm` pinned at
`sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85`.
Its minimal runtime libraries and certificate bundle come from `debian:12-slim`
pinned at `sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`,
with packages from the 2026-12-05 00:00 UTC Debian snapshots. The image retains
the copied packages' Debian copyright files and package metadata. The default
image includes the model runtime and INT8 models; the CUDA image also includes
FP16 models.

Before distributing a binary or image, generate and review notices from its
exact shipping dependency graph and runtime image, retain applicable license
texts, and record separate model/tokenizer and dataset rights before any
import or redistribution. See the [artifact design](docs/design/artifacts-and-serving.md).

## Locked dependency licenses

The all-features lock graph includes target-specific packages; distribution must
retain the applicable license texts for the exact built platform.

| Crate | Version | License expression |
|---|---|---|
| ahash | 0.8.12 | MIT OR Apache-2.0 |
| aho-corasick | 1.1.5 | Unlicense OR MIT |
| asn1-rs | 0.7.2 | MIT OR Apache-2.0 |
| asn1-rs-derive | 0.6.0 | MIT OR Apache-2.0 |
| asn1-rs-impl | 0.2.0 | MIT/Apache-2.0 |
| atomic-waker | 1.1.2 | Apache-2.0 OR MIT |
| autocfg | 1.5.1 | Apache-2.0 OR MIT |
| axum | 0.8.9 | MIT |
| axum-core | 0.5.6 | MIT |
| base64 | 0.13.1 | MIT/Apache-2.0 |
| base64 | 0.23.1 | MIT OR Apache-2.0 |
| bit-set | 0.8.0 | Apache-2.0 OR MIT |
| bit-vec | 0.8.0 | Apache-2.0 OR MIT |
| bit-vec | 0.9.1 | Apache-2.0 OR MIT |
| block-buffer | 0.12.1 | MIT OR Apache-2.0 |
| bytes | 1.12.1 | MIT |
| castaway | 0.2.4 | MIT |
| cc | 1.13.0 | MIT OR Apache-2.0 |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 |
| compact_str | 0.9.1 | MIT |
| const-oid | 0.10.3 | Apache-2.0 OR MIT |
| cpufeatures | 0.3.1 | MIT OR Apache-2.0 |
| crossbeam-deque | 0.8.8 | MIT OR Apache-2.0 |
| crossbeam-epoch | 0.9.21 | MIT OR Apache-2.0 |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 |
| crypto-common | 0.2.2 | MIT OR Apache-2.0 |
| daachorse | 3.0.3 | MIT OR Apache-2.0 |
| darling | 0.20.11 | MIT |
| darling_core | 0.20.11 | MIT |
| darling_macro | 0.20.11 | MIT |
| dary_heap | 0.3.9 | MIT OR Apache-2.0 |
| data-encoding | 2.11.1 | MIT |
| der-parser | 10.0.0 | MIT OR Apache-2.0 |
| deranged | 0.5.9 | MIT OR Apache-2.0 |
| derive_builder | 0.20.2 | MIT OR Apache-2.0 |
| derive_builder_core | 0.20.2 | MIT OR Apache-2.0 |
| derive_builder_macro | 0.20.2 | MIT OR Apache-2.0 |
| digest | 0.11.3 | MIT OR Apache-2.0 |
| displaydoc | 0.2.7 | MIT OR Apache-2.0 |
| either | 1.19.0 | MIT OR Apache-2.0 |
| errno | 0.3.14 | MIT OR Apache-2.0 |
| esaxx-rs | 0.1.10 | Apache-2.0 |
| fancy-regex | 0.17.0 | MIT |
| find-msvc-tools | 0.1.17 | MIT OR Apache-2.0 |
| fnv | 1.0.7 | Apache-2.0 / MIT |
| futures-core | 0.3.34 | MIT OR Apache-2.0 |
| futures-task | 0.3.34 | MIT OR Apache-2.0 |
| futures-util | 0.3.34 | MIT OR Apache-2.0 |
| getrandom | 0.2.17 | MIT OR Apache-2.0 |
| getrandom | 0.3.4 | MIT OR Apache-2.0 |
| http | 1.5.0 | MIT OR Apache-2.0 |
| http-body | 1.1.0 | MIT |
| http-body-util | 0.1.5 | MIT |
| httparse | 1.10.1 | MIT OR Apache-2.0 |
| httpdate | 1.0.3 | MIT OR Apache-2.0 |
| hybrid-array | 0.4.15 | MIT OR Apache-2.0 |
| hyper | 1.12.0 | MIT |
| hyper-util | 0.1.21 | MIT |
| ident_case | 1.0.1 | MIT/Apache-2.0 |
| itertools | 0.14.0 | MIT OR Apache-2.0 |
| itoa | 1.0.18 | MIT OR Apache-2.0 |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 |
| libc | 0.2.191 | MIT OR Apache-2.0 |
| libloading | 0.9.1 | ISC |
| log | 0.4.35 | MIT OR Apache-2.0 |
| macro_rules_attribute | 0.2.3 | Apache-2.0 OR MIT OR Zlib |
| macro_rules_attribute-proc_macro | 0.2.3 | Apache-2.0 OR MIT OR Zlib |
| matchit | 0.8.4 | MIT AND BSD-3-Clause |
| matrixmultiply | 0.3.11 | MIT/Apache-2.0 |
| memchr | 2.8.3 | Unlicense OR MIT |
| mime | 0.3.17 | MIT OR Apache-2.0 |
| minimal-lexical | 0.2.1 | MIT/Apache-2.0 |
| mio | 1.2.4 | MIT |
| monostate | 0.1.18 | MIT OR Apache-2.0 |
| monostate-impl | 0.1.18 | MIT OR Apache-2.0 |
| munarium-lens | 1.6.0 | Apache-2.0 |
| ndarray | 0.17.2 | MIT OR Apache-2.0 |
| nom | 7.1.3 | MIT |
| num-bigint | 0.4.8 | MIT OR Apache-2.0 |
| num-complex | 0.4.6 | MIT OR Apache-2.0 |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| oid-registry | 0.8.1 | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| ort | 2.0.0-rc.15 | MIT OR Apache-2.0 |
| ort-sys | 2.0.0-rc.15 | MIT OR Apache-2.0 |
| paste | 1.0.15 | MIT OR Apache-2.0 |
| pastey | 0.2.3 | MIT OR Apache-2.0 |
| pem | 4.0.0 | MIT |
| percent-encoding | 2.3.2 | MIT OR Apache-2.0 |
| pin-project-lite | 0.2.19 | Apache-2.0 OR MIT |
| portable-atomic | 1.15.0 | Apache-2.0 OR MIT |
| portable-atomic-util | 0.2.8 | Apache-2.0 OR MIT |
| powerfmt | 0.2.1 | MIT OR Apache-2.0 |
| ppv-lite86 | 0.2.21 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| r-efi | 5.3.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| rand | 0.9.5 | MIT OR Apache-2.0 |
| rand_chacha | 0.9.0 | MIT OR Apache-2.0 |
| rand_core | 0.9.5 | MIT OR Apache-2.0 |
| rawpointer | 0.2.1 | MIT/Apache-2.0 |
| rayon | 1.12.0 | MIT OR Apache-2.0 |
| rayon-cond | 0.4.0 | Apache-2.0/MIT |
| rayon-core | 1.13.0 | MIT OR Apache-2.0 |
| rcgen | 0.14.12 | MIT OR Apache-2.0 |
| regex | 1.13.2 | MIT OR Apache-2.0 |
| regex-automata | 0.4.19 | MIT OR Apache-2.0 |
| regex-syntax | 0.8.12 | MIT OR Apache-2.0 |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rusticata-macros | 4.1.0 | MIT/Apache-2.0 |
| rustls | 0.23.48 | Apache-2.0 OR ISC OR MIT |
| rustls-pki-types | 1.16.0 | MIT OR Apache-2.0 |
| rustls-webpki | 0.103.17 | ISC |
| rustversion | 1.0.23 | MIT OR Apache-2.0 |
| ryu | 1.0.23 | Apache-2.0 OR BSL-1.0 |
| serde | 1.0.230 | MIT OR Apache-2.0 |
| serde_core | 1.0.230 | MIT OR Apache-2.0 |
| serde_derive | 1.0.230 | MIT OR Apache-2.0 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 |
| serde_path_to_error | 0.1.20 | MIT OR Apache-2.0 |
| sha2 | 0.11.1 | MIT OR Apache-2.0 |
| shlex | 2.0.1 | MIT OR Apache-2.0 |
| signal-hook-registry | 1.4.8 | MIT OR Apache-2.0 |
| slab | 0.4.12 | MIT |
| smallvec | 1.16.4 | MIT OR Apache-2.0 |
| socket2 | 0.6.5 | MIT OR Apache-2.0 |
| spm_precompiled | 0.1.4 | Apache-2.0 |
| static_assertions | 1.1.0 | MIT OR Apache-2.0 |
| strsim | 0.11.1 | MIT |
| subtle | 2.6.1 | BSD-3-Clause |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.9 | MIT OR Apache-2.0 |
| sync_wrapper | 1.0.2 | Apache-2.0 |
| synstructure | 0.13.2 | MIT |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| tokenizers | 0.23.2 | Apache-2.0 |
| tokio | 1.53.3 | MIT |
| tokio-macros | 2.7.2 | MIT |
| tokio-rustls | 0.26.6 | MIT OR Apache-2.0 |
| tower | 0.5.3 | MIT |
| tower-layer | 0.3.3 | MIT |
| tower-service | 0.3.3 | MIT |
| tracing | 0.1.44 | MIT |
| tracing-core | 0.1.36 | MIT |
| typenum | 1.20.1 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-normalization-alignments | 0.1.12 | MIT/Apache-2.0 |
| unicode-segmentation | 1.13.3 | MIT OR Apache-2.0 |
| unicode_categories | 0.1.1 | MIT OR Apache-2.0 |
| untrusted | 0.9.0 | ISC |
| version_check | 0.9.5 | MIT/Apache-2.0 |
| wasi | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| wasip2 | 1.0.4+wasi-0.2.12 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| windows-link | 0.2.1 | MIT OR Apache-2.0 |
| windows-sys | 0.52.0 | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 |
| windows_aarch64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_aarch64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| wit-bindgen | 0.57.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| x509-parser | 0.18.1 | MIT OR Apache-2.0 |
| yasna | 0.6.0 | MIT OR Apache-2.0 |
| zerocopy | 0.8.63 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy-derive | 0.8.63 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zeroize | 1.9.2 | Apache-2.0 OR MIT |
| zmij | 1.0.23 | MIT |
