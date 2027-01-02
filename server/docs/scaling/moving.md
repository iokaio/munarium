# Growth and moving between levels

This page says what an installation gains each day, what 1.7.0 lets a
deployer delete, how that stays consistent with backups, and how an
installation moves from one [scaling level](README.md) to the next. Numbers
are marked **(m)** measured, **(c)** calculated and **(a)** assumed.

## Growth

The daily figures rest on assumed inputs (a): extra large is active for 24
hours a day and large for 10, each with one ten-minute peak, which is 87,000
and 36,600 seconds at the sustained rate; an audit record has a body of
2.5 KB, a turn 8 KB, an append 3 KB and a Code Mode run 2 KB; the monetary
history has three rows of 0.5 KB for each of 5.2 million answers a day.

| What | A day at extra large (c) | Kept |
|---|---|---|
| Audit records | 261 million; 650 GB with their bodies | until the deployer's retention |
| Turns of sessions | 8.7 million; 70 GB | until the deployer's retention |
| Facts of the ledger | 8.7 million; 26 GB | for ever |
| Code Mode runs, with their evidence and completion records | 13 million; 26 GB | completion records: no automatic expiry. A stored program with its evidence: until it is purged and no hold keeps it; with no expiry set it stays |
| Monetary history | 15.6 million rows; up to 8 GB | for ever |
| Originals | 200,000 documents; 100 GB | until the deployer erases them; a denial blocks access and leaves the bytes |

Large is about a seventh of this for audit, turns and facts, 36.6 million
audit records a day, and three tenths for originals (c).

**What may be deleted.** In 1.6 nothing removes audit records, turns or
index parts that no version names. For 1.7.0:

- **Audit in time ranges** (implemented, not measured at size). The deployer sets a retention; a whole
  range is exported and then dropped; a hold stops the drop. Unset means
  keep.
- **Audit bodies in the object store** (implemented, not measured at
  size), as a setting from large
  on. The row keeps digest, length and reference. It needs an object store
  with its own interface; a shared directory is not enough, because the
  bodies of a dropped range are removed by their prefix.
- **Turns in ranges by the start time of their session** (implemented, not
  measured at size). A range
  whose sessions have ended, are past retention and carry no hold is
  removed. One hold or one long session keeps its whole range: choose ranges
  of a day where holds are expected, so that a hold keeps a day and not a
  month. Copying the few sessions that must stay out of an old range, so
  that the range can go, is not built.
- **Index parts that no list names** (in work), after every pin, hold and
  running read.
- **Expired tokens, receipts and application history** (implemented).

**What is never deleted.** The ledger is never trimmed and no lineage is
ever split. The monetary history is never trimmed or divided. Their growth
is in the table above instead.

## Backup and restore

The rule for what Server itself cleans out of an object store: it removes
an object only when the database has known for the deployer's
[recovery window](../ops/backup-restore.md#recovery-window) that no row
names it. A restore of PostgreSQL to a time inside the window then finds
the objects that a routine cleanup would otherwise have taken. The window
is implemented, and it does not cover everything:

- An upload to an existing path overwrites the bytes. A restore to a time
  before it needs object versions or snapshots, kept for at least the
  window.
- An erasure that the deployer orders does not wait for the window, and
  after a restore to an earlier time it must be applied again.
- A lifecycle rule of the bucket that removes current objects by age breaks
  the rule.

[Backup and restore](../ops/backup-restore.md) has the procedure and the
full list.

The time of a restore is the size of the database divided by the throughput
of the deployer's storage, plus replay of the log, verification and warming.
An example (c, a): a database of 250 GB at large and of 400 to 600 GB at
extra large, restored at 500 MB a second, transfers in about 8 minutes and
in about 13 to 20; with the other steps, assume 20 and 35 minutes. Those
sizes hold only once audit bodies and the passages of very large collections
have left PostgreSQL and, at extra large, audit has a database of its own.
No restore was timed at these sizes. In 1.7.0 the ledger of one tenant stays
on one primary, so the restore of that primary grows with the ledger;
partitions of the claims do not shorten it.

## Moving between levels

No move asks a customer to upload a document again.

**Small to medium.** Move the originals to an object store or a shared mount
first, then add a second Server, then give PostgreSQL its own machine with a
standby, then move search to index parts. Several Servers must see the same
bytes: the `file` store works only on a shared mount, and Server warns about
it but cannot tell a private disk from a shared one
([clustering](../ops/clustering.md)).

The move of the originals copies and verifies while the installation
serves, then pauses uploads only, compares a last time and restarts the
Servers. Searches, questions and reads go on during the pause; a lone Server
has its normal gap while it restarts. The copy for a rehearsal is
implemented
([source stores](../guides/source-stores.md#rehearse-a-copy-to-object-storage));
a [live move](../guides/source-stores.md#move-originals-while-serving-reads)
is implemented too, with the limits stated there. With trustworthy receipts of the copy, the pause
is estimated at about 11 minutes for a million objects and three Servers
(a), plus the time for running uploads to end and for any copy still due.
The old copy stays at least for the recovery window. A change of the
account or endpoint of a cloud store is not part of this move while the
index artifacts use the same account. Changing the primary stops protected
reads and writes for seconds to a few minutes (a).

The step to parts: give every Server a disk for its index files, and an
object store or shared mount for the artifacts; run the builders with
`MUNARIUM_DATASTORE_BUILDER=enabled`; and start every serving Server with
`MUNARIUM_RETRIEVAL_MODE=datastore` while the selectors of the collections
still say `postgres`, so that PostgreSQL goes on answering. For each
collection, build and verify the parts of every version that serving requires:
the one in use and those that sessions or the horizon keep
([backfill and verify](../guides/datastore.md#5-backfill-and-verify-existing-indexes)).
Promote them all. Then ask your questions, keep the answers, which PostgreSQL
gave, and set the selector to `datastore`; it is refused while a required
version is not promoted
([promote and select](../guides/datastore.md#6-prewarm-promote-and-select-datastore-serving)).
Ask the same questions again and compare; setting the selector back to
`postgres` undoes the switch.
Afterwards a new version of a collection is built, verified and promoted before
it is activated. A medium installation that keeps its search in PostgreSQL
skips this step.

**Medium to large.** The pooler is a setting; with it, reads from a standby
also need the direct address of the primary
([replica reads](../guides/replica-reads.md#with-a-primary-transaction-pooler)).
Search Servers are
added before the switch to two roles. As designed, a new index version
becomes active only when at least one search Server is live and every live
one has opened its parts; with none live, nothing is activated, and with
fewer live than named the switch gives a visible warning. A rolling update
is stricter: both copies are verified before the switch, and the last good
copy is never drained.

**Large to extra large.** Add groups of search Servers; a change of groups
verifies both copies of a part before the switch and never drains the last
good one. Add the zones: the standby in a second zone and the object store
over three. Move audit into its own database.

**Upgrading from 1.6.** Every data format that 1.7 changes gets a migration
that works for each level, on a filled database and while older rows stay
readable. The inventory of those formats is in work; the steps known today
are in [Upgrade Server from 1.6 to 1.7](../guides/server-1.7.md).

## Without internet

Every level runs on the deployer's own hardware: images from a private
registry, an object store or a shared mount on own machines, Lens and the
answering model as local endpoints, and clocks in step. Measure the Code
Mode worker on the deployer's own processors
([sizing](sizing.md#code-mode-workers)).
