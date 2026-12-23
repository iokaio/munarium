<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Governance, compliance and supply chain

## Audit export to security monitoring

Audit records would flow to the customer's security monitoring system
(SIEM), such as Microsoft Sentinel or Splunk, as they happen.

**1.6 today.** Audit records live in each product's database:
- **Server:** the ledger, interaction records and console audit. The
  management role reads them through the `/v1/reports/audit` API.
- **Matrix:** its journal.

Nothing streams them out.

**Proposal (M).** An audit export in Server and Matrix that delivers
records at least once, from a stored cursor, to one or more destinations:
- OpenTelemetry Protocol (OTLP) logs;
- syslog over TLS (RFC 5424);
- an HTTPS endpoint.

Each batch carries a hash chained to the previous batch, so a receiver can
show that nothing was removed or changed. The export follows the
no-content rules of the [telemetry profile](telemetry.md#principles).

## Compliance mapping and security assurance

Enterprise buyers ask for evidence that the software supports their
controls, and that someone independent has tested it.

**1.6 today.** The [compliance readiness
worklist](../../server/docs/security/compliance-readiness.md), the
[security posture](../../server/docs/security-posture.md) and the
[authority audit](../../server/docs/security/authority-audit.md) describe
Server's controls. There is no threat model for each product, no outside
penetration test and no mapping to a control framework.

**Proposal.**
1. A shared-responsibility mapping to SOC 2 and ISO 27001 controls: what
   the software provides and what the deploying organization must do (M).
   This supports a customer's audit and is not a certification of
   Munarium.
2. A threat model for each product and for the suite's cross-product
   calls (M).
3. An outside penetration test of a reference deployment (needs a budget
   and a maintainer decision).
4. A security whitepaper drawn from the above (S).

## Supply chain assurance

**1.6 today.** The release workflows of all three products sign their
images with cosign and produce software bills of materials (SBOMs), and CI
checks Rust dependencies with `cargo-deny`. The [Server](../../server/deploy/helm/munarium/README.md)
and [Matrix](../../matrix/deploy/helm/munarium-matrix/README.md) Helm charts
are installed from source and have no signed packages. No Supply-chain
Levels for Software Artifacts (SLSA) build provenance level is stated.
[SECURITY.md](../../SECURITY.md) gives a private reporting route but no
response targets.

**Proposal.**
- Publish the Server, Matrix and Lens charts as signed Open Container
  Initiative (OCI) artifacts (S).
- Attach SLSA build provenance attestations to every image and chart, and
  state the level reached (S to M).
- Scan each release candidate for known security issues, with a written
  policy for what blocks a release (S).
- State response targets for security reports in `SECURITY.md`
  (maintainer decision).
