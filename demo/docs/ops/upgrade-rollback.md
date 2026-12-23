# Upgrade and rollback

For the 1.2 upgrade, follow the [Server 1.2 procedure](../releases/server-1.2.md),
including the automatic vocabulary generation controls and required database
restore for rollback to 1.1.

The root web stack and additional demos pin Server 1.6.0. See the
[1.6.0 compatibility record](../releases/server-1.6.0.md) for the image
identities and the [1.4.0 provider integration guide](../releases/server-1.4.0.md)
for the Haiku 5.5 configuration. Earlier schema changes can prevent
image-only downgrades. See the [1.3.0 upgrade guide](../releases/server-1.3.0.md)
for migrations 0035–0040 and the 1.4.0 guide for migrations 0041–0042.
Before policy activation or external effects, rollback requires the
pre-upgrade backup and matching image. After activation or external effects, keep restores isolated
until authoritative recovery and retention records are reconciled; prefer a
compatible roll-forward fix. A backup alone does not restore current authority.

Record the current web and Server image digests, source revision, runbook versions, provider configuration, and a verified backup before changing a deployment. Test the candidate in an isolated restored database with representative searches, chat, persona restrictions, and visitor login.

Server 1.1.1 fixes selected-provider routing for query expansion as well as answer generation. Its release certification includes upgrade and rollback from 1.1.0 and 1.0.0 using synthetic data. That does not certify arbitrary future schema changes or every operator's dataset.

Set `MUNARIUM_IMAGE` only to a deliberately reviewed compatible version/digest. Recreate the Server, wait for readiness, then verify active indexes and queries before changing the web image. Keep prior full-version tags and backups available. Rolling back 1.1.1 to 1.1.0 restores the older expansion routing behavior.

For a version that changes database schemas or runbook contracts, use that release's migration and rollback instructions. Do not assume an old binary can open a newly migrated database. Restore the pre-upgrade backup when an in-place rollback is unsupported.
