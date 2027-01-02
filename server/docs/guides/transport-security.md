<!-- SPDX-License-Identifier: Apache-2.0 -->
# Transport security

Run HTTPS from the client to the load balancer or ingress, and re-encrypt
from there to Server, Matrix, and Lens wherever they are proxied. Use
corporate certificates for managed deployments or generate a private CA
and service certificates for evaluation. Each caller verifies the chain
and the hostname on its own connection. Server and Matrix require HTTPS
on configured product and OIDC connections by default. Tokens still
authorize requests.

Server's REST listener carries the API, console, and MCP. The direct gRPC
listener uses the same certificate. The separate Server ops listener on
port 9090 serves credential-free health and metrics over HTTP on the
private network. Keep it off public ingress. The experimental platform
profile uses its own [mutual TLS settings](../reference/platform-stage1.md).

## Settings

| Component | Listener certificate and key | Extra outbound trust | Plaintext exceptions |
|---|---|---|---|
| Server | `MUNARIUM_TLS_CERT_FILE`, `MUNARIUM_TLS_KEY_FILE` | `MUNARIUM_CA_BUNDLE_FILE` | `MUNARIUM_TLS=disabled` for listeners, `MUNARIUM_OUTBOUND_TLS=optional` for calls |
| Matrix | `MUNARIUM_MATRIX_TLS_CERT_FILE`, `MUNARIUM_MATRIX_TLS_KEY_FILE` | `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | `MUNARIUM_MATRIX_TLS=disabled` for listeners, `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` for calls |
| Lens | `LENS_TLS_CERT_FILE`, `LENS_TLS_KEY_FILE` | Calls to Lens use the caller's trust settings | `LENS_TLS=disabled` for its listener |

Supply PEM files. In the listener certificate file, place the leaf first,
then any intermediates. A CA bundle contains public trust anchors and
extends the caller's built-in roots. Use HTTPS in
`MUNARIUM_MATRIX_BASE_URL`, any separate `MUNARIUM_MATRIX_CONTROL_URL`,
`MUNARIUM_MATRIX_SERVER_URL` where configured, stored inference endpoints,
and OIDC discovery and key URLs. Each service name used in a URL must
appear in the peer certificate's subject alternative names.

Mount certificate and key files read-only. Give each service only its
own private key. Server requires Unix service-owned keys to be `0600`
or stricter and permits group read on root-owned keys, as with a
Kubernetes Secret mounted with `fsGroup`. On Windows, restrict the
key's ACL. [Server configuration](../../README.md#configuration-env-vars)

## Local certificates

### Compose

From `server/`, start the repository's development stack. Its one-shot
`tls-init` service writes a CA and service pairs to a named volume.
Server and the optional Envoy gateway mount only the files they need.
Create the local `munarium-tls` directory before copying the CA.

```console
docker compose up --build -d
docker compose cp tls-init:/home/nonroot/set/ca.crt munarium-tls/ca.crt
curl --cacert munarium-tls/ca.crt https://localhost:8080/readyz
```

For Code Mode add `-f docker-compose.yml -f docker-compose.code-mode.yml`
after `docker compose`. That file adds the compute worker with a certificate
set of its own. Its first lines show the command.

For the gateway profile, use
`docker compose --profile gateway up --build -d` and check
`https://localhost:8443/readyz` with the same CA.

### Docker Desktop without Compose

Set `$serverImage` to your built or selected 1.6 Server image. Use a new
volume mounted at the image user's home so the non-root process can
write the generated set.

```powershell
docker volume create munarium-local-tls
docker run --rm --mount "type=volume,source=munarium-local-tls,target=/home/nonroot" `
  $serverImage tls-init --out /home/nonroot/set --name server
docker run --rm --name munarium-local-server -p 127.0.0.1:8080:8080 `
  --mount "type=volume,source=munarium-local-tls,target=/tls,volume-subpath=set,readonly" `
  -e MUNARIUM_STORE=memory -e MUNARIUM_AUTH_MODE=disabled `
  -e MUNARIUM_TLS_CERT_FILE=/tls/server.crt -e MUNARIUM_TLS_KEY_FILE=/tls/server.key `
  $serverImage
```

This loopback-only memory instance is for a transport smoke check. From
another terminal, copy the public CA with
`docker cp munarium-local-server:/tls/ca.crt ./ca.crt` and check
`curl.exe --cacert ca.crt https://localhost:8080/readyz`. For a
multi-service deployment use a read-only volume subpath per file or
separate Secret mounts so services receive only their own keys and the
CA certificates they need.

By default `tls-init` generates pairs named `server`, `matrix`, and
`lens`. Each pair includes its own service name and loopback names and
addresses. Use repeated `--name` flags to select other service names
and `--san` for any additional DNS names or IP addresses the callers use.
Use `--client` for a caller that identifies itself by certificate, such
as Server at the compute worker. That pair is valid for client
authentication only and lists exactly its own name.
The generator writes no CA private key. Generate a new complete set in a
new directory to replace a set. Compose uses `--keep-existing` to reuse
a complete, valid set and reports incomplete, mismatched, or expired
sets as errors.

## Corporate certificates and rotation

1. Obtain a leaf and matching key for each listener and any intermediate
   certificates. Check the names against the client and proxy URLs.
2. When changing CAs, distribute a bundle containing both the old and
   new anchors. Restart Server and Matrix callers to pick up the updated
   bundle, and update proxies, clients, and automation.
3. Replace the mounted listener files and restart each service. Check
   readiness and a verified connection through each route. Use the same
   settings paths for a replacement pair.
4. After all callers and listeners have switched, remove the old trust
   anchor and reload or restart its consumers.

## Proxy, ingress, and probes

Use an HTTPS upstream URL and configure the proxy to trust the upstream
CA and verify the backend name. With oauth2-proxy, put the backend CA in
the proxy process's system trust. The provider CA option configures trust
for the identity provider. [Proxy deployment and ingress-nginx configuration](console-proxy-sign-on.md#proxy-and-server-both-serve-https)

For the Server Helm Gateway, supply the public TLS Secret through
`gateway.tls.secretName` and the Server TLS Secret through
`tls.secretName`. Configure `tls.backend.caConfigMap` and
`tls.backend.hostname` for upstream verification. For an external
ingress, configure HTTPS for REST and GRPCS for direct gRPC and set the
CA and verification name on both routes. [Server Helm chart](../../deploy/helm/munarium/README.md)

Use HTTPS health probes for application listeners or probe them using a
client with the CA bundle when you need to test trust. Kubernetes
`httpGet` probes with `scheme: HTTPS` check the HTTPS response.
Separately check certificate trust and hostname from a client. Use plain
HTTP for probes and scrapers on Server's private port 9090.

## HTTPS at the load balancer, plain HTTP behind it

When the cluster or host network is approved to carry cleartext, set
`MUNARIUM_TLS=disabled`, `MUNARIUM_MATRIX_TLS=disabled`, or
`LENS_TLS=disabled` in each container that must accept plaintext.
Remove its listener certificate and key settings. Configure that hop's
proxy upstream and probes for HTTP. Keep the public endpoint on HTTPS.
If Server calls Matrix, Lens, or an OIDC endpoint over HTTP, explicitly
set `MUNARIUM_OUTBOUND_TLS=optional`. If Matrix calls Server or its
issuer over HTTP, set `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` there.
HTTPS destinations still receive full verification.

Set `MUNARIUM_CONSOLE_PUBLIC_URL` on Server to the browser's HTTPS
origin, including a port if needed. Server uses this setting for
Secure `__Host-` cookies, HSTS, and public-origin sign-in links.
Server determines these from configuration. On localhost and IP
literals it omits HSTS. The console shows the plaintext listener
banner, and **Settings** and **Needs attention** surface transport
opt-outs. An unencrypted hop carries the requests on that hop,
including any session cookies, ID tokens, service bearers, and data
they contain. Keep plaintext backends private and limit their callers.

## Trust the CA in clients

Use an HTTPS URL whose host matches the listener certificate. Install a
private browser-facing CA in the browser's trust store. For API callers,
configure trust as follows.

| Caller | CA setting |
|---|---|
| `curl` | `--cacert ca.crt` |
| `grpcurl` | `-cacert ca.crt` |
| `mmctl` | `MUNARIUMCTL_CA_BUNDLE_FILE`, with the Server address in `MUNARIUMCTL_URL` |
| `mxctl` | `MUNARIUM_MATRIX_CA_BUNDLE_FILE`, with the Matrix address in `MUNARIUM_MATRIX_URL` |
| Server Rust SDK | `MunariumClientOptions::new(url).with_ca_bundle_file("ca.crt")` |
| Server Python SDK | `ClientOptions(url, ca_bundle_file="ca.crt")` |
| Server .NET SDK | `MunariumClientOptions.CaBundleFile` |
| Server Java SDK | `MunariumClientOptions.of(url).withCaBundleFile(Path.of("ca.crt"))` |

[Server SDK setup](../../../clients/README.md) ·
[Matrix transport](https://github.com/iokaio/munarium/blob/main/matrix/docs/security/transport.md) ·
[Matrix SDKs and mxctl](https://github.com/iokaio/munarium/blob/main/matrix/docs/ops/runbooks.md#connect-to-matrix) ·
[Lens listener settings](../../../lens/README.md)

## Diagnose failures

| Result | What to check |
|---|---|
| Startup reports a missing or invalid certificate or key | Check the mounted paths, read access, PEM format, key permissions, and that the leaf and key match. |
| Certificate not trusted | Check that the listener sends the intermediates and the caller has the correct CA bundle. Restart callers after changing a startup-loaded bundle. |
| Certificate name mismatch | Compare the hostname or IP in the caller's URL with the certificate's subject alternative names. Check the proxy's upstream verification name too. |
| Certificate expired or not yet valid | Check the certificate dates and the caller's clock. Replace the certificate and restart the listener if needed. |
| TLS handshake failed | Check the destination port, the listener's protocol, and the proxy's TLS configuration. A plaintext peer behind an HTTPS URL fails the handshake. |
| Plaintext refused | Change the configured target to HTTPS with verified trust. With required outbound TLS, the caller refuses an HTTP address before connecting. |

A TLS failure appears as an unreachable peer on affected console reads.
The failure reason identifies the problem without displaying certificate
or key contents. A failed TLS connection never falls back to plain HTTP.
