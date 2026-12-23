# Matrix packaging: merge, bundle or keep separate

**Superseded in part, 22 December 2026.** The Matrix source was imported into `matrix/`, so the recommendation to keep separate repositories no longer describes this repository. The Cargo workspaces were not unified. The analysis of images, processes and the wire contract still applies, and the risks listed under [Option C](#option-c-merge-the-repositories) remain open work. See [repository layout and migration status](../../../docs/monorepo.md). The text below is unchanged.

**Status: proposed analysis, 4 December 2026.** This page answers a maintainer question: should Munarium Matrix be merged into Munarium, or kept separate and deployed separately? It lists the advantages, disadvantages, effort and tasks for shipping both as one platform container image, and covers deployment options for each path. It records no decision.

**Publication update, 4 December 2026.** Matrix 1.5.0 is the first published Matrix image, signed and available as `docker.io/iokaio/munarium-matrix:1.5.0` and `:latest` for AMD64 and ARM64. Its index digest is `sha256:e779be9f447b1b0bb4e4947e045a03651df89ca3151b7a5d9339100c80607fc7`. The publisher revision is [67074b7](https://github.com/iokaio/munarium-matrix/commit/67074b7692ed0e80553aba2c735a378932966a95); the Server consumer and CI pin match it, while the audited extraction remains at `2203173`. Earlier publication and submodule statements below describe the inspected snapshot.

**Sources inspected.** This repository at `feat/clearview` (`5cd66b6`), its `matrix/` submodule pointer (`15a5693`) and the Matrix integration branch `clearview/matrix-integration` at [`e25945b`](https://github.com/iokaio/munarium-matrix/tree/e25945b1695a63a6c0ba916c046d6c523055e29d), treated as Matrix's current state. Matrix links below are pinned to that revision. Statements marked *inference* are reasoned from these sources rather than measured. No image was built, no container was run and no cloud resource was used for this analysis.

## Recommendation

**Keep the two codebases in separate repositories and keep them as separate processes. Default to two images. Offer a platform bundle as a deployment convenience: a pinned compatibility pair and an umbrella install. Build a single combined image only if a single-artifact distribution is a hard requirement, such as air-gapped delivery. If you build one, run each binary in its own container from that shared image, never both under a supervisor in one production container.**

The reasons, in order:

1. **The boundary is deliberate and recent.** Matrix left this repository at 1.2.0 ([CHANGELOG](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/CHANGELOG.md)), and ClearView's M1 work is still removing the remaining Matrix copies from Server ([Matrix and Lens handoffs](repository-handoffs.md)). A repository merge would reverse work in progress and the 3 December submodule decision ([competitive alignment](competitive-alignment.md#matrix-submodule-decision)).
2. **The two processes have different trust profiles.** Matrix holds customer database credentials and reaches customer sources behind an egress allowlist. Server holds model-provider and signing secrets and is the governance authority. Matrix "never writes a Server table" and "never calls a model provider" ([architecture](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/docs/architecture.md)). Running both in one process or one container removes the operating-system boundary that makes those statements easy to enforce.
3. **They scale differently.** Matrix splits into `control`, `query`, `sync` and `reconcile` roles so that "a hung CDC stream cannot consume interactive query capacity". Server separates serving from its optional builder group ([scaling](scale-out.md)). Each needs independent replica counts, and the `platform-v1` profile requires exactly one Server process.
4. **Image packaging is the cheap part.** Both builds already use the same base images, cross-compilation recipe, toolchain, musl target and TLS stack (see [Build and supply chain](#build-and-supply-chain)). The real cost of a combined image is in release ownership, versioning, CI and qualification, not compilation.

The recommendation would change under the conditions in [What would change this recommendation](#what-would-change-this-recommendation).

## Options compared

The question mixes three separate kinds of merge:

- **Repository merge.** One Git repository and Cargo workspace.
- **Image merge.** One OCI image that contains both binary sets.
- **Runtime merge.** One process, or one container that runs both processes.

Any of them can happen without the others. This analysis evaluates the following options:

| | A. Status quo | B1. Platform bundle | B2. Combined image | C. Repository merge |
|---|---|---|---|---|
| Repositories | Two | Two | Two | One |
| Images | Two | Two, pinned as a pair | One image with four binaries | One or two |
| Processes | Separate | Separate | Separate containers from the same image | Separate (runtime merge is not recommended) |
| Helm | Two charts, two releases | Umbrella chart or documented two-release install | Umbrella chart, with one `image` value for both | One chart |
| Contract and versions | Unchanged | Unchanged, plus a pair manifest | Unchanged wire contract; a new image version line | The wire contract becomes internal unless it is preserved deliberately |
| Security isolation | Strong | Strong | Strong at runtime; both packages are present in every pod | Depends on the runtime choice |
| Independent patching | Yes | Yes | No; any CVE rebuilds both | No |
| Contributor story | Clear and documented | Clear | Clear, with a third release artifact | Reverses the 1.2.0 split |
| Effort | None | **S**, 5–10 engineer-days | **M–L**, 20–35 engineer-days (+5–8 for an all-in-one mode) | **XL**, 40–70 engineer-days |
| Recommended | Yes, as the default | Yes, if a single install is wanted | Only for single-artifact distribution | No |

Effort figures assume one engineer who knows both repositories. They include local validation but exclude waiting on review, CI and cluster qualification. They are estimates, not measurements.

## Current architecture and coupling

### Process and wire boundaries

- **Two binaries, two images.** Server ships `munarium-server` and `mmctl` ([Dockerfile](../../Dockerfile)). Matrix ships `munarium-matrix` and `mxctl` from its own [Dockerfile](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/Dockerfile). Ports do not overlap: Server uses 8080, 50051 and 9090, and Matrix uses 8180, 50151 and 9190. The Matrix Dockerfile notes this explicitly, so the two can already share a pod or host.
- **Calls go both ways over HTTP.** Matrix seals evidence into Server and reads its ledger (`MUNARIUM_MATRIX_SERVER_URL`, with a token reference). Server calls Matrix's `query` role to execute data views on the turn path (`MUNARIUM_MATRIX_BASE_URL` and `MUNARIUM_MATRIX_TOKEN` in [config.rs](../../src/munarium-server/src/config.rs) and [runbooks_api.rs](../../src/munarium-server/src/runbooks_api.rs)). With no base URL configured, a runbook that declares data views fails verification instead of passing ([Helm values](../../deploy/helm/munarium/values.yaml)).
- **No crate dependency in either direction.** Matrix's ground rule 1 forbids it and is enforced by `scripts/boundaries.py` in Matrix CI. [Server architecture](../concepts/architecture.md) excludes Matrix crates from `munarium-server`. The [Matrix architecture](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/docs/architecture.md) records that this rule is why Matrix uses a thin REST client rather than the Server's Rust SDK.
- **The wire contract is versioned separately.** The contract is `0.1.0` in both trees. Server pins the publisher's consumer export, bundle digest and publisher revision in [`matrix_pin.rs`](../../src/munarium-core/src/matrix_pin.rs). [Server CI](../../../.github/workflows/server-ci.yml) checks out `iokaio/munarium-matrix` at that exact revision for the `contract.matrix` gate in [gate-catalog.json](../../tools/gate-catalog.json). The `matrix/` submodule this analysis inspected was removed on 4 December 2026 ([decision](competitive-alignment.md#matrix-submodule-decision)), so the publisher pin and the audited contract extraction are the only Matrix revisions the Server carries.
- **A startup version check guards the pair.** At startup, Matrix compares its configured `TARGET_SERVER_VERSION` (default `1.0.0`) with Server's `/version`. A different major version stops Matrix. A minor difference produces a warning or error that names which side is behind. An unreachable Server is a diagnostic only ([compat.rs](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/src/munarium-matrix-server/src/compat.rs)). *Inference:* in a combined image the pair is fixed at build time, so this check becomes a consistency assertion rather than a deployment safeguard.
- **Cross-repository testing already exists.** Matrix's [`matrix-server-contract`](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/.github/workflows/matrix-server-contract.yml) workflow builds the real Server from `iokaio/munarium` main on every push and pull request, and daily. It runs the compose tier against that Server. This is the integration evidence a bundle would rely on.

### Data stores and migrations

- **Server** uses PostgreSQL 16 with pgvector, with 59 additive migration files up to `0088` in `munarium-store-pg`. Its Helm chart provisions a CloudNativePG cell ([values](../../deploy/helm/munarium/values.yaml)).
- **Matrix** uses PostgreSQL schema `matrix` under a `matrix_owner` role that is denied `public`, with 7 migrations. Its chart "does NOT create" the database or role; the operator provisions them ([values](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/deploy/helm/munarium-matrix/values.yaml)). The store sets `search_path` to `matrix, public` so that sqlx's `_sqlx_migrations` table is created in `matrix` ([store](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/src/munarium-matrix-store/src/lib.rs)).
- **Each process migrates its own store at startup.** Neither process touches the other's tables. *Inference:* a shared PostgreSQL server or database is technically possible because the schemas and migration tables do not collide. However, Server's role must then be denied the `matrix` schema, and Matrix's role must be denied Server's schema. The ordering constraint is weak: Matrix starts without Server and refuses at seal time.

### Identity, tenancy and authorization

- Matrix seals into Server with a Server bearer token scoped to **Matrix's own tenant**. Server refuses an evidence manifest whose declared tenant differs from the token's tenant (Matrix [docker-compose.yml](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/docker-compose.yml) comments).
- Server calls Matrix with `MUNARIUM_MATRIX_TOKEN` and a user ID. Both services use static tokens in the charts, and production is expected to replace them through each service's auth mode.
- Matrix resolves source credentials by name at call time (`MUNARIUM_MATRIX_SECRET_<NAME>`). It applies a default-deny egress allowlist per data source, and its roles do not mount routes they do not serve.
- **Environment namespace.** Both services read variables beginning with `MUNARIUM_MATRIX_`. Server uses them as a client of Matrix, and Matrix uses them as its own configuration. *Inference:* in separate containers this is harmless. In one container under a supervisor that shares one environment, Server would see Matrix's source credentials, and the two meanings of the prefix would need explicit separation.

### Build and supply chain

Measured from both `Cargo.lock` files and Dockerfiles:

| Aspect | Server | Matrix | Reconciliation needed for one image |
|---|---|---|---|
| Base images | `rust:1-alpine`, `tonistiigi/xx:1.8.0`, `distroless/static-debian12:nonroot` | The same digests | None |
| Toolchain | `rust-toolchain.toml` and the Dockerfile pin `1.100.1` | The same pin in both | None |
| Target | Static musl, amd64 and arm64, `xx-verify --static` | The same | None |
| TLS | rustls 0.23.46 with ring 0.17.14; OpenSSL and native-tls banned in [deny.toml](../../deny.toml) | The same versions; also bans AWS-LC in `scripts/boundaries.py` | Apply the AWS-LC ban to Server's graph too. Server's lockfile has no AWS-LC today, but no tracked Server check that prevents it was found. |
| Shared crates | 458 external packages | 347 external packages | 315 overlap; 64 of them resolve to different versions (mostly patch level). Matrix adds 32 crates, including the `tiberius-ng` SQL Server driver, `sqlparser`, `rkyv` and `rust_decimal`. |
| Size policy | The Dockerfile comment still says "Target < 30 MB" | The 30 MB gate and size-optimized profile were removed by maintainer decision (`bd2de16`) | A combined image will not meet a 30 MB target (*inference*: it carries four release binaries). Decide whether any size policy applies. |
| Published image | `docker.io/iokaio/munarium`, signed by a release-owning workflow ([CONTAINER.md](../../CONTAINER.md)) | No Matrix image has been published. Matrix 1.5.0, versioned in step with Server 1.5.0, is the release in preparation, and its chart still says there is "no official public image location for the open edition". | Release ownership and the signing identity must be decided first. |

Separate images built from separate lockfiles need no crate reconciliation. Version differences matter only for a repository merge into one workspace.

### Versions, release cadence and clients

- Server is at 1.4.0 published and 1.5.0 in progress. Matrix's service, image, chart app version and three clients share one version, 1.2.0 ([CHANGELOG](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/CHANGELOG.md)).
- The Matrix 1.0 commitments are the wire contract, the asset grammar, the refusal registry and the adapter interface, under semantic versioning.
- Server SDKs live in [`clients/`](../../../clients/), and Matrix's Python, .NET and Java clients live in the Matrix repository. Server's `mmctl` still carries the legacy `mmctl matrix` commands, which are under M1 transfer.

### Licensing and editions

Both repositories are Apache-2.0, and each image carries its own `LICENSE`, `NOTICE` and `THIRD_PARTY_NOTICES.md` under `/usr/share/licenses/<component>/`. **Munarium Matrix Enterprise**, a separate proprietary product, adds analytics adapters through the public `SourceAdapter` trait ([README](https://github.com/iokaio/munarium-matrix/blob/e25945b1695a63a6c0ba916c046d6c523055e29d/README.md)). *Inference:* a combined open-source image must never contain Enterprise adapters. A repository merge would make the public adapter seam a crate inside the Server repository, which affects how the Enterprise build consumes it.

### CI

| Repository | Workflows |
|---|---|
| Server | `server-ci.yml` (`platform-authority`, `lint-test`, `embedded-datastore`, `cargo-deny`, `terraform`), `clients-ci.yml`, `dco.yml`, `repo-hygiene.yml` |
| Matrix | `matrix-ci.yml` (`gates`, `contract`, `test`, `image`, `clients`), `matrix-server-contract.yml`, `dco.yml`, `repo-hygiene.yml` |

Server's ordinary CI does not build the release image; publication goes through the release-owning workflow named in [CONTAINER.md](../../CONTAINER.md). Changes to the Server workflow are coupled to the gate catalog, CI baseline, equivalence checker and regression controls ([AGENTS.md](../../../AGENTS.md#server-ci-changes-coupled-files-and-required-preflight)). `.github/` is maintainer-controlled in both repositories.

### Resource and scaling profiles

- **Server** serves interactive retrieval and model-backed turns. Its optional builder group runs durable build jobs and can need large ephemeral staging volumes ([scaling](scale-out.md)). `MUNARIUM_REPLICA_COUNT` divides provider rate limits.
- **Matrix** runs interactive queries on `query` replicas and long-running materialization (`sync`) and reconciliation (`reconcile`) workers. It keeps queues, budgets and breakers per role. The chart defaults to 100m CPU and 128Mi memory requested, with limits of 1 CPU and 512Mi.
- *Inference:* Matrix's sync workers scale with source count and change volume, while Server scales with users and builds. Any packaging that forces a fixed ratio between them wastes capacity or starves one side.

## Option A: keep separate (status quo)

**Advantages**

- Preserves ground rule 1, the 1.2.0 split, the submodule decision and M1 without rework.
- Each component patches and releases independently. A CVE in a SQL Server driver does not force a Server image rebuild, and the reverse also holds.
- Each image contains only its own code, which minimizes the attack surface and scanner noise for each pod.
- The contributor story is clear: two repositories, each with its own `AGENTS.md`, CI and gates.
- Independent scaling and rollback come with no extra work.

**Disadvantages**

- Operators install and configure two releases, two databases or schemas, and two token pairs.
- The compatible pair is not captured in one artifact. Today it is spread across `TARGET_SERVER_VERSION`, the Server pin and documentation.
- Matrix has no official published image yet, so evaluators must build it themselves.
- Air-gapped transfer means moving two images, two charts and their signatures.

**Risks.** Version drift between independently upgraded components. This is mitigated by the startup check, the typed refusal at seal time and the daily real-Server job.

**Effort.** None. Optional improvements are under option B1.

## Option B1: platform bundle (two images, one install)

This option keeps both images. It adds a **pair manifest** that names a Server image digest, a Matrix image digest, the contract version and the bundle digest. It also adds an **umbrella install**: either a Helm umbrella chart that depends on both charts, or a documented two-release install with one values file.

**Advantages.** It gives one versioned "platform" unit to install, verify and transfer without changing either codebase or image. It keeps independent patching, because a new pair can bump one digest. Air-gapped delivery becomes one bundle (two images, two charts and the manifest) with one verification step.

**Disadvantages.** It adds a third version line and an owner for it. The Server chart says Matrix installs "as its OWN release beside this one … never as a sub-chart, because ground rule 1 keeps the trees apart" ([values](../../deploy/helm/munarium/values.yaml)). *Inference:* ground rule 1 concerns crates, so a chart dependency is a deployment edge, not a code edge. Still, the comment records an intent that an umbrella chart would revise. Putting the umbrella in the platform hub (`iokaio/munarium-platform`) rather than in either component avoids that.

**Effort.** **S**, about 5–10 engineer-days. That covers the pair manifest and its verification script (2–3), the umbrella chart or install guide (2–3), a compose profile that runs both published images (1), documentation (1–2) and a Matrix image publication decision (outside this estimate).

## Option B2: one combined platform image

One OCI image contains `/munarium-server`, `/mmctl`, `/munarium-matrix` and `/mxctl`, with both license directories. Because distroless has no shell, the container's `command` selects the binary. The same image runs as the Server Deployment and as each Matrix role Deployment.

**Advantages**

- One digest, one signature, one SBOM and one vulnerability report per platform release. This makes the biggest difference for air-gapped and regulated transfer.
- The compatible pair is guaranteed by construction.
- Clusters pull and cache one image instead of two. *Inference:* the saving is small, because both images already share the same distroless base layer.

**Disadvantages and risks**

- **Coupled patching.** Every security fix in either dependency graph rebuilds and re-releases the whole platform, which defeats Matrix's independent cadence.
- **Wider attack surface for each pod.** Every Server pod carries Matrix's database drivers and SQL parser, and every Matrix pod carries Server's extraction, retrieval and provider code. The code is unused, but scanners report it and an attacker who gains code execution can reach it.
- **Image size.** The image carries four release binaries and two notice sets. It will not meet the 30 MB target still written in Server's Dockerfile, so a size policy needs a decision.
- **Version identity.** Image tags currently equal the component version (Server `1.4.0`; Matrix `1.2.0`). A combined image needs its own version and labels that name both component versions and source revisions.
- **Release ownership.** Server images are signed by a release-owning workflow in a separate repository, and Matrix has no publication path yet. Someone must own a workflow that builds from two pinned sources. That workflow cannot live in Server's ordinary build, because nothing tracked outside `matrix/` may require the submodule ([AGENTS.md](../../../AGENTS.md)).
- **Rollback.** Rolling back the image rolls back both components. Server migrations `0041`–`0042` already prevent an image-only downgrade, and an image rollback after a Matrix-only fix would also revert that fix.
- **Running both processes in one container** would need a supervisor, which distroless lacks. That adds a new binary to write and audit, merges two environments, hides one process's crash behind the other's health and prevents independent scaling. It is acceptable only for a laptop or evaluation mode, and Matrix's own `all` role already serves that purpose for Matrix.

**Contract and versions.** The wire contract, consumer pin and Matrix's semantic-versioning commitments are unchanged. The pair inside one image is still verified by the contract pin and the startup check.

## Option C: merge the repositories

The Matrix workspace (16 crates plus conformance), contract, clients, chart and CI would move back into this repository, with or without its history.

**Advantages.** Atomic cross-component changes, one CI and one issue tracker. One dependency resolution would remove the 64 duplicate-version crates. Contract changes would no longer need publisher pins.

**Disadvantages and risks**

- Reverses the 1.2.0 split, the M1 removal plan and the 3 December submodule decision, all recent and deliberate.
- Unifying the Cargo workspaces would make Server's build and `cargo-deny` gate absorb Matrix's 32 extra crates and their license and advisory exceptions. The two deny policies differ (for example, `multiple-versions` is `warn` in Server and `allow` in Matrix).
- Unless the contract is preserved deliberately, it tends to become an internal interface. That weakens the property that keeps evidence identity reproducible across independently deployed versions.
- Server CI's coupled gate catalog and baseline would need a large, audited change. Matrix's required checks and DCO history would need migration. External contributors would lose the small, focused Matrix repository.
- The Enterprise adapter build would consume the public adapter seam from a much larger repository.
- None of this is required to ship one image, because option B2 delivers that without a repository merge.

**Effort.** **XL**, about 40–70 engineer-days, mostly workspace and gate unification, CI baseline rework, client and documentation moves, and re-qualification. Not recommended.

## Deployment options

### Local and compose

| | Separate images (A, B1) | Combined image (B2) |
|---|---|---|
| Today | Server's [docker-compose.yml](../../docker-compose.yml) runs Server. Matrix's compose runs Matrix and builds Server from a sibling checkout (`server-source` profile) or a named image (`server` profile). | — |
| Proposed | One platform compose file that references both pinned digests, with separate PostgreSQL databases on one instance | The same compose file, with both services using one image and different `entrypoint` values |

The two compose files publish PostgreSQL on different host ports, 5433 and 5434. A platform compose file should use one PostgreSQL instance with two databases and two roles.

### Kubernetes process models

| Model | Isolation | Independent scaling | Fit |
|---|---|---|---|
| Separate Deployments (Server; Matrix per role) | Pod-level, with separate service accounts and workload identities | Yes | **Recommended** for A, B1 and B2 |
| Matrix `query` as a sidecar in the Server pod | Container-level; shares the pod network and lifecycle | Matrix scales with Server, not independently | Poor. Couples replicas and conflicts with `platform-v1`'s single Server process |
| One pod, multiple containers (all Matrix roles beside Server) | Container-level | No | Small single-node installs only |
| One container with a supervisor | None between components | No | Evaluation only; needs a new supervisor |

Each Matrix role should keep its own Deployment, as its chart already does. Server's builder group and Matrix's `sync` workers both run off the request path and should be sized separately.

### Helm packaging

- **Separate charts** (today): `munarium` 0.5.0 and `munarium-matrix` 0.2.0, installed as two releases and linked by `matrix.baseUrl` and `matrix.adminUrl` on the Server side and `server.url` on the Matrix side.
- **Umbrella chart** (B1 or B2): a chart in the platform hub that depends on both, shares a values file and sets both image repositories (or one, for B2) and cross-URLs. Matrix's chart requires an image repository and has none by default, so B2 means setting both charts to the same repository with Matrix's `command` overridden. Matrix's chart has no `command` value today, so that value must be added.

### Azure and other clouds

- **AKS:** The [example AKS Terraform](../../deploy/terraform/example-aks/main.tf) installs CloudNativePG, Envoy Gateway and the Server release, with a user-assigned identity federated for Blob and document intelligence. Adding Matrix means a second Helm release, provisioning the `matrix` database and role in the cell, and a separate federated identity for landing sources. The identity must stay separate so that Matrix cannot use Server's Blob or document-intelligence rights.
- **Azure Container Apps** (*inference*; no tracked artifact or qualification exists): Each Matrix role and Server would map to separate apps, or to one environment with internal ingress. gRPC needs HTTP/2 ingress. Long-running `sync` workers fit an app with minimum replicas of at least one. This needs its own design and qualification before any claim is made.
- **Other Kubernetes:** Both charts install without Azure, because empty workload identity values disable the annotations.

### Air-gapped and on-premises

Option B2 reduces the transfer to one image digest and one signature, and B1 reduces it to one bundle with a manifest. Both need the charts, the PostgreSQL operator image and verification material mirrored. Signature verification must work offline. *Inference:* the cosign identity and transparency-log flow described in [CONTAINER.md](../../CONTAINER.md) needs an offline-verification procedure in either case.

### Database topology

| Topology | Assessment |
|---|---|
| Separate PostgreSQL clusters | Strongest isolation and independent backup, restore and upgrade. Highest cost. |
| One cluster, separate databases, separate owner roles | **Recommended default.** Independent restore at the database level and no cross-grants. |
| One database, separate schemas | Works, because Matrix keeps its migration table in `matrix`. However, backup and restore are coupled, and both components' roles need explicit denials. |

Server needs pgvector. Matrix's store does not, but runs on the same image. A source database for CDC needs `wal_level=logical`; that is a property of the customer source, not of Matrix's store.

## If the decision is a single platform image

### Level of effort

**M–L, about 20–35 engineer-days** for B2 with separate Deployments, plus 5–8 days for an optional all-in-one evaluation mode. This assumes the following:

- Both repositories stay separate, and the image is built by a release-owning workflow from two pinned revisions.
- No crate reconciliation, because each binary keeps its own lockfile.
- Cluster qualification runs on the planned workstation cluster under the [qualification environments](README.md#qualification-environments) policy and is not counted.

### Ordered tasks

| # | Task | Days |
|---|---|---|
| 1 | **Decision record.** Record the image's owner, version scheme, size policy, signing identity and support statement (for example, that Enterprise adapters are excluded) in a hub decision record before implementation. | 1 |
| 2 | **Build definition.** Write a platform Dockerfile in the owning repository with two builder stages reusing each component's recipe: identical `xx` and Alpine digests, `RUSTUP_TOOLCHAIN=1.98.0`, `--locked`, `xx-verify --static`. Copy four binaries and both license directories into `distroless/static-debian12:nonroot`. Use separate build contexts per source and keep both `Cargo.lock` files in the SBOM scan. | 2–3 |
| 3 | **Toolchain and TLS reconciliation.** Both components are already static musl with ring-backed rustls 0.23.46, so there is no glibc or TLS-stack conflict. Pin Matrix's `rust-toolchain.toml`, add Matrix's exact-name AWS-LC ban to the combined image's dependency check (Server lacks a tracked one), and verify each graph excludes OpenSSL, native-tls and AWS-LC. | 1–2 |
| 4 | **Process model.** Keep the entrypoint per container (`/munarium-server` or `/munarium-matrix` selected by `command`). Do not add a supervisor for production. If an all-in-one mode is required, design a minimal, audited launcher with signal forwarding, separate environments and fail-fast exit semantics. | 0–1 (5–8 for all-in-one) |
| 5 | **Configuration and secrets.** Document the two `MUNARIUM_MATRIX_*` meanings. Keep each component's secrets mounted only into its own containers, and keep Matrix source credentials out of Server's environment. Set Matrix's `TARGET_SERVER_VERSION` from the pair manifest instead of the `1.0.0` default. | 1–2 |
| 6 | **Health and readiness.** Keep the existing per-component probes (`/healthz`, `/readyz`, `/version` and the ops listeners). Report both component versions in the image labels and surface the startup check's verdict in the umbrella's notes. | 1 |
| 7 | **Helm.** Add an image `command` value to the Matrix chart and release it through Matrix. Build the umbrella chart in the hub, or revise the Server chart's "never as a sub-chart" note with a recorded decision. Share one image value. | 3–5 |
| 8 | **Terraform.** Extend the example to provision the Matrix database and role and a separate workload identity, and to install the Matrix release. Validate with the existing `terraform` job. | 2–3 |
| 9 | **CI and gates.** Add an image build and audit job for both architectures in the owning repository. If any step lands in Server CI, follow the coupled procedure: workflow, `gate-catalog.json`, `gate-ci-baseline.json`, `check_gate_equivalence.py`, `test_gate_catalog.py` and negative controls together, plus the full `tools/gate_catalog.py` preflight. `.github/` changes require the maintainer. Keep Matrix's real-Server job and extend it to the combined image. | 3–5 |
| 10 | **SBOM, notices and licensing.** Produce one attested SBOM covering both lockfiles. Keep both `NOTICE` and `THIRD_PARTY_NOTICES.md` files and regenerate each with its own tooling. Add a check that no Enterprise adapter crate is present. | 1–2 |
| 11 | **Versioning and release.** Define the platform tag (independent of both component versions), the labels naming each component version and revision, the compatibility statement, and promotion without rebuild, as Server does today. Keep the component images, or state that they are retired. | 2–3 |
| 12 | **Contract vendoring.** No change to the wire contract. The release workflow verifies that the Server binary's `matrix_pin` contract version and bundle digest match the Matrix revision in the image. | 1 |
| 13 | **Migration ordering.** Each process keeps migrating its own store. Document the upgrade order (Server before Matrix, because Matrix tolerates an older Server only with errors) and the restore procedure for each database. | 1 |
| 14 | **Documentation.** Update CONTAINER.md, both chart READMEs, the Matrix user guide, the architecture pages that say each component has its own image, and the release guide. | 2–3 |
| 15 | **Testing and qualification.** Run the compose tier against the combined image on both architectures. Run image audits and vulnerability and secret scans. Rehearse upgrade and rollback of each component inside the pair. Run Matrix's live-Server tests and the M1-T2 cases against the combined image. Run cluster qualification under the existing plan. | 4–6 |

## What would change this recommendation

- **Toward B2 (combined image):** A customer or regulator requires one signed artifact for an air-gapped or certified environment. Or Matrix becomes a required, always-installed part of every Server deployment.
- **Toward C (repository merge):** The wire contract stops being consumed by anything except Server, cross-component changes routinely need atomic commits, and the maintainer chooses to retire Matrix's independent version and clients. None of these holds today.
- **Toward a runtime merge:** No condition found. Matrix's read-only, credential-holding posture and its role isolation argue against it at any scale.
- **Toward staying strictly at A:** No requirement for a single install materializes, and publishing a Matrix image alone removes the evaluator friction.

## Open questions for the maintainer

1. What does "single platform" mean for you: one repository, one image, one install command, or one support and version statement?
2. Is there a concrete air-gapped or single-artifact requirement, and who is the consumer?
3. Which repository and workflow should own a platform artifact (bundle or image) and its signing identity? The hub, Server's release repository or a new one?
4. Where and when should Matrix's own image be published? Its chart says there is no official public location yet.
5. Server and Matrix share version 1.5.0 for this release. Should a platform version be independent of both, and how should it map to them?
6. Does any image size target still apply to Server, given Matrix's gate was removed?
7. Should the Server chart's "never as a sub-chart" note be revised, or should the umbrella live outside both components?
8. Is Azure Container Apps a target that needs design and qualification, or is AKS and generic Kubernetes sufficient?
9. Should Server's dependency checks adopt Matrix's mechanical AWS-LC ban regardless of the packaging decision?
