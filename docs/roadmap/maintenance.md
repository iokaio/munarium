<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Dependency maintenance

## Token validation library update

**1.6 today.** Server and Matrix pin `jsonwebtoken` 9.3.1 for token
validation. In Matrix, `rsa` 0.9.10 appears in the MySQL adapter (through
`sqlx-mysql`) and in the test dependencies of three document-source
connectors (`munarium-matrix-docsource-objstore`, `munarium-matrix-docsource-gdrive`
and `munarium-matrix-docsource-msgraph`). Server and Matrix are intended to
run on private networks without public internet exposure.

**Proposal (S).** Move Server and Matrix to `jsonwebtoken` 10.x behind each
product's token verifier module, and require typed `exp` and `nbf` claims
when validating operator ID tokens, with tests that refuse wrongly typed
time claims. Update `rsa` once a stable patched release is available.
