<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Dependency maintenance

## Token validation library update

Move Server and Matrix from jsonwebtoken 9.3.1 to the current 10.x release
and require typed `exp` and `nbf` claims when validating operator ID tokens,
with tests that refuse wrongly typed time claims. Update the `rsa` crate used
by the document-source connectors once a stable patched release exists.

Server and Matrix are intended to run on private networks without public
internet exposure.
