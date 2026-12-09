<!-- SPDX-License-Identifier: Apache-2.0 -->
# Upgrade Munarium from 1.5 to 1.6

Server, Matrix, and Lens now require certificates and keys for their
application listeners by default. Server and Matrix require HTTPS for
their configured product connections by default. Select a transport path
before changing any image tag. An unchanged 1.5 deployment stops at
startup on 1.6 when the required listener files are missing.

Before either path, record the image digests and configuration, and take
compatible backups of the Server and Matrix databases and associated
source and artifact stores. Keep the 1.5 deployment configuration for
rollback. Apply 1.6-only settings when you change the corresponding image
tag. [Certificate, proxy, and client setup](transport-security.md)

On either path, if Matrix sets `MUNARIUM_MATRIX_TARGET_SERVER_VERSION`,
change it to `1.6.0` when you upgrade Matrix, or remove it to use Matrix
1.6's default. A retained `1.5.x` value makes Matrix's `/version` report
`minor_drift` instead of `exact`. Evidence ids minted under a non-exact
answer may not resolve on Server, so do not mint them until Matrix
reports `exact`.

## Path A. HTTPS end to end

Configure your load balancer, ingress, or sign-on proxy to verify HTTPS
upstreams against your corporate or generated CA.

### A1. One maintenance window

1. Obtain certificates with the names used in service URLs or generate a
   set with `munarium-server tls-init`. Mount each service's own
   certificate and key and give callers the CA bundle.
2. Stop Server, Matrix, and Lens.
3. Start Lens 1.6 with `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`.
4. Start Matrix 1.6 with `MUNARIUM_MATRIX_TLS_CERT_FILE` and
   `MUNARIUM_MATRIX_TLS_KEY_FILE`. Change `MUNARIUM_MATRIX_SERVER_URL`
   to HTTPS if configured. Set `MUNARIUM_MATRIX_CA_BUNDLE_FILE` for a
   private Server or issuer CA. Defer Matrix operations that call Server
   until Server passes readiness.
5. Start Server 1.6 with `MUNARIUM_TLS_CERT_FILE` and
   `MUNARIUM_TLS_KEY_FILE`. Change `MUNARIUM_MATRIX_BASE_URL` and any
   separate `MUNARIUM_MATRIX_CONTROL_URL` to HTTPS. Set
   `MUNARIUM_CA_BUNDLE_FILE` for private peer CAs. Reapply each stored
   inference endpoint configuration with its HTTPS URL and rerun a probe
   if its previous result is no longer valid. Server refuses stored
   plaintext endpoints while they await reconfiguration.
6. Reconfigure the proxy or ingress to verify each HTTPS upstream.
   Switch probes on TLS application ports to HTTPS or secure gRPC.
   Keep Server's internal port 9090 probes on HTTP.
7. Change `mmctl`, `mxctl`, the SDKs, gRPC tools, and automation to
   HTTPS with the appropriate CA. Check readiness and real product
   calls. Verify TLS and file presence on **Settings**, and check
   **Needs attention** for transport findings. Operators sign in again
   when the console moves to the secure cookie name.

### A2. Stage the transport cutover

1. Upgrade all three products with the temporary settings in Path B.
2. Mount certificates, keys, and CA bundles. Set the CA bundle settings
   on Server and Matrix and restart them. Set listener file variables
   only when enabling TLS on the corresponding listener.
3. Enable TLS on Lens by setting its certificate and key paths and
   removing `LENS_TLS=disabled`. Reapply stored inference endpoints with
   HTTPS URLs. During the gap, calls fail and bindings follow their
   fallback policy. To avoid the gap, start a second Lens with TLS,
   switch the endpoint configurations, and retire the first Lens.
4. Enable TLS on Matrix by setting its certificate and key paths and
   removing `MUNARIUM_MATRIX_TLS=disabled`. In the same window, switch
   Server's Matrix URLs and restart Server. Until both sides match,
   Matrix pages can show **unreachable** and evidence calls fail closed.
   Update the Matrix clients and automation.
5. Enable TLS on Server by setting its certificate and key paths and
   removing `MUNARIUM_TLS=disabled`. Switch all replicas at the shared
   address together. Update Matrix's Server URL and restart Matrix.
   Switch the upstream proxy, probes, and Server clients in this window.
6. Remove `MUNARIUM_OUTBOUND_TLS=optional` and
   `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` if set, then restart each
   service. Fix any remaining plaintext target named at startup or in
   the endpoint report. Repeat the readiness, call, and console checks
   from A1.

## Path B. Keep plain HTTP by explicit opt-out

Use this path when cleartext within the host or cluster is acceptable.
Keep the existing internal URLs and probe schemes. Omit TLS certificate
and key variables for plaintext listeners.

1. Upgrade Lens with `LENS_TLS=disabled`.
2. Upgrade Server with `MUNARIUM_TLS=disabled` and
   `MUNARIUM_OUTBOUND_TLS=optional` for plaintext Matrix or inference
   endpoints. If a load balancer or proxy serves the console over HTTPS,
   set `MUNARIUM_CONSOLE_PUBLIC_URL` to its HTTPS origin. This preserves
   Secure cookies and HSTS. Operators sign in again if the cookie name
   changes.
3. Upgrade Matrix with `MUNARIUM_MATRIX_TLS=disabled`. Also set
   `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` if its Server URL or operator
   issuer uses HTTP. Update or remove `MUNARIUM_MATRIX_TARGET_SERVER_VERSION`
   as described above, then confirm that Matrix `/version` reports
   `exact`.
4. Check startup warnings, the console banner, and the transport
   findings in **Settings** and **Needs attention**. Check readiness
   and product calls. Keep an explicit `http://` address for CLI or SDK
   callers of plaintext listeners, since the 1.6 CLIs default to HTTPS.

## Mixed versions and the Matrix console

Upgrade Server before Matrix when staging the version changes. A 1.6
Server keeps the existing Matrix data plane and shows that management
needs Matrix 1.6. Use the Matrix 1.5 console during that interval. Matrix
1.5 serves plain HTTP, so Server needs the outbound opt-out for that hop.
Matrix 1.6 removes its own `/admin` and `MUNARIUM_MATRIX_ADMIN`. Use
Server's Matrix group or `mxctl`. If Matrix reaches 1.6 first, use
`mxctl` until Server is upgraded. A 1.5 Server calling 1.6 Matrix or
Lens needs a publicly trusted certificate or a plaintext listener.

Lens can move first in a staged version upgrade. Lens 1.5 omits its
version in readiness, so Server shows **version not reported** and
needs the outbound opt-out to call its plaintext listener. Schedule the
TLS cutover separately if you need to keep those calls available.

## Settings to review

| Area | Changes in 1.6 |
|---|---|
| Server transport | New `MUNARIUM_TLS`, `MUNARIUM_TLS_CERT_FILE`, `MUNARIUM_TLS_KEY_FILE`, `MUNARIUM_OUTBOUND_TLS`, `MUNARIUM_CA_BUNDLE_FILE`, and `MUNARIUM_CONSOLE_PUBLIC_URL`. The existing `MUNARIUM_CONSOLE_COOKIE_SECURE` controls cookies only on a plaintext listener with no HTTPS public origin. |
| Matrix addresses and credentials on Server | Remove `MUNARIUM_MATRIX_ADMIN_URL`. Server warns if it is set. Keep `MUNARIUM_MATRIX_BASE_URL` for queries. Use the new `MUNARIUM_MATRIX_CONTROL_URL` when the same Matrix deployment has a separate control listener, and `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF` for the management bearer. Keep the evidence bearer in `MUNARIUM_MATRIX_TOKEN`. These settings replace the old console link with a management connection. Set `MUNARIUM_CONSOLE_MATRIX_SHARED=disabled` for read-only Matrix access in Server token mode. |
| Server proxy sign-on | New `MUNARIUM_CONSOLE_AUTH` defaults to `token`. Proxy mode uses `MUNARIUM_CONSOLE_OIDC_ISSUER`, `MUNARIUM_CONSOLE_OIDC_AUDIENCE`, and `MUNARIUM_CONSOLE_IDENTITY_MAP_FILE`. The key URL and ID-token header can be configured through `MUNARIUM_CONSOLE_OIDC_JWKS_URL` and `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER`. `MUNARIUM_CONSOLE_TOKEN_SIGN_IN` controls proxy-mode break-glass access. |
| Server bootstrap | New `MUNARIUM_CONSOLE_BOOTSTRAP` defaults to disabled. |
| Server proxy sign-out | Set `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` to the identity provider's HTTPS logout URL to end SSO on console sign-out. |
| Matrix | Remove `MUNARIUM_MATRIX_ADMIN`. New listener settings are `MUNARIUM_MATRIX_TLS`, `MUNARIUM_MATRIX_TLS_CERT_FILE`, and `MUNARIUM_MATRIX_TLS_KEY_FILE`. New outbound settings are `MUNARIUM_MATRIX_OUTBOUND_TLS` and `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. Operator auth uses the new `MUNARIUM_MATRIX_OPERATOR_AUTH`, `MUNARIUM_MATRIX_OPERATOR_ISSUER`, `MUNARIUM_MATRIX_OPERATOR_AUDIENCE`, `MUNARIUM_MATRIX_OPERATOR_JWKS_URL`, and `MUNARIUM_MATRIX_OPERATOR_MAP_FILE`. |
| Lens and callers | Lens adds `LENS_TLS`, `LENS_TLS_CERT_FILE`, and `LENS_TLS_KEY_FILE`. For private CA trust, `mmctl` adds `MUNARIUMCTL_CA_BUNDLE_FILE`, `mxctl` uses `MUNARIUM_MATRIX_CA_BUNDLE_FILE`, and the SDKs have a CA bundle option. |

See the [Server settings table](../../README.md#configuration-env-vars)
and the [transport settings](transport-security.md#settings).

### Bootstrap and proxy sign-on

For a fresh PostgreSQL installation using static authentication, opt in to
bootstrap to issue a one-time `tenant-default` management token when no
static management token is configured. Retrieve it from the restricted
startup log and replace it with permanent management access. Bootstrap
expires after 24 hours and does not issue another token for that database.
Existing deployments can retain token sign-in. [First-run setup](console-proxy-sign-on.md#first-run-token-sign-in)

For individual operator identities, enable console sessions and complete
the fleet cutover before switching to proxy sign-on. Configure the proxy
to forward the ID token in `Authorization` and refresh it below its
lifetime. Configure Matrix with the same issuer and audience and its own
operator mapping if operators will use Matrix through the console.
Allow Matrix to reach the issuer and key endpoints. Its musl image
uses the hickory resolver for key discovery and retries failed fetches.
Requests that need an unavailable key are refused.
Verify the corresponding tenant and roles in **Operators** and test the
break-glass route before depending on it. [Proxy sign-on deployment](console-proxy-sign-on.md)

## Database migrations

The services apply their migrations on startup. Confirm that they reach
readiness and that the database records the expected migrations before
resuming work.

| Service | Migration | Change |
|---|---|---|
| Server | 0093 | Adds proxy identity fields to console sessions and preserves existing token bindings. |
| Server | 0094 | Adds the tenant-scoped console action log. |
| Server | 0095 | Records matched REST route templates for endpoint reporting. Existing rows retain their earlier grouping. |
| Server | 0096 | Adds optional latency to inference attempts. Earlier and unfinished attempts have no measured duration. |
| Server | 0097 | Records collections skipped during a turn. Earlier turns have no recorded skip list. |
| Server | 0098 | Adds bootstrap issuance state and bootstrap and break-glass session or audit metadata. |
| Server | 0099 | Adds a nullable Matrix decision ID separate from the console action request UUID. Existing actions have no decision ID. |
| Server | 0100 | Records an optional decision reason for console applies and mapping decisions. Accepts mapping decision IDs up to 256 characters. Existing rows have no reason. |
| Server | 0101 | Records the latest proxy session sign-out or revocation per tenant, issuer and subject. Seeds the watermark from retained proxy session rows. |
| Server | 0102 | Adds a one-time OIDC nonce for re-entry after proxy sign-out or revocation. |
| Server | 0103 | Tracks whether re-entry is pending and preserves the latest session end for audit. |
| Matrix | 0017 | Adds operator display to the journal. |
| Matrix | 0018 | Adds job error fields and moves legacy failure text out of run IDs. Legacy error codes remain unknown. |
| Matrix | 0019 | Adds an index for journal lookup by asset. |
| Matrix | 0020 | Adds the optional asset kind to journal entries, so new entries can distinguish asset kinds sharing a name and version. |
| Matrix | 0021 | Adds the decision ID and reason to journal entries, separately from the request ID. |
| Matrix | 0022 | Adds `matrix.rollback_decisions` to store reviewed rollback claims and their completed results. |

The Matrix consumer wire contract is unchanged. For actions taken as an
operator, Matrix takes the journal actor from the verified identity.
[Matrix operator identity](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/security/operator-identity.md)

The console enables Matrix writes according to the listener's advertised
capabilities. Use matching 1.6 builds for reviewed writes, tenant checks
on shared writes, and decision correlation. Check the Matrix version and
resolved tenant in **Status** and **Operators** before using those controls.
[Matrix console actions](console.md#run-a-matrix-action)

## Rollback

To reverse a transport cutover while staying on 1.6, restore the previous
listener configuration and matching schemes, proxy trust, endpoint
records, and probes together. Keep plaintext opt-outs explicit.

If a pending reviewed Matrix rollback has already sent corrections to Server,
resume it with Matrix 1.6 and the original decision ID before restoring the
pre-upgrade Matrix database. Corrections that Server has accepted remain in
effect after the Matrix restore.
[Matrix upgrade and rollback guide](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/ops/upgrade-1.6.md)

To return to 1.5 after migrations, stop writes and restore the compatible
pre-upgrade database and artifact/source backups before starting the
recorded 1.5 images. Restore matching proxy, client, and service
configuration. Writes made after the backup are outside the restored
state. Verify readiness, authenticated reads, and access to the restored
artifacts before resuming writes.
