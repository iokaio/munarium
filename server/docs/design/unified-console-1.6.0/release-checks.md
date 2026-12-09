<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium 1.6.0 local release qualification (R-01)

This receipt covers the published 1.5.3 baseline and the pre-publication 1.6.0
candidates on Docker Desktop. See the [acceptance criteria](README.md#success-criteria)
and the [qualification plan](work-breakdown.md#test-and-qualification-plan).

| Check | Result | Evidence |
|---|---|---|
| 1. Versions | PASS | All three running candidates reported 1.6.0. The client manifests and Server compatibility check agree. |
| 2. HTTPS integration | FAIL | The stack and the covered actions worked over HTTPS. Metric-view verification remained unsupported with the supplied PostgreSQL adapter. |
| 3. Explicit plaintext | FAIL | All five warnings and the required notices appeared. The same metric-view confirmation was refused. |
| 4. Negative transport | FAIL | Application listeners and outbound certificate controls behaved as expected. Two documented operations listeners answered HTTP without the opt-outs. |
| 5. Negative authorization | PASS | Named Server and Matrix tests covered cases 1–5. The running Server independently denied both non-management token roles. |
| 6. Upgrades from 1.5.3 | FAIL | Both paths migrated the existing databases and passed the service checks. Exact lockstep on Path B required an omitted setting change. |
| 7. Hygiene | FAIL | No tracked certificate or key was found. Matrix documents a connector certificate-verification opt-out. |

## Revisions and images

| Component | 1.6.0 source revision | Local image ID |
|---|---|---|
| Server | b260682b611353ccad70cdd9b118043128500752 | cef39c7b7e957e86e0207713dfb690c3012a32790cc6ca1891c7566906b2c736 |
| Matrix | 3cd27aee64954b9b799a0664513cde3c0f0ff1ef | 7291292832180786cca9c3c7dcd7d5627ab0a3bcf90f710b1cb4baf28ff1ec01 |
| Lens | 5f6bca8d4dda0e29eac05e18777171854ea5aa07 | f908b8743e76c2b42aab1e2728f3ac45749b5b7f9227ec5a69679100c74eeca3 |

The four Server SDK manifests and compatibility record agree on 1.6.0.
The Matrix Rust workspace and its Python, .NET and Java client manifests
also declare 1.6.0. The local Lens image uses the browser tier's reference-only
build. The browser image ID is
29403c365e1340ecfb0f9ef982d3d8a638842f1b3413d0120aa4d50f5ff71259.

| Published 1.5.3 baseline | OCI index digest | Local image ID | Image source revision |
|---|---|---|---|
| Server | 35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb | 02022c254f7107dc1969bd873aad05edf17de3569e112a6ee6d08934a55d0b75 | 3518883efcede1edb07bdf4dbf94db9618cfad03 |
| Matrix | 87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a | 523764464cd5d421476eeb318de6505a495986b9f827a868ce5eb58c0cd5fcbd | a4ed51261e9fda6245c63afc926c819c59aefb8f |
| Lens CPU | b12cdc96cc9b84c29cc1fcf6a4b38b3b12295ad75037023484250e232a2382be | 9d6ddde44bcd8faccaacf0cc59821597ab9ac6474bfd987e66c0a082571cd2ae | 5e307039832d7e8dd0353ef61bd45b938d0f8859 |

All image IDs and index digests use SHA-256. The index digests are the
[1.5.3 integration lab](../../../../docs/lab/integration/compose.yaml) pins.

## Integration and transport

The [console browser tier](../../../ui-smoke/README.md) supplied the issuer,
proxy, PostgreSQL fixtures, generated CA, browser and both Compose variants.
R-01 used the same Compose project name for both variants, a fresh CA and
volumes for each run, and disposable screenshot output. Server was built
from its Git archive. Matrix and Lens were built from detached worktrees.
The builds and Cargo test commands used the local build gate.

The application listeners reported 1.6.0 in both variants. The HTTPS browser
pass rendered the stock pages and reviews at 1440×900 and 390×844. The
plaintext browser pass rendered the banner, Settings warning, Needs attention
and Matrix token-forwarding notice at both sizes. All five configured opt-outs
emitted one warning each on startup (`MUNARIUM_TLS=disabled`,
`MUNARIUM_OUTBOUND_TLS=optional`, `MUNARIUM_MATRIX_TLS=disabled`,
`MUNARIUM_MATRIX_OUTBOUND_TLS=optional` and `LENS_TLS=disabled`). The proxy
and issuer used HTTPS in both
variants.

The first plaintext attempt failed because the extra Server environment
override used for the `ro` sign-in check caused Compose to retain the
listener certificate and key despite the stock plaintext overlay's `!reset`.
Reproduce by adding a Server environment entry in an intervening overlay and
inspecting the environment-key names from `docker compose config`. Removing
that intervening Server override restored the intended plaintext configuration.
The `ro` refusal was already checked on the HTTPS variant.

The stock screenshot fixtures initially refused denial acknowledgement and
metric-view verification and could not confirm promotion followed by rollback
in the chosen order. A disposable fixture pass used a valid denial ID and
demoted the preseeded promotion before running, promoting and rolling back the
mapping. Those confirmations passed. Metric-view verification still returned
HTTP 403 over both transports after the view was created and granted to the
test reader. Reproduce by confirming verification of the stock `pier-metrics`
asset. The PostgreSQL adapter reports `metric_views: false` at the pinned
Matrix revision. Data-view and contract verification confirmed successfully.

The action checks matched the Server console action UUID to
`matrix.journal.request_id` and compared the Server issuer and subject to the
Matrix `issuer#subject` actor representation. In the first receipt query,
comparing the actor against the subject alone incorrectly produced zero
matches. The corrected query verified eight successful actions in each
variant before the expanded fixture run.

On the LF rebuild, each proxy variant joined 14 writes to the Matrix journal,
including the reviewed asset apply. For example, request
`01a25936-f10a-74e3-8203-ba7596e7d0c6` had matching request IDs, a successful
outcome and the same mapped issuer and subject. The fixture also ran Server
token issue and revoke, session revoke, run approval, index activation,
inference check and probe, and inference rollback and re-enrollment. Revoking
the browser's current session produced a successful audit row and ended its
authentication. Later checks used a fresh project to avoid the re-entry
requirement. Initial enrollment on the embedding-enabled collection returned
`inference-not-qualified` because the browser fixture had no qualified semantic
index for it. Rolling back and re-enrolling the rerank-only collection
succeeded. The shared-credential source probe returned 200 in each variant using a
token-mode console and a typed Matrix credential. For plaintext shared mode,
the direct application listener used an ordinary HTTP cookie. The proxy
variant independently preserved HTTPS cookies and rendered the warning marks.

The TLS project used the stock pinned PostgreSQL, Node issuer and oauth2-proxy
images with IDs `9b05db12a35460fff0587e009f9326e414a53e9484555547f96d214a2ba98ef7`,
`98e6ef9c5dee87d59cef96a25b0f01181723ebe990154dec2025f3ddcddb4f5f` and
`d7846f48bebb5ba9adcadf84c9a188ec2b7e022dc7f00ad5ff3acb9f2eaeab97`. PostgreSQL
reported TLS for all sampled active TCP connections to the Server and Matrix
databases.

## Automated negative transport checks

| Product | Command and evidence |
|---|---|
| Server outbound | `cargo test --locked -p munarium-providers --test outbound_tls` passed 10 tests, including `an_untrusted_certificate_is_refused_and_no_credential_is_sent`, `a_wrong_host_name_is_refused`, `a_plain_http_inference_endpoint_is_refused_before_any_connection`, `a_plaintext_peer_behind_an_https_url_is_a_handshake_failure` and `a_redirect_to_plain_http_on_the_same_host_and_port_is_not_followed`. |
| Server listeners | `cargo test --locked -p munarium-server --test listener_tls` passed 9 tests, including `rest_console_and_grpc_answer_over_tls_and_never_in_plaintext`, `every_invalid_listener_configuration_stops_startup_before_binding` and `the_cookie_follows_configuration_not_forwarded_headers`. |
| Matrix | `cargo test --locked -p munarium-matrix-server --lib tls::tests` passed 17 tests, including `untrusted_wrong_name_and_expired_certificates_are_refused`, `a_plaintext_peer_address_is_a_startup_error_unless_optional`, `a_plaintext_peer_behind_https_is_not_retried_in_plaintext`, `no_certificate_and_no_opt_out_is_a_startup_error` and the REST and gRPC plaintext refusal tests. |
| Lens | `cargo test --locked --no-default-features --test tls` passed 6 tests, including `plain_http_to_the_tls_port_is_not_answered` and `the_binary_refuses_to_start_without_a_valid_transport`. Lens has an inbound inference listener. Server's outbound tests cover a Lens peer. |

Server also ran `a_plain_http` and `a_stored_plain_http_endpoint` against its
binary test target. Those filters passed five tests covering startup, HTTP
provider apply on REST and gRPC, and call-time refusal of a stored HTTP URL.
`mxctl` passed `private_ca_requires_bundle_and_matching_host` and
`fallback_commands_use_verified_https_and_preserve_outcomes`. Its additional
live Matrix test was ignored in the CLI suite.

A client on the Compose network sent a plain HTTP request and two invalid
certificate handshakes to each candidate application listener. Server,
Matrix and Lens refused all three. The client changed `Forwarded`,
`X-Forwarded-Proto` and `X-Forwarded-Scheme` and observed the same status and HSTS
header on the selected routes. The Server listener test additionally checks
cookie security and the explicit public origin in both listener modes.

The live HTTPS check restarted Matrix and Lens in turn with a correctly named
leaf from a second generated CA, then with a trusted leaf bearing the wrong
host name. The Server console showed the expected reason in all four cases.
The two Lens inference probes returned `passed=false`. The original service
leaves were restored after each peer. Matrix-to-Server certificate rejection
and zero plaintext fallback were verified in the automated suites. R-01 did
not take a live packet capture or run every client against the substituted
leaves.

**Finding.** The acceptance criterion says every listener needs an opt-out
for plaintext. With no such opt-out set, the private-network
`GET http://server:9090/healthz` and `GET http://matrix:9190/healthz` both
returned 200. These are the credential-free operations listeners described
in the [Server transport guide](../../guides/transport-security.md) and
[Matrix transport guide](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/security/transport.md).
They were unpublished on the host. The application listeners refused HTTP.

## Negative authorization

Server ran `cargo test --locked -p munarium-server --bin munarium-server`
with the filters `proxy_console`, `console_oidc::`,
`the_v1_4_login_stays_the_default` and
`s07_console_transport_ignores_forwarded_schemes`. Matrix ran
`cargo test --locked -p munarium-matrix-server --lib operator::`
with 44 passes and one separately database-gated test ignored.

| Case | Server | Matrix |
|---|---|---|
| 1. Plain identity headers | `proxy_console_plain_headers_and_view_posts_grant_nothing` | `plain_forwarded_identity_headers_grant_nothing` |
| 2. Wrong issuer or audience, expired or premature token, bad signature, unknown key | `verifies_signed_claims_and_rejects_invalid_tokens_and_key_fetches` | `an_invalid_operator_token_never_falls_back_to_the_service_role` |
| 3. Content-free 403 for unmapped identity | `every_case_passes_every_rule` includes `ProxyUnmapped`. `proxy_console_break_glass_and_redacted_refusals` also covers redaction with group overage. | `unmapped_overage_and_ambiguous_identities_get_content_free_403s` |
| 4. View cannot submit actions | `proxy_console_plain_headers_and_view_posts_grant_nothing` tests nine POST routes | Matrix has no operator console session |
| 5. Static non-management token cannot sign in | `the_v1_4_login_stays_the_default` exercises `rw` refusal. The Docker bootstrap check also exercises `ro`. | Matrix has no operator sign-in page |

## Upgrade from 1.5.3

The [Server upgrade guide](../../guides/server-1.6.md) offers two ways to
move to HTTPS. R-01 selected A1 because one maintenance window is available
on a local stack. Path B used a second, independently seeded 1.5.3 stack.
Both used the published product images and PostgreSQL volumes from the
integration lab. The reference backend isolates transport from model changes.

Before the upgrades, Server and Matrix reported 1.5.3. Lens readiness returned
200 and omitted its version. Each stack accepted one Server shape, one Lens
provider and one Matrix PostgreSQL source with HTTP 200 for each apply. Server
and Matrix migration ledgers ended at 0092 and 0016. Each stack had separate
Server, Matrix and source database dumps before the candidate startup.

The Matrix [upgrade guide](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/ops/upgrade-1.6.md)
describes the Server-first order used for a staged version change. The Server
guide's A1 switches Matrix before Server in one window. R-01 used that order
for A1 and Server-first for B. The [Lens Docker guide](https://github.com/iokaio/munarium-lens/blob/5f6bca8d4dda0e29eac05e18777171854ea5aa07/docs/ai/docker.md#https-from-160)
supplied the Lens listener configuration.

**Initial build finding.** Both paths failed at Server startup with
`migration 1 was previously applied but has been modified`. On the Windows
checkout used for R-01, `core.autocrlf=true` made the smoke runner's
`git archive REV:server` emit CRLF migration files. The published 1.5.3
database ledger matched the SHA-384 of the committed LF form of migration
0001. Rebuild the same archive with `git -c core.autocrlf=false -c core.eol=lf
archive`, verify the migration bytes against the checkout, and retain the
existing database and migration ledger. The first Server image was
839c847a5d17a20d124a0fe335652c75872c35945fe2fc1a50b0aa1842a311c1.

### A1. HTTPS in one maintenance window

| Guide step | Observation on the LF archive rebuild |
|---|---|
| 1. Generate and mount certificates and CA | One-shot `tls-init` generated the private CA and service-named leaves. The retry reused that project's test set. |
| 2. Stop the three products | Stopped the services with their PostgreSQL volumes in place. |
| 3. Start Lens with its certificate and key | Trusted HTTPS readiness returned 200 and 1.6.0. |
| 4. Start Matrix with HTTPS Server URL and private CA | Started Matrix before Server. After Server became ready, Matrix returned 1.6.0, exact lockstep and HTTP 404 on `/admin`. A restart with Server ready also returned exact lockstep. |
| 5. Start Server with HTTPS Matrix URLs and CA, then reapply Lens endpoint | Server returned 1.6.0 over HTTPS. The retained HTTP Lens probe returned 400. Reapplying the same provider with an HTTPS URL returned 200, and the next probe returned 200 with `passed=true`. |
| 6. Change the proxy and probes | The upgrade lab has no proxy. The browser tier separately verified the proxy's HTTPS upstream with the generated CA. Application readiness used HTTPS. The internal operations checks used HTTP as documented. |
| 7. Verify clients, settings and re-sign-in | `mmctl runbook list` and `mxctl version` succeeded over HTTPS with the CA. The retained Matrix source returned 200. After configuring the Matrix management bearer, Matrix reported TLS enabled and required outbound TLS, the Settings page showed the certificate file, and Needs attention showed no transport warning. Console sign-in issued a Secure cookie and sent HSTS. No separately deployed SDK or gRPC caller was cut over in the upgrade lab. |

### B. Keep plain HTTP

| Guide step | Observation on the LF archive rebuild |
|---|---|
| 1. Upgrade Lens with its listener opt-out | Lens reported 1.6.0 over HTTP and logged the listener warning. |
| 2. Upgrade Server with both opt-outs | Server reported 1.6.0 over HTTP. The retained HTTP Lens endpoint still probed successfully. |
| 3. Upgrade Matrix with both opt-outs | With the baseline 1.5.3 target pin retained, Matrix reported `minor_drift`. Updating the pin to 1.6.0 and recreating Matrix returned `exact` and HTTP 404 on `/admin`. |
| 4. Check callers, startup warnings and the console | `mmctl` and `mxctl` worked with explicit HTTP URLs. The Matrix source and Server Matrix report returned 200. All five configured opt-outs logged their warnings. The console showed upstream-free plaintext posture, active Server and Matrix transport items and settings marks. Sign-in used a non-Secure cookie and no HSTS on the direct plaintext lab listener. The browser tier separately exercised HTTPS termination in front of plaintext Server. |

On both paths, `_sqlx_migrations` showed successful Server migrations
0099–0103 on the existing database. The Matrix migration ledger showed
0017–0022. Each path retained the seeded Server shape and provider and the
Matrix source. The 1.5.3 backups remained available through the run. The A2
staged HTTPS cutover and rollback restore were outside this walk.

**Guide finding.** The Server and Matrix 1.6 upgrade guides omit the explicit
Matrix lockstep setting carried by the published integration lab. Reproduce by
retaining `MUNARIUM_MATRIX_TARGET_SERVER_VERSION=1.5.3` when following Path B
step 3 and querying Matrix `/version`. Under the stated baseline, the target
must be updated or the old override removed to obtain exact lockstep.

## Hygiene

`git ls-files` and tracked-content searches found no certificate or key files
and no standalone PEM certificate or private-key blocks at the three candidate
revisions. The search included common PEM, certificate, keystore and key
extensions. Python TLS tests passed 17 Server tests and 2 Matrix tests. The
first Server Python test collection failed at import. The rerun used the checkout's
source directory on Python's import path.

**Finding.** The broad no-skip requirement conflicts with a documented Matrix
connector setting. At the pinned Matrix revision, the [technical guide](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/guides/technical/matrix-technical-guide.md)
section 12.3 mentions SQL Server certificate-verification opt-out for isolated
development. The Matrix conformance helper documents the option and the SQL
Server adapter passes the ADO.NET connection string to Tiberius. Reproduce by
searching the pinned Matrix tree for `TrustServerCertificate` and following
the adapter's `Config::from_ado_string` call. Product HTTPS uses separate
verification rules. The Server outbound source guard and Matrix TLS source
guard passed within their scanned source scope. The Server Rust, .NET and Java
TLS suites passed 2, 5 and 5 tests, respectively.

## Docker cleanup and validation

`r01-rel160` created the Server, Matrix, Lens, PostgreSQL, issuer and proxy
containers, one-shot TLS jobs, browser containers, a private Compose network
and the `data` and `tls` volumes. `r01-upgrade-a` and `r01-upgrade-b` created
the three product containers, three PostgreSQL containers and a network and
three data volumes each. A1 also created a TLS volume. Probe and browser
containers used `--rm`. All three projects were removed with `compose down -v`.
The four R-01 image tags and the initial Server image ID were removed.
The named resource inventory was empty after cleanup. Reusable base images
and BuildKit cache were retained.

The root docs link checker, private-material scanner, client compatibility
and license checks passed. Server's gated runner, catalog, equivalence and
format preflight and Server's docs coverage test passed. The Matrix
private-material scan passed. The scope was local Docker and the reference
inference backend. Cloud, cluster, credentialed provider and release
publication checks were outside R-01.

**STATUS: BLOCKER.** Full metric-view coverage, the literal all-listener
transport criterion, the Path B guide and the broad certificate-verification
requirement remain open.

## Coordinator triage (8 December 2026)

The receipt above is kept as the agent recorded it. Each open item was then
resolved as follows, and none needed a product code change:

| Finding | Resolution |
|---|---|
| Metric-view verification refused (403, `metric_not_covered`) | Correct behaviour. The PostgreSQL adapter declares `metric_views: false`, so Matrix refuses to verify a metric view on it. The fixture asset is not supported by the reference source; data-view and contract verification passed. |
| Operations listeners answer plain HTTP | Accepted boundary. Server 9090 and Matrix 9190 stay plain HTTP by the maintainer's decision [Q19](work-breakdown.md#open-questions), and the upgrade guide already says to keep 9090 probes on HTTP. |
| Path B leaves the Matrix target Server version at 1.5.x | Fixed in the [upgrade guide](../../guides/server-1.6.md): update or remove `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` and confirm `exact`. Matrix 1.6.0 also gains its own 1.6 upgrade guide. |
| SQL Server `TrustServerCertificate` and warehouse skip-verification settings | Allowed. The maintainer decided they are a user-determined override inside an operator-supplied source connection string ([Q23](work-breakdown.md#open-questions)). Matrix's own product connections still verify certificates with no way to skip. |
| CRLF migration bytes on Windows with `core.autocrlf=true` | Local build environment only. The published images are built on Linux from Git objects; no product change. |

**Resolved status:** no open release blocker from R-01.

