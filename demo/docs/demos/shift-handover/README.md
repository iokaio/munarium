# Shift handover journal

## Business case

Office operations teams hand unresolved work and inspection milestones to colleagues across shifts. Notes scattered across messages make it difficult to distinguish what was known at handover from what was resolved later. A company might build a similar journal to retain reviewed observations, track commitments and reconstruct the exact evidence available at a shift boundary. Plausible benefits include clearer accountability and less repeated investigation; synthetic tests do not establish productivity or safety outcomes. Supervisors approve observations, people perform the work, and existing operational systems remain responsible for equipment control and scheduling.

Current runtime: Server **1.6.0**, official Server client source packages **1.6.0**. See the [1.6.0 compatibility record](../../releases/server-1.6.0.md) for the published pins. Dated runs, screenshots, stress measurements and online results below retain their original Server 1.1.1 baseline.

## Application

This Rust daemon reads newline-delimited events and records reviewed facts, anchors and promises through the official Munarium client. The CLI closes a shift at a positive ledger sequence and produces a token-budgeted brief using `compose_context`. Facts, anchors, promises and composition all use the same version and sequence. Later updates and fulfilled promises appear in the current view while the earlier pinned view remains reproducible.

![Captured historical shift brief](application.png)

The image renders actual captured CLI output with Pillow; it is not an operating-system screenshot. Source, native tests, fixture generator and Docker configuration are in [src/shift-handover](../../../src/shift-handover).

## Run locally

Use a local Docker context with Linux containers and Compose. The build downloads the digest-pinned Rust 1.98 image, Server 1.6.0, pgvector and complete official Munarium source revision `958c8df42f5b599f53d9d729ab720c43bbe0c209`. Cargo dependencies are locked; qualification runs offline after the build. No host Rust toolchain is needed.

| Action | PowerShell from repository root | POSIX from repository root |
|---|---|---|
| Build and complete keyless suite | `./src/shift-handover/local.ps1 -Action test` | `sh src/shift-handover/local.sh test` |
| Stop, retaining volumes and reports | `./src/shift-handover/local.ps1 -Action stop` | `sh src/shift-handover/local.sh stop` |

The default isolated project is `shift-wave2`. Choose another `shift-` project name for empty volumes, and run one wrapper invocation per project at a time. Reports and journals live under `artifacts/shift-handover/`. No host ports are published. This application performs direct ledger composition, with no model inference, query expansion, document index or narrative-generation runbook. Its `cloud` action reports that real AI qualification is not applicable. No keys or local completion service are needed.

After qualification provisions the project, run these commands from `src/shift-handover/`. Bootstrap creates new empty versions for the manual exercise; use a fresh manual directory and do not repeat bootstrap while a daemon is active:

```sh
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps bootstrap
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps app stage shift-001
docker compose --env-file ../../.env.local.sample -p shift-wave2 up -d daemon
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps app brief /work/manual/shift-001/state shift-001 current
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps operator close /work/manual/shift-001/state shift-001
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps app brief /work/manual/shift-001/state shift-001 historical 64
```

Wait for the daemon to checkpoint the three staged events before closing the shift. Inspect `artifacts/shift-handover/manual/shift-001/state/journal.json`; complete entries contain command receipts. To deliver later arrivals without rewriting the existing file, run:

```sh
docker compose --env-file ../../.env.local.sample -p shift-wave2 run --rm --no-deps --entrypoint sh app -c 'cat /inputs/shift-001-later.ndjson >> /work/manual/shift-001/arrivals.ndjson'
```

Read the current and historical briefs again after the two new receipts arrive. The earlier promise remains open in the historical view. Use the same budget to compare composed content; changing the budget deliberately changes the excerpt. JSON sidecars retain full facts, anchors, promises, context hash and the pin even when the composed text omits material. Server 1.6.0 preserves locked details and open promises, so the minimum composition can exceed a tiny requested budget. The CLI and JSON explicitly report `budget_exceeded`; this token estimate is not a hard model-context limit.

## Trust and recovery

[journal.rs](../../../src/shift-handover/src/journal.rs) owns the durable command loop. The daemon has a trusted write credential; the brief CLI receives only a read credential. Bootstrap owns shape and version administration. These static tutorial credentials require replacement with organization-managed identities in a deployment. A reviewer label is attribution in synthetic input, not proof of enterprise authentication.

Events have stable IDs, a known shift and station, a supported kind, bounded text and explicit review attribution. Unreviewed events stay in local review history. Approval requires a new reviewed event ID; editing an existing ID is rejected. The scanner validates all complete lines before submitting any writes. An incomplete final line, including a split UTF-8 character, waits for its terminating newline. Identical duplicate events reuse the journal. Inputs are limited to one MiB for this tutorial.

Each command body, expected head where applicable, evidence marker and idempotency key is flushed to the journal before dispatch. A confirmed response is checkpointed atomically. Claim updates explicitly supersede the current matching accepted claim. A typed head conflict allows a fresh read and rebuilt attempt with a new key; other errors leave an uncertain entry and prevent blind replay. An exclusive operating-system lease prevents simultaneous writers using the same state directory.

For an uncertain claim, `operator reconcile STATE EVENT-ID` searches for a unique recorded claim with its saved command evidence and body, then retains its receipt and findings. An absent or ambiguous match stays uncertain. Uncertain anchor, promise, fulfillment or initial version-creation commands require operator investigation because matching their visible text alone cannot prove command identity. Re-running bootstrap provisions new isolated versions; it does not reconcile a lost version-creation response. Failed fulfillment is retained for review. Governance acceptance does not prove that a reviewed observation is factually true.

Closing a shift refuses uncertain work and saves its version, positive sequence and journal hash. Repeating close preserves that pin. The current view also reads the head once before issuing its four queries, so concurrent arrivals cannot mix different sequences within one brief. Server includes the latest `head_seq` as metadata in historical fact responses; the exported metadata may advance while the pinned facts and composition remain identical. Generated commentary is absent from the accepted ledger.

## Qualification

The deterministic generator uses seed 7091, explicit UTC logical time, versioned templates and eight fictional office stations. It writes 16 arrival files, a hash manifest and a separately mounted private oracle. Two independent processes must produce identical bytes. The generator and native unit service have no network. The daemon, application, Server and fault proxy cannot mount the oracle.

Eight business cases independently assert prior and current status, open and fulfilled promises, retained anchors, consistent positive pins, composition bounds and duplicate replay. Integration checks cover unreviewed and partial arrivals, changed IDs, read-only and invalid credentials, a lost accepted claim response, dependency outage, daemon termination and restart, process exit before receipt checkpointing, smaller context budgets and Server restart. JSON quality records, JUnit XML, native test logs, command journals and rendered output remain in each run bundle. Missing, failed or unexpected skipped native tests fail the coordinator.

## Recorded validation

The final concurrency audit adds two separate worker containers sharing a bounded barrier. Both read the same initial ledger head before writing; exactly one receives a typed head conflict, saves a fresh head and new idempotency key, and succeeds on its second attempt. Both replay their confirmed completed commands without advancing the ledger. The `race/` bundle retains each command attempt and its outcome. PowerShell run `970a7b87db204689b4c33a883fdd5b7d` passed all 21 application checks and 79 SDK checks with no skips; the chronology coverage gap below still applies.

Fresh snapshot `2aad2f68ce2dbfbf054f1aa1cea2c97ef506ce04` repeated the final 21 application and 79 SDK checks through the POSIX wrapper with empty `shift-raceclean` volumes. Run `20260911T070007Z-f6be133385bae336` passed with no skips and the same fixture manifest SHA-256 `6f9f206826a885e281bd6955097fe3d1b9ac04821df69ab790a8d9c5d2a60372`. Native formatting and Clippy, wrapper syntax, documentation links, licenses and the public-material scan passed. This concurrency qualification uses no model inference.

PowerShell run `279b5511918d4151b7d6beea5658c06c` passed 20 application checks: three native unit tests, eight business scenarios, eight failure/lifecycle checks and one Server-restart check. All 79 Rust SDK checks passed: 40 unit/doc tests and 39 REST/gRPC conformance and platform checks. There were no skips. Kernel chronology scenarios are not implemented by this Rust conformance suite; that coverage gap is explicitly reported rather than counted as a passing test.

Earlier run `557c7bfb300a4b5cafdbc48fa47a67f8` passed the three unit tests and seven integrations but failed nine controlled assertions: eight compared current-head metadata as though it were historical evidence, and one assumed the composer had a hard token limit. The corrected application exposes budget overflow and the tests compare pinned evidence independently of current-head metadata. The failed run is retained separately.

Fresh checkout `df5cbe44ef0cb7499aee894c5c829668dfc91b60` passed the full suite through Git Bash's POSIX wrapper with empty `shift-cleanroom` volumes and no private environment file. Run `20260911T041317Z-937c0b3c51840429` passed all 20 application and 79 SDK checks, including the final guard against reusing a journal after the bootstrap catalogue changes its ledger version. Its fixture manifest matches the PowerShell run byte for byte. The runner image is `sha256:c7a8e2cee0c87155db54806c7a8c882d2044cd958e08d5e4bea05444b3f178fd`. Wrapper syntax, documentation links, license inventory and public-material checks passed.

Docker Desktop exposed Linux/x86_64, 12 CPUs and about 31.3 GiB memory; these are observed host resources, not minimum requirements. Native Linux/macOS hosts and ARM64 remain unqualified. Runtime dependencies retain their own licenses; synthetic fixtures, walkthrough and rendered output are Apache-2.0 demo material.


Shared [capacity checks, workload measurement, image download sizes and native-host checklist](../qualification.md) apply to this demo. Reports describe the selected profile and retain failed outcomes.

## Held-out and stress profiles

The [profile definitions](../../../src/shift-handover/fixture-profiles.json) select `default` (seed 7091, eight shifts), `heldout` (seed 87091, eight shifts with changed status and milestone values), or `stress` (seed 97091, 80 shifts and 400 events across 160 arrival files). Stress repeats the eight authored office milestone types with unique shift/station/event identifiers. Every shift is independently checked against its private prior/current status, anchor and open/fulfilled promise expectations, including historical reconstruction after later writes.

Manifests record seed, generator/template revisions, profile, shift/event/file counts, logical date, timezone, locale and hashes. Native unit checks confirm all records and changed profile values; two separate network-disabled generator processes reproduce every corpus and oracle byte for all three profiles. Generation refuses a different profile in existing input state. No model inference or query expansion is configured.

Run `./tools/measure_demo.ps1 -Demo shift-handover -Project shift-heldout -Profile heldout`, or `sh tools/measure_demo.sh shift-handover shift-stress stress`, with new project state.

The complete profiles passed on 2026-09-11:

| Profile and entry point | Measurement ID | Application checks | Elapsed | Sampled peak CPU | Sampled peak memory |
|---|---|---:|---:|---:|---:|
| Held-out, PowerShell | `464f0b6328dc48e7a3818fba5481734c` | 21 | 117.66 s | 239.11% | 646,237,388 bytes |
| Stress, POSIX | `20260911T085117Z-06276186d5b7dad3` | 93 | 167 s | 212.35% | 539,177,779 bytes |
| Default, fresh checkout through Ubuntu WSL | `20260911T085107Z-39b191c5b6efb03f` | 21 | 230 s | 214.32% | 735,156,633 bytes |

Every profile also passed Rust formatting/Clippy and all 79 SDK checks, with no skips and the previously documented kernel-chronology coverage gap. Application totals include the two-container race verification. The final source matches fresh-checkout snapshot `a9d0a159941c42d814d9be768a9736add21b487d`; that run used empty project state. Test IDs are `57cc78b703bd42fba32a4ca51f27e174` (held-out), `20260911T085119Z-7825a2ac992ee773` (stress), and `20260911T085108Z-3bc3f407c8625f40` (fresh default). Reports and earlier failures remain beneath `artifacts/shift-handover/`.

Held-out retained volumes occupy 52,182,045 logical bytes; stress occupies 72,246,188 bytes. The development runner is 5,786,959,217 bytes unpacked. Measurements used isolated projects on a shared Docker Desktop host with other qualification work active. Timings include cache/build effects; 100% CPU denotes one core. Sampled memory excludes host/VM/build-daemon overhead and may miss brief peaks. See the shared guide for compressed base-image transfers. WSL qualifies Linux userspace with Docker Desktop; native Linux/macOS, ARM64 and Apple Silicon emulation remain unqualified.
