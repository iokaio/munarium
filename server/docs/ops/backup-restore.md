# Backup and restore (PITR)

`munarium-server` keeps its system of record in PostgreSQL, so backup and
restore are PostgreSQL operations. This page says what a database restore
covers and does not, and gives the point-in-time restore procedure in both
shapes the shipped deployment code produces: a managed PostgreSQL service
with built-in PITR, and a CloudNativePG (CNPG) cell as the Helm chart creates
it. No RPO/RTO numbers are quoted here — a number without a captured run in
your own environment is a guess. Drill the procedure, then record what you
measured.

## What is covered by a database restore, and what is not

- **In the database, restored together**: the ledger and every projection
  (claims, anchors, promises, counters, digests), shapes, provider
  configs, chronology rules, collections + chunk partitions + indexes,
  pinned chunk provenance, vocabulary defaults/terms/revisions, retained
  collection-governance snapshots,
  runbook definitions and runs/steps, sessions/turns, access-token audit,
  idempotency keys, interactions, gate findings, and — with
  `MUNARIUM_SOURCE_STORE=pg` — document and sealed-evidence bytes.
- **NOT in the database**: document and sealed-evidence bytes when
  `MUNARIUM_SOURCE_STORE` is an object-store backend (`az`, `s3`, `gcs`, `file`),
  and datastore search artifacts. Object storage has its own
  soft-delete/versioning. A database restore needs the matching object bytes or
  revisions; a live bucket can contain later replacements or lack purged evidence.
  Source deletion remains the [DBA change-ticket procedure](index-deletion-runbook.md);
  sealed evidence has its own management-gated retention purge. Reconcile those
  operations after restoring to a point before them. Datastore artifacts are
  content-addressed. Rebuilding a historical generation requires the corresponding
  retained index records or
  source revision; current source bytes alone cannot reproduce overwritten
  historical text. A restored catalog row whose artifact is missing fails
  verification rather than serving a different generation. Back up the artifact
  store when historical citations must remain readable.

## Upgrading and restoring gate findings

Migration 0118 assigns each retained finding its own ID. An older writer
that omits the column also receives an ID. The table rewrite and unique index
take an exclusive lock. On a local PostgreSQL 16 test with one million
synthetic findings and an empty curation table, the full transaction took
3.51 seconds. Measure on a restored copy with your row sizes and disk speed
before scheduling the upgrade. Expect every retained finding to appear as
an open item in the [review queue](../guides/review-queue.md).

Restore the finding IDs, their sequence and review history together. Do not
renumber findings or reconstruct them from their text. Two identical findings
can have different owners and decisions. For a backup from before the change,
restore the old schema and data first, then run the migration once.

## Where point-in-time recovery comes from

- **Managed PostgreSQL** (Azure Database for PostgreSQL Flexible Server,
  Amazon RDS, Cloud SQL, …): continuous backup is built in, retention is a
  server setting (commonly 7–35 days), and a restore always creates a **new**
  server rather than rewinding the old one.
- **CNPG**: the chart's `Cluster` has a streaming replica and **no WAL
  archive**. Replication is availability, not recovery — it cannot undo a
  bad write. PITR requires `spec.backup.barmanObjectStore` pointing at object
  storage (the Barman Cloud plugin) plus a `ScheduledBackup`; until you add
  them, this page has nothing to restore from. Add them before production.

## Recovery window

A restored database can name objects that the live database no longer names.
Set `MUNARIUM_RECOVERY_WINDOW_DAYS` to at least the age of the oldest time to
which you may have to restore. This is the time that you keep base backups and
their WAL archive. A cleanup by Server then removes an object from object storage
only when the database has known for this long that no row names it. While the
setting is unset, such a cleanup removes nothing. Give all Servers of an installation
the same value. Make the window longer before you keep backups longer. Make it
shorter only after you have given up the older backups. The value counts at the
moment of removal, and the smallest value on any Server decides for all. A backup
that is older than the window can name objects that are already gone.

The window does not protect everything:

- **An erasure does not wait.** Deleting sealed evidence, the expiry of evidence
  without a hold and [deny-and-erase](source-retention.md) of an original in
  PostgreSQL remove the bytes without regard to the window. Copies can still hold
  them: earlier versions and snapshots of the object store and, for bytes that are
  stored in PostgreSQL, base backups and the WAL archive. Remove these copies under
  your own erasure procedure. After a restore to a time before the erasure, apply it
  again from your exported records. A denial alone does not remove bytes from object
  storage.
- **A replaced original.** An upload to an existing path overwrites the object. A
  restore to a time before the upload needs the earlier bytes. Turn on object
  versions in the bucket, or take snapshots of the directory, and keep them for
  at least the window. Without them, the earlier bytes cannot be restored.
- **Rules of the bucket.** No lifecycle rule may remove current objects by
  their age, because rows can still name an old object. A rule that removes
  earlier versions must wait for at least the window.
- **A restored copy beside the live installation.** Its uploads and cleanups
  change the objects that it can write. Give it a copy of the object store, or
  credentials that can only read.

## Installation identity and recovery epoch

Migration 0106 creates one random installation UUID and recovery epoch 0
for the database. All replicas share it. After the first migration, run
`munarium-server recovery-epoch show` with the deployment's PostgreSQL
configuration. Keep its `UUID:EPOCH` output in an independent, durable
operations record. Set `MUNARIUM_RECOVERY_WITNESS` to that exact pair on
every replica and restart. Confirm `current` in the
[capability report](../api/capabilities.md). Ordinary restarts and replica
changes require no advance.

After **every restore or loss of continuity**, while isolated and before
reopening traffic, do the following.

1. Keep the former writer stopped. Point the operator command at the
   restored database. Run `munarium-server recovery-epoch show` and check
   the UUID against the record held outside the backup. If the UUID
   differs, investigate the backup's origin before proceeding. For a
   backup predating 0106, migrate in isolation and treat the newly assigned
   UUID as a replacement installation.
2. Set `LAST_WITNESS` to the independently retained pair for this
   installation. Run `munarium-server recovery-epoch advance "$LAST_WITNESS"`.
   This single update checks the UUID and advances to one above the
   greater of the stored and supplied epochs. It never sets a lower epoch.
   Check for exit 0 and retain the new pair outside the database. On
   failure or lost output, inspect the stored pair again before retrying.
3. Set `MUNARIUM_RECOVERY_WITNESS` to the new pair on every replica.
   Restart and verify the UUID, new epoch and `current` continuity.
   Complete the other restore gates below before cutover.

For a **separate installation made from a copy**, run
`munarium-server recovery-epoch clone "$COPIED_UUID"` on the isolated
copy only. Supply the copied installation UUID without the epoch. This
starts a distinct history with a fresh UUID at epoch 0. Retain its pair
separately and configure only the new deployment with it.

Server cannot distinguish a database copy or a restore within an epoch
from a routine restart. The command is required even when the restored
pair still matches. If the outside value is lost, do not reconstruct
proof of continuity from the restored row. Recover the independent record
or establish a separate installation and invalidate previous observations.
Until the outside value matches, a missing, invalid or different witness
produces `unknown` continuity and a null current epoch. Server continues
to answer requests. The operator controls isolation and cutover.

## Prepare to verify originals

Record the originals you expect to retain **before the backup**. Keep this
inventory outside the restore target. For each original save the tenant,
collection, `source_id`, `index_version` and lowercase SHA-256
(`source_content_hash`) from the search reference. For governed references
also save the parent collection, `publication_id` and any `effective_on` date.
Keep the matching object versions when the bytes live outside PostgreSQL.

Plan to check every retained original. If you can only check a sample,
list its source IDs and pins in the drill record before you begin. Report
how many you checked out of the total. The result covers only that sample.

## The procedure

Source-denial policy and guarded command claims are additional restore gates.
Keep the restored service isolated until the independently exported
[source journal](source-retention.md#restore-upgrade-and-rollback) and
[command recovery](command-recovery.md#activation-and-compatibility) state have
been reconciled. Restoring old bytes never clears an approved denial; a missing
authoritative journal cannot be treated as evidence that no denial existed.

1. **Stop writes.** Scale the deployment to zero
   (`kubectl -n munarium scale deployment/munarium-server --replicas=0`) or
   stop routing at your ingress. Leave PostgreSQL running — the restore reads
   its backups.
2. **Restore to a NEW database.** Managed: the provider's point-in-time
   restore into a new server (for example
   `az postgres flexible-server restore --source-server <server> --name <server>-drill --restore-time "<UTC ISO-8601 inside the retention window>"`,
   or `aws rds restore-db-instance-to-point-in-time`). CNPG: a new `Cluster`
   with `bootstrap.recovery` naming the source's object store and a
   `recoveryTarget.targetTime`.
3. **Point ONE instance at it.** Set `MUNARIUM_DATABASE_URL` to the restored
   database (in the chart the URL comes from the CNPG-generated `-app`
   secret, so a recovered cell's own secret is the natural source) and start
   a single replica in isolation. Complete the [recovery epoch
   procedure](#installation-identity-and-recovery-epoch) before verification.
4. **Verify.** Check that `/readyz` answers `ok` and that
   `GET /v1/versions/{id}/facts?as_of_seq=<pin>` returns the pre-restore-point
   slice. A claim written after the restore point must be absent and
   `SELECT max(tenant_seq) FROM ledger_events` must be no greater than the
   value at the restore time. Confirm that one runbook run
   [resumes correctly](clustering.md). Then [check every object](#check-every-object)
   and [verify the original bytes](#verify-the-original-bytes).
5. **Record.** Wall-clock from step 2 to a green step 4 (the measured RTO),
   the restore-point lag you chose (the demonstrated RPO), and every
   surprise, in your own operations record — a procedure that has never
   been executed is a hypothesis.
6. **Cut over or tear down.** Repoint the release at the restored database
   and scale back up, or delete the drill server and repoint to the
   original.

## Verify the original bytes

`GET /v1/sources/{id}` returns metadata. It can return 200 even when the
object store is empty. For each entry in your inventory or named sample,
use an authorized caller in the recorded tenant to
[download the full original](../api/rest.md#download-an-original).
Require HTTP 200 and compare the SHA-256 of the complete response body
with the digest saved before the backup. A range response cannot establish
that the entire file matches.

For an ordinary collection, run [check_original.py](../../tools/compat/check_original.py)
from the repository root on the isolated Server host. Set `MUNARIUM_TOKEN`
through your secret manager for a caller with query access. Use that
caller's UID and the saved values. This example uses a local TLS listener
whose certificate covers `127.0.0.1`.

```sh
python server/tools/compat/check_original.py --port 8080 --ca "$CA_FILE" \
  --uid "$CALLER_UID" --collection "$COLLECTION_ID" --source "$SOURCE_ID" \
  --index "$INDEX_VERSION" --sha256 "$SAVED_SHA256"
```

The check exits 0 only for a matching full download. For governed originals
use the REST procedure above with the saved parent collection, publication
and date. Keep the restore isolated on any failure. Check the object version,
retention decisions and access before retrying. Never undo a denial to pass
the check.

## Check every object

`munarium-server object-check` tells whether the object store holds everything
that the rows of the restored database name: originals, sealed evidence and the
files of search artifacts. Run it with the Server settings for the database and
the stores, before you open the installation to callers:

```sh
munarium-server object-check --mode presence --report /srv/restore/check-1
```

The command reads the database and the stores, and writes only its report. It
refuses writes on its database connections and holds no transaction open between
two pages of rows, so it can also run on a standby or beside a serving installation.
It needs the right to list the bucket. Without it, some stores answer "forbidden"
for an object that is absent.

- `--mode presence` compares the size of each object with its row. It does not
  see other bytes of equal size.
- `--mode digest` also reads every byte and compares the SHA-256. Its time is at
  least the size of all objects divided by the throughput of the store.
- `--parallelism N` sets the objects looked at at once. The default is 16 for each
  processor, and 2 in digest mode. Give a value if the store permits more, or if
  a serving installation needs the throughput.

The report directory receives `state.json` with the counts, and `objects.jsonl`
with one line for each object that is not simply there. Both name tenants and
object IDs, and no file name of a document or content. If the command is
interrupted, start it again with the same arguments. It goes on behind the last
page that it finished. Each new check needs a new directory.

| Result | Meaning |
|---|---|
| `missing` | The row names an object that is not there |
| `wrong-size`, `wrong-digest` | Other bytes are there, for example after a later upload to the same path |
| `not-required` | The object is absent, and the row gives a reason for it. `erased`: Server removed the bytes. `denied`: Server refuses readers this original. `expired`: the lifetime of the evidence has passed, so its cleanup can have removed the bytes. Server answers readers of expired evidence as long as its bytes are there. For this absent object they get an error. `retired`, `failed`: the search artifact is out of use. `optional`: the index can do without this file. `removed`: the row went away during the check |
| `never-arrived` | The row was registered for an evidence upload that did not finish |
| `not-checkable` | `other-store`: the row names a store that is not configured, as during a move of originals. `read-failed`: the store does not give this one object. `manifest`: `manifest.json` is there, but the copy of it in the database does not have the digest that is the ID of the artifact, so the other files are not known. `store-not-open`, `row-keeps-changing`, `row`: run the check again, and report it if it stays |

| Exit status | Meaning |
|---|---|
| 0 | Everything that is required is there |
| 1 | At least one object is missing or has other bytes |
| 2 | Wrong arguments or settings. Nothing was checked |
| 3 | No loss was found, but the check did not finish or some objects were not checkable |

If nearly everything is missing, check the bucket, the prefix and the mount first.
For each lost original, bring back the object version or the snapshot from before
the restore time and run the check again. Evidence that was erased after the
restore time is `missing` until you [apply the erasure again](#after-a-restore).
Apply exported denials and holds before the last check, because they decide what
is still required. Objects that exist without a row are not reported.

## Rehearse a restore

[restore_drill.py](../../tools/restore_drill.py) runs the whole procedure on a
disposable installation. It needs Docker, Python 3.11 or later and a
`munarium-server` executable. It starts PostgreSQL with a WAL archive, and a Server
with its files in a directory. Then it takes a base backup, adds documents, replaces
one original, erases one evidence object and restores to the time before these
changes. It requires that `object-check` names exactly the two changed objects,
brings back the earlier version, advances the recovery epoch, applies the erasure
again and requires a check without loss.

```sh
python server/tools/restore_drill.py --server ./munarium-server \
  --receipt restore-receipt.json --documents 200 --document-bytes 16384
```

The receipt lists each step with its time, the sizes, the counts of both checks
and what the drill does not cover. `restore_seconds` is the sum of the steps from
the copy of the base backup to the second check. Raise `--documents`,
`--later-documents`, `--document-bytes` and `--evidence` to come near to your
sizes. `--work` chooses the disk for the files, and Docker stores the database
volumes. `--prepare` and `--cleanup` run a Python file of yours before the base
backup and after the restore time, for example to add data or to run your own
cleanup. They receive the address and the tokens in `DRILL_ORIGIN`, `DRILL_TENANT`,
`DRILL_RW_TOKEN` and `DRILL_MGMT_TOKEN`. The drill removes the containers, volumes
and files that it made. After a failure it keeps the files.

A time from a small drill says nothing about a large installation. Repeat it with
your own backup tool, sizes and hardware.

## After a restore

Server 1.3 adds migrations 0035–0040 for usage evidence, governance, monetary
accounting, reconciliation, guarded commands and source retention. Follow the
[1.3 upgrade/rollback requirements](../guides/server-1.3.md#database-and-configuration-upgrade).
A restored pre-upgrade backup may omit irreversible command effects or later
source denials; keep it isolated and reconcile authoritative records before
serving. Prefer a compatible roll-forward after policy activation.

For Server 1.2 upgrades, preserve the pre-upgrade database as well as source and
artifact storage. Migrations 0032/0033 add provenance and vocabularies; 0034 adds
governance in 1.2.1. An older Server's migrator rejects unknown migrations, so
rolling back the image alone is insufficient, including from 1.2.1 to 1.2.0.
Restore the matching database backup before starting the older image; do not
delete migration-history rows. See the [verified rollback record](../../CONTAINER.md#versions-and-verification).

Sessions opened after the restore point are absent. Token issuance and
revocation records written after that point
are lost. A signed, unexpired token can still verify: the optional deny-list
rejects recorded revocations, not unknown token IDs. Code Mode also checks
issuance and refuses a token if the restore lost its issuance record.
Restore the required revocation state before admitting callers. Runbook applications after the restore
point must be re-applied from their version-controlled definitions. Database
rows and partitions removed by the [index-deletion runbook](index-deletion-runbook.md)
after the restore point may exist again and require the approved removal to be
reapplied; externally deleted object bytes are not restored by the database.

Keep a restored instance isolated from callers until post-backup access changes,
token revocations (when deny-list checking is enabled), logical removals and
authorized deletions have been reconciled. A database restore does not roll back
or purge object-store artifacts, hydrated caches, exports or external backups.
Server 1.3 retains a [source-denial journal](source-retention.md), but restore
does not automatically replay later denials. Export every page independently,
replay holds before denials, requeue applicable cleanup and verify completeness
before serving. This is not an all-copy erasure guarantee. Preserve and reconcile
[guarded command claims](command-recovery.md) as well; a missing claim in an old
backup is not evidence that the command never executed. The [retention inventory](retention-inventory.md) separates retained
history from current eligibility and records the remaining restore coverage.
