<!-- SPDX-License-Identifier: Apache-2.0 -->
# Transport security

From 1.6.0, Matrix serves HTTPS by default and calls Munarium Server and the
operator issuer over verified HTTPS only. Plain HTTP is still possible, but
only where Matrix's own configuration says so explicitly, and nothing falls
back from HTTPS to HTTP.

This page covers what Matrix serves, what it calls, the five settings that
control both, how to supply certificates, and what Matrix refuses.

## What changes in 1.6.0

A 1.5 deployment has no certificate and an `http://` Server address. With that
configuration unchanged, Matrix 1.6.0 does not start: it stops before binding
a port or claiming a job, exits with status 2, and the message names the
missing setting and the opt-out. Choose one of the two paths below before you
move the image tag.

| Path | What to set |
|---|---|
| **HTTPS end to end** (recommended) | `MUNARIUM_MATRIX_TLS_CERT_FILE` and `MUNARIUM_MATRIX_TLS_KEY_FILE`; `MUNARIUM_MATRIX_CA_BUNDLE_FILE` if Server's certificate comes from a private or generated CA; an `https://` `MUNARIUM_MATRIX_SERVER_URL`. |
| **Plain HTTP, by explicit opt-out** | `MUNARIUM_MATRIX_TLS=disabled`, and `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` while the Server address or issuer is `http://`. |

Upgrade Server first. Server 1.5 cannot trust a private CA, so while it calls
Matrix, Matrix either sets `MUNARIUM_MATRIX_TLS=disabled` or serves a
certificate from a public authority. The Server repository's 1.6.0 upgrade
guide gives the order for all three products.

## Settings

All five are read once at startup. To change one, or to rotate a file,
replace it and restart the container.

| Setting | Default | Meaning |
|---|---|---|
| `MUNARIUM_MATRIX_TLS` | `enabled` | `enabled` serves TLS on the REST and gRPC listeners. `disabled` is the explicit plaintext opt-out. Any other value is a startup error. |
| `MUNARIUM_MATRIX_TLS_CERT_FILE` | none | Required while TLS is enabled. A PEM file holding the leaf certificate first, then any intermediates. |
| `MUNARIUM_MATRIX_TLS_KEY_FILE` | none | Required while TLS is enabled. A PEM file holding the one private key that matches the leaf. |
| `MUNARIUM_MATRIX_OUTBOUND_TLS` | `required` | `required`: `MUNARIUM_MATRIX_SERVER_URL`, `MUNARIUM_MATRIX_OPERATOR_ISSUER` and `MUNARIUM_MATRIX_OPERATOR_JWKS_URL` must be `https://`. `optional` is the explicit opt-out that accepts `http://` addresses as written. |
| `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | none | A PEM file of extra trust anchors for those calls, added to the built-in public roots. |

Each opt-out logs one warning, at warn level, every time Matrix starts:

```text
MUNARIUM_MATRIX_TLS=disabled: the REST and gRPC listeners serve plain HTTP, by explicit setting; ...
MUNARIUM_MATRIX_OUTBOUND_TLS=optional: http:// addresses for Munarium Server and the operator issuer are accepted, ...
```

Munarium Server's console shows the same opt-outs on its Matrix settings page
and under "needs attention".

## The listeners

With TLS enabled:

- **REST** (`MUNARIUM_MATRIX_HTTP_ADDR`, default port 8180) and **gRPC**
  (`MUNARIUM_MATRIX_GRPC_ADDR`, default port 50151) serve TLS 1.2 and 1.3,
  using rustls's safe defaults and the ring provider. REST offers `h2` and
  `http/1.1` by ALPN; gRPC offers `h2`.
- **One port, one protocol.** Plain HTTP sent to a TLS port fails the
  handshake. It is not answered and not redirected, and there is no second
  plaintext listener.
- **The certificate authenticates Matrix, not the caller.** Static tokens and
  operator tokens remain the authentication. Matrix does not request client
  certificates.
- **The ops listener stays plain HTTP.** Port 9190 serves `/healthz`,
  `/readyz` and `/metrics` without authentication and carries no credential
  and no tenant data, so probes and scrapers need no trust configuration.

These are startup errors, each naming the setting:

- TLS enabled (the default) with either file unset;
- a file that is missing or unreadable;
- a certificate file with no valid PEM certificate, or a key file with no
  valid PEM private key;
- a key that does not match the certificate;
- `MUNARIUM_MATRIX_TLS=disabled` together with either file setting, so that a
  half-finished change cannot pass as an encrypted one;
- any value of `MUNARIUM_MATRIX_TLS` other than `enabled` or `disabled`.

No message quotes a file's contents.

## Outbound calls

Matrix calls Munarium Server (the startup version check, sealing evidence,
the ledger, findings, document and bulk uploads) and, with operator identity
on, the operator issuer (OpenID discovery and the key set). Every one of those
clients is built from the same rule:

- **Checked when configuration is read and again when a call is made.** With
  `required`, an `http://` address is a startup error, and the client is
  HTTPS-only, so it never connects to an `http://` address. An `http://`
  `jwks_uri` named by the issuer's discovery document is refused before it is
  fetched, as is one that is not a URL or has another scheme, each with its
  own reason.
- **No redirects.** These clients carry the Server bearer or fetch the keys
  that decide who is trusted, so none follows a redirect, under either
  policy. A `3xx` answer is an error; the token goes only to the address
  configured, never to a `Location`.
- **`optional` relaxes the scheme and nothing else.** An `https://` address
  is still verified in full. There is no loopback exception.
- **What is verified:** the certificate chain to a trust anchor, the validity
  dates, and the host name in the URL against the certificate's subject
  alternative names. Matrix has no setting that skips any of these, and a
  test fails the build if code that disables verification appears.
- **Trust anchors:** the public roots compiled into the image (not the
  operating system's store), plus `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. A bundle
  that is set but missing, unreadable, empty or not PEM is a startup error.
  One bundle covers every peer; a deployment with two authorities
  concatenates them into one file.
- **No plaintext retry.** A failed handshake, including a plain HTTP peer
  behind an `https://` address, is a transport failure. The request, and the
  token it carries, is never sent.

Over `https://`, the Server client negotiates HTTP/2 or HTTP/1.1 by ALPN.
Over an `http://` address that `optional` allows, the default client keeps
assuming HTTP/2 by prior knowledge, as in 1.5.

Connections to data sources and document sources are not covered by these
settings: each adapter keeps its own transport settings.

## Certificates

Matrix reads files and does not generate them. Two sources work the same
way:

- **A generated set.** `munarium-server tls-init`, in the Server 1.6.0
  image, writes a CA certificate and a certificate and key for each service.
  Point `MUNARIUM_MATRIX_TLS_CERT_FILE` and `MUNARIUM_MATRIX_TLS_KEY_FILE` at
  Matrix's pair, and `MUNARIUM_MATRIX_CA_BUNDLE_FILE` at `ca.crt`.
- **Corporate certificates.** Put Matrix's chain and key where the two
  settings point, and point the bundle at the corporate root, or leave it
  unset if the root is already a public one.

The certificate must list the host name each caller uses: the Compose
service name, the Kubernetes Service name, or the name an ingress uses for
its upstream. A certificate for another name fails the host name check by
design.

Mount the key read-only and readable only by the container's user (the
distroless `nonroot` user, uid 65532). Never commit a certificate or key: the
repository's `.gitignore` excludes `tls/` and `*.key`, and every test
generates its own set in a temporary directory.

To change the authority without an outage, add the new CA to the bundles and
restart the callers, then replace the leaves and restart the listeners, then
remove the old CA.

## Kubernetes

The Helm chart serves TLS by default. Set `transport.secretName` to a Secret
holding the certificate and key (keys `tls.crt` and `tls.key` by default, as
a `kubernetes.io/tls` Secret has); without it, `helm install` refuses and
says why. `transport.caBundle` mounts a bundle from a Secret or ConfigMap.
With TLS enabled the liveness and readiness probes use `scheme: HTTPS`.
`transport.tls: disabled` and `transport.outboundTls: optional` are the
opt-outs. See the [chart README](../../deploy/helm/munarium-matrix/README.md).

An ingress in front of Matrix re-encrypts: its upstream is `https://` and it
verifies Matrix's certificate against the CA.

## Local stacks and tests

The repository's `docker-compose.yml`, the [local folder
example](../../fixtures/local-folder/README.md) and the fixture scripts run
with a plain HTTP Server and no certificate set, so each sets
`MUNARIUM_MATRIX_TLS=disabled` (and `MUNARIUM_MATRIX_OUTBOUND_TLS=optional`
where it calls Server) explicitly, and logs the warnings. They are local,
loopback-only stacks. A deployment that copies one should supply
certificates instead.

## Callers and automation

When upgrading a caller to use an HTTPS Matrix endpoint, use a URL whose host
matches the listener certificate and configure the issuing CA in the caller.
The [operator runbooks](../ops/runbooks.md#connect-to-matrix) show the settings
for `mxctl`, SDKs and HTTP tools. To use an explicitly plaintext Matrix
listener, set the caller's URL to `http://`.

## Related

- [Operator identity](operator-identity.md): the issuer whose discovery and
  keys follow the outbound rule.
- [Refusal registry](../errors.md).
