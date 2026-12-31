<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Dependency maintenance

## Token validation library update

**Token validation.** Server and Matrix pin `jsonwebtoken` 10.4.0, each
behind its own token verifier module, with signature code from `ring`.
Operator ID tokens must carry a numeric `exp`. `nbf` is optional, because
several identity providers omit it, and is refused when present with any
other type. Tests in both products refuse wrongly typed time claims.

**`rsa`.** In Matrix, `rsa` 0.9.10 appears in the MySQL adapter (through
`sqlx-mysql`) and in the test dependencies of three document-source
connectors (`munarium-matrix-docsource-objstore`, `munarium-matrix-docsource-gdrive`
and `munarium-matrix-docsource-msgraph`). Server and Matrix are intended to
run on private networks without public internet exposure.

**Proposal (S).** Update `rsa` once a stable patched release is available.
