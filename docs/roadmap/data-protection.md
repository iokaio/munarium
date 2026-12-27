<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Secrets and data protection

## External secret stores

Server and Matrix would read secrets directly from Azure Key Vault, AWS
Secrets Manager, Google Secret Manager and HashiCorp Vault, and pick up a
rotated secret without a restart.

**1.6 today.** Secrets come from environment variables or files. For
example, Server takes `MUNARIUM_TOKEN_SECRET_FILE` and references such as
`MUNARIUM_S3_SECRET_KEY_REF=file:/path`, and Matrix credential references
take `env:` or `file:`. The Kubernetes Secrets Store Container Storage
Interface (CSI) driver can already mount a cloud secret as a file, but no
guide describes it and a rotated file is read only at the next start.

**Proposal.**
1. Document the CSI driver route for each cloud and for Vault as a
   supported setup (S).
2. Re-read file-based secrets when the file changes, for the secrets that
   can change safely while running: database password, store keys, model
   endpoint credentials, Matrix source credentials (M).
3. Add native references (`azkv:`, `awssm:`, `gcpsm:`, `vault:`) that
   authenticate with the workload identity from
   [Cloud identity](identity.md#cloud-identity-for-server-deployments) (M).

Steps 1 and 2 cover most deployments. Step 3 removes the CSI driver
dependency.

## Customer-managed encryption keys

Customers would control the keys that protect their stored data, and could
rotate or revoke them.

**1.6 today.** Server and Matrix rely on the encryption of the underlying
object store and PostgreSQL service for documents, index artifacts and database
tables. Matrix encrypts stored Confluence OAuth tokens with AES-256-GCM using a
local secret, but neither product integrates with an external key-management
service (KMS) or adds envelope encryption for stored documents and index
artifacts.

**Proposal.**
1. Document how to use each cloud's customer-managed keys for Azure Blob,
   S3, Cloud Storage and managed PostgreSQL, and what that does and does
   not protect against (S).
2. Add envelope encryption in Server for source documents and index
   artifacts, and in Matrix for stored connector credentials. Each object
   gets its own data key, wrapped by a key in the customer's key service
   (Azure Key Vault, AWS KMS, Google Cloud KMS or Vault Transit).
   Rotation rewraps data keys without re-encrypting the content (L).

Step 2 is also the basis for erasure by key destruction in the next item.

**Proposed recovery checks.** Keep a restricted inventory of key versions,
owners, protected stores, backup dependencies and retention obligations.
Report rotation progress without secret values. Restore an older authorized
copy after rotation. Verify that held content remains available to permitted
readers and that a retired or erased copy cannot reappear in an index.
Exercise key-service interruption, incomplete rotation and loss of one
tenant's key access without affecting a neighbor. Require a disposition
record covering backups and holds before retiring a required key.

## Data residency, legal hold and erasure

Enterprises need to keep data in a chosen region, stop deletion while a
legal hold is in force, and erase a person's or tenant's data on request.

**1.6 today.** Data stays wherever the operator deploys Server, Matrix and
their stores. The [retention inventory](../../server/docs/ops/retention-inventory.md)
and [source retention](../../server/docs/ops/source-retention.md) guides
describe what is kept and for how long. The ledger is append-only by
design: facts are corrected by supersession, never overwritten. Sealed
evidence artifacts support a legal hold flag
(`POST /v1/evidence/{id}/legal-hold`) that blocks purging, but no legal hold
exists for tenants, collections or sources, and no erasure workflow exists.

**Proposal.**
1. **Residency (S).** Document residency as a property of where each
   deployment and store is placed. Add a per-deployment region label that
   the console and reports show.
2. **Legal hold (M).** A hold on a tenant, collection or source that
   blocks every retention deletion and is recorded in the audit.
3. **Erasure (L, needs a design decision).** Erasure conflicts with the
   append-only ledger. The proposed design is erasure by key destruction:
   - content linked to a subject or tenant is encrypted under its own
     key, from the previous item;
   - erasure destroys that key and records a tombstone that keeps the
     ledger's structure and provenance while the content becomes
     unreadable;
   - indexes built from erased content are rebuilt.

   A design record must settle how this interacts with point-in-time reads
   and backups before implementation starts.

## FIPS 140 cryptography

Some government and regulated customers require cryptography validated
under FIPS 140, the US and Canadian government cryptographic standard.

**1.6 today.** Server and Matrix use rustls with the `ring` provider, which
is not FIPS-validated. Matrix's DynamoDB adapter can select AWS FIPS
endpoints (`connection.fips`), but the process's own cryptography is not
FIPS-validated.

**Proposal.**
- Add a FIPS build of each product that uses the `aws-lc-rs` FIPS provider
  for TLS and the products' own hashing and signing, published as a
  separate image tag (M).
- Document which algorithms each product uses, and refuse to start in FIPS
  mode if a configuration needs an algorithm outside the approved set. For
  example, HMAC-SHA256 (HS256) tokens would move to a FIPS-approved
  alternative.
- Lens depends on ONNX Runtime, so its FIPS scope covers TLS only.
