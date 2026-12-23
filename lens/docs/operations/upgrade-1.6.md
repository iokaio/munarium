<!-- SPDX-License-Identifier: Apache-2.0 -->
# Upgrade Lens from 1.5 to 1.6

## Configure transport before upgrading

Lens 1.6 serves HTTPS by default. A 1.5 deployment that only changes the
image tag stops at startup with an error that names the missing setting.
Choose one path before changing the tag. Verify the target 1.6.0 image by
digest using the [release guide](../guides/release.md#verify-an-image).

- **HTTPS (recommended).** Mount a PEM certificate chain (leaf first) and its
  private key, readable by user 65532, and set `LENS_TLS_CERT_FILE` and
  `LENS_TLS_KEY_FILE` to their paths. The certificate must list the host name
  callers use, such as `lens` on a Compose network. Give Munarium Server the
  issuing CA through `MUNARIUM_CA_BUNDLE_FILE`, then reapply each stored Lens
  inference endpoint with its `https://` URL.
- **Plain HTTP by explicit opt-out.** Set `LENS_TLS=disabled` and leave both
  certificate settings unset. Lens logs a warning at startup, and Server needs
  `MUNARIUM_OUTBOUND_TLS=optional` to call a plaintext Lens.

The TLS port does not answer plain HTTP. Any other `LENS_TLS` value, or a
certificate setting together with `disabled`, stops startup. Routes, the
service bearer and model configuration are unchanged. See
[TLS in the serving guide](serving.md#tls) and the
[transport settings](../ai/configuration.md#transport-from-160).

## Readiness reports the version

A ready `/readyz` response now includes the Lens version, so Server's console
can show which Lens it reaches. A 1.5 Lens omits it, and Server shows
**version not reported** until Lens is upgraded.

## Order with Server and Matrix

Lens can move first in a staged upgrade. For the full order across Server,
Matrix and Lens, on either transport path, follow the
[combined upgrade guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/server-1.6.md).

## Roll back

Lens has no database or migrations, so 1.6 stores nothing a rollback must undo. To roll back, redeploy the 1.5.3 image
with its previous configuration, and point Server's inference endpoints back
at the plain HTTP address if you changed them. See
[scaling, draining and rolling back](scaling.md).
