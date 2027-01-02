# Scaling Munarium Server 1.7: small to extra large

Server 1.7 is built for four scaling levels, from one machine for a team to
an installation for the largest enterprise or a government. Every level runs
the same images and the same API, and every level also runs on the deployer's
own hardware without internet.

**No level has passed its test at full size.** Server 1.7.0 is not released
before the work listed below, with the migration of every data format from
1.6, is implemented for all four levels, and before small and medium have
passed their tests at full size. Neither large nor extra large has run at
its size, and 1.7.0 may be released without those two tests. What this
documentation says about large and extra large is calculated from the design
and the code; a deployer who depends on them must measure.

This page states the levels, what each runs on, where each ends, the work and
its state, and how a level is proved. Three pages hold the detail:

- [Sizing](sizing.md): the calculations behind the machines of each level.
- [Growth and moving between levels](moving.md): what grows, what is deleted,
  backup, and how an installation moves from one level to the next.
- [The level tests](tests.md): what a test contains, what exists of it, where
  it can run and how long it takes.

**How numbers are marked.** The sizes and rates that define a level are
targets. Defaults of settings and the definitions of the tests are quoted
from the code. Every other number carries a mark: **(m)** measured, **(c)**
calculated from the stated inputs, **(a)** assumed. Three groups are assumed
as a whole and marked once where they appear: the machine layout of each
level, the schedule of a test, and the row sizes behind the daily growth.
Nothing on these pages was measured at the size of a level.
The [zone-loss drill](tests.md#what-a-test-contains) for 1.7.0, with three
zone labels on one machine, is pending. Loss of a real zone has not been
tested.

## The four levels

| | Small | Medium | Large | Extra large |
|---|---|---|---|---|
| For | a team or a trial | a company or a department | a large enterprise, departments as tenants | the largest enterprise or a government |
| Named users | 100 | 2,000 | 15,000 | 50,000 |
| Requests a second, for an hour / for a ten-minute peak | 20 / 40 | 200 / 400 | 1,000 / 2,000 | 3,000 / 6,000 |
| Of these a second: searches / fact reads / turns / appends / Code Mode runs | 4 / 10 / 0.7 / 0.7 / 1 | 40 / 100 / 7 / 7 / 10 | 200 / 500 / 33 / 33 / 50 | 600 / 1,500 / 100 / 100 / 150 |
| Original documents, 500 KB each | 100,000; 50 GB | 1 million; 500 GB | 6 million; 3 TB | 20 million; 10 TB |
| Passages in all / in the largest collection | 1 million / 250,000 | 10 million / 2 million | 60 million / 10 million | 200 million / 20 million |
| Facts in ledger lineages / lineages | 100,000 / 100 | 2 million / 2,000 | 20 million / 20,000 | 100 million / 100,000 |
| Tenants (share of the largest in the load) | 1 | 3 (60%) | 20 (50%) | 20 (80%) |
| Collections | 10 | 100 | 1,000 | 5,000 |

The levels are the cases `level-small`, `level-medium`, `level-large` and
`level-xl` of [`server/tools/capacity.json`](../../tools/capacity.json), which
also holds the whole mix of ten kinds of request. They are not the older
cases `small`, `medium` and `large` of the same file, which are many times
smaller.

## What each level runs on, and where it ends

The machine layouts are assumed starting points (a); [sizing](sizing.md)
gives the calculations.

### Small

- **Runs on** one machine of 16 processors and 32 GB: one Server,
  PostgreSQL, the originals in PostgreSQL or on a disk and, if wanted, one
  Code Mode worker of 4 processors. Search runs in PostgreSQL. Eight
  processors are shown by calculation for ordinary words only
  ([sizing](sizing.md#search)).
- **A failure** of the machine stops the service until a restart or a restore.
- **Ends** at its one machine, and earlier for search by learned vectors in
  PostgreSQL: one such search reads about 1 GB in a collection of 250,000
  passages (c: 1,024 numbers of four bytes for each passage).

### Medium

- **Runs on** 2 to 3 Servers behind a gateway, a PostgreSQL primary of 16
  processors with a standby, the originals and the index parts in an object
  store or on a shared mount, one Code Mode worker of 8 processors on the
  shared queue, and separate builders.
- **Search** is served from [index parts](../guides/datastore.md#indexes-in-parts)
  on the Servers' own disks, for all collections. Learned vectors are exact
  there. Each Server holds the parts of every collection, about 21 GiB for one
  version of each (c).
- **Without an object store** a medium installation can keep its search in
  PostgreSQL. It then needs 32 processors for the primary, which run out when
  about a quarter of all searches use words that every passage holds (c).
- **A failure** of a Server: the others keep serving. Of the primary:
  protected reads and writes stop until the standby has taken over. Of a
  standby: run two and require one of them (`ANY 1`), as the chart's zone
  profile does. In a local trial of this layout at small size, requests went on
  while a standby machine was gone. One required standby alone is the choice of
  someone who accepts that every request stops, reads included, until it returns
  or the setting is changed
  ([standbys](../ops/clustering.md#standbys-and-the-loss-of-a-database-machine)).
- **Ends** where each Server can no longer hold and search every collection
  by itself: large has six times the passages, about 300 retrievals a second
  (c: 200 searches, and 33 turns that each search three collections) and
  collections of 10 million passages, whose learned vectors are searched by a
  graph, not exactly. A medium installation that searches in PostgreSQL ends
  at its primary.

### Large

- **Runs on** 4 to 12 serving Servers with an autoscaler, two search Servers
  in two failure domains, a primary with a synchronous standby and read
  replicas, a connection pooler, 4 to 14 Code Mode workers, and builders that
  share the parts of one build.
- **Two roles of the same image.** A serving Server answers the public API
  and holds no index. A search Server holds every part of every index on its
  own disk and answers only the serving Servers; each of the two must carry
  the peak alone. Below large one Server does both.
- **Standbys behind the pooler.** A Server that reaches the primary through a
  pooler reads from a standby when it also has the
  [direct address of that primary](../guides/replica-reads.md#with-a-primary-transaction-pooler).
  Fact reads have been tried this way, word search candidates not yet.
- **A failure** of one search Server: the other carries all searches. Of the
  primary: as medium, and with the synchronous standby no acknowledged record
  is lost. Of the only synchronous standby: every request stops, reads included.
  To keep serving, name one of the read replicas as a second synchronous
  candidate
  ([what it needs](../ops/clustering.md#standbys-and-the-loss-of-a-database-machine)).
- **Ends** at the log and the size of the one primary, and at what two
  machines can hold of the index: about 69 GB of it, the codes and the graph
  of all collections, must stay in memory on each for full speed (c).

### Extra large

- **Runs on** 12 to 50 serving Servers in two or three zones, eight search
  Servers in four groups of two, a primary with a synchronous standby in a
  second zone and replicas, audit in a database of its own, 10 to 40 Code
  Mode workers, and an object store over three zones.
- **A failure** of a zone: each group of search Servers and the standby keep
  a copy in another zone, and the object store keeps every object readable.
  Where the standby is the only synchronous one, the loss of its zone stops every
  request; a replica in a third zone can be the second candidate
  ([standbys](../ops/clustering.md#standbys-and-the-loss-of-a-database-machine)).
- **Ends** at the one primary that takes the access decisions and the ledger
  of one tenant, and at the lock of one lineage. Whether one primary carries
  the largest tenant of this level is the greatest unknown of these pages;
  [sizing](sizing.md#the-one-primary) gives the calculated load.
- **A second form for many tenants.** Whole tenants can be placed on
  different installations, each with its own primary. Moving a tenant between
  installations is not part of 1.7.0.

One limit holds at every level: the appends to one single lineage are bounded
by the one lock of that lineage. No level needs more than the design aim of
500 appends a second on one lineage (a); extra large plans 200 a second at
its peak over all lineages. The rate is not measured.

## The work and its state

**Implemented** means: in this source tree, and not measured at the size of
the level. **In work** means: designed or being built for 1.7.0, and not, or
not completely, in this source tree; the row says which part is there. Each row names the lowest level that needs it. Implemented
work has focused tests in this tree unless its row says otherwise. None of it
is measured at the size of its level, and one complete test run over all of it
together is still to come.

| What limited 1.6 | What 1.7.0 does | Needed from | State |
|---|---|---|---|
| A fact read and an append read the whole lineage; an append held its lock for several exchanges with the database | The write of an append under the lineage lock is one database call, and every write to a lineage gets a number above all earlier ones. A fact read with a limit reads only its rows once the [stored claims are checked](../guides/server-1.7.md#check-that-stored-claims-can-be-read). The checks of an append can read by key (`MUNARIUM_GATE_READS`, default `full`); a version with chronology rules always reads all claims | medium | Implemented, with the prerequisites in [append checks on large versions](../api/rest.md#append-checks-on-large-versions). Reading by key becomes the default only after a comparison with the full read at size |
| The request quota took a database round trip for every few requests and a policy read for every request | Refill in one call, larger blocks for large limits, the token read once | large | Implemented |
| Every request committed its own audit record | Records that wait together share a commit; a request is recorded before it is answered | all | Implemented |
| Audit records, turns and unused index parts were never deleted | Audit and turns in time ranges with the deployer's retention and holds; audit bodies in the object store | large | Implemented. Audit records and [session turns](../guides/server-1.7.md#session-turns-in-ranges) are kept in ranges of time, which a retention removes as a whole unless they are held; audit bodies can go to an object store. The retentions are unset by default. Missing: removal of index parts that no version names. See [growth](moving.md#growth) |
| An index version was one file, opened whole by every Server and rebuilt whole | Indexes in sealed parts, with learned vectors and document filters; open indexes bounded by bytes; local files reused after a restart; searches admitted only when the required index versions are open | large | Implemented. A new version of a large collection can also write only the passages of [changed documents](../guides/datastore.md#changed-passages-in-postgresql) |
| Every Server held every index | Serving Servers and search Servers as two roles of one image | large | Implemented. See [search Servers](../ops/search-servers.md) |
| One set of search Servers holds the whole index | Parts divided over groups of search Servers | extra large | Implemented. See [search Servers](../ops/search-servers.md) |
| Passages of very large collections stay in PostgreSQL | Passages outside PostgreSQL for very large collections | extra large | Implemented for direct builds, of word search and of learned vectors, and off by default, under the conditions of [passages only in the parts of an index](../guides/datastore.md#passages-only-in-the-parts-of-an-index) |
| Search and data reads all ran on the primary | The decisions of a request are read together; sessions are read in pages. A Server can read eligible [word search candidates from a physical standby](../guides/replica-reads.md) | large | Implemented: eligible word search candidates and direct fact reads can come from a physical standby. With a transaction pooler on the primary, Server also needs a [direct address of the same fenced writer](../guides/replica-reads.md#with-a-primary-transaction-pooler); the standby can have a pooler of its own. Vector search, session reads, append checks, snapshots and decisions stay on the primary |
| Connections to PostgreSQL grew with the Servers | [PgBouncer in transaction mode](../ops/connection-pooler.md); pool, request slots and memory sized together | large | Implemented. Through a pooler Server cannot check that all planned Servers fit the database; the deployer budgets the pooler |
| Code Mode, new in 1.7, needs workers that many Servers can share | A shared queue in PostgreSQL, workers that pull from it and scale with demand | medium | Implemented. See [Code Mode](../ops/code-mode.md) |
| Expired tokens, receipts and application history were never cleaned | Retention and a paced cleanup | large | Implemented |
| Lens embedded and scored one text at a time | Compatible inputs of one request are grouped where the FP16 graph passes its check at startup, which needs a graphics processor; otherwise Lens keeps one row for each call. Where the stage that embeds with a retrieval model has at least two execution slots, capacity is reserved for small requests; the queue is bounded. On processors Lens scales by several copies | large | Implemented |
| Originals on a private disk bind an installation to one Server | Moving the originals to an object store while serving | medium, when leaving a private disk | Implemented: [originals move while Server serves reads](../guides/source-stores.md#move-originals-while-serving-reads), with the limits stated there; no move starts by itself, and none while a Server reports a cloud index |
| The fingerprint of a collection is one value of at most 1 GB | A stream form | extra large | Implemented for the fingerprint that the collection vocabulary compares |
| Audit shares the primary with everything else | Audit in a database of its own | extra large | In work. The tree holds the storage side of a paired audit database; no setting of Server turns it on |
| One zone | Spread over zones, standby in a second zone, object store over three | extra large | Implemented in the Helm chart and off by default ([losing a zone](../../deploy/helm/munarium/README.md#losing-a-zone)); not tested with a zone lost |
| All claims of an installation are in one table, and the id of a claim says nothing about where it is stored | Claims in partitions by a bucket that the ids of new claims carry. Claims written by 1.6 keep their ids and stay in a partition of their own; no id is rewritten | extra large | Implemented, not measured at this size. [Choose the number of parts](../guides/server-1.7.md#claims-in-parts) before the upgrade |
| A routine cleanup could remove objects that a restored database still names; restore times by size are unknown | A cleanup by Server removes an object only after the [recovery window](../ops/backup-restore.md#recovery-window), with the limits named there; a restore procedure with times measured by size | large | Implemented: the recovery window and a [timed restore rehearsal](../ops/backup-restore.md#rehearse-a-restore) on a disposable installation. Missing: restore times at large and extra large |
| Data formats of 1.6 | Migration of every changed format, for each level | all | In work. [Update the data, by level](../guides/update-1.6-to-1.7.md) says what each format needs, and the [upgrade guide](../guides/server-1.7.md) has the preparation that runs beside the service and a local timing of some migrations. Missing: a rehearsal for each level on a filled installation |
| The load tool covered small workloads only | [Level cases](../guides/measuring-performance.md#run-a-level-case) with variants and a reusable fixture, one run at a time | all | Implemented: level cases, variants, reusable fixtures, several local writing processes for a fixture, a check of the configured number of Servers in the Server-count runs, a medium run served from index parts, a check of each Server named to the runner (one process answered with the check of appends on, and over the windows it counted reads by key and no whole or comparison read, whoever wrote), and receipts that name what a run did not show. Not run: that check against two real Servers, and any level at full size. In work: requests from several processes and machines, and putting the receipts of a series together. See [the level tests](tests.md#what-the-runner-does-today) |

Two further changes were assessed and are not part of 1.7.0: less queue work
on the database that owns Code Mode, and the ledger of one tenant over
several primaries. In 1.7.0 the ledger of one tenant stays on one primary,
and the time to restore that primary grows with the ledger.

## How a level is proved

A level is proved when its whole test has passed at full size. The test is a
series of runs whose results a person puts together; no single run proves a
level.

- The mix at the level's rate for one hour and at twice that rate for ten
  minutes, with at least 999 of 1,000 requests successful for each kind.
- The 95th percentile, without model time, within 250 ms for a light read,
  1 s for a search and 500 ms for a write.
- No answered request without its audit record, and no failed check of
  tenant, user, history or provenance.
- The stated failures of the level, each during a run with full windows: the
  loss of a process at small, of a machine at medium, of a search Server, a
  serving Server and the primary at large, and of a zone at extra large.
  After the series, one restore from a backup, timed.
- The variant runs, which change one thing of the mix each.
- Nothing left open in the receipts.

A test that has only run proves nothing. [The level tests](tests.md) says
what the runner does of this today and what is still missing.

## What no level changes

Tenant separation, access rules, append-only history, point-in-time reads,
approvals and provenance are the same at every level. No change listed here
trades one of them for speed: a withdrawn right is never late because a
replica or a cache answered, the ledger is never trimmed, and no lineage is
ever split.

## Relation to other pages

The [design paper for review, dated 1 January 2027](Scaling-Munarium-Server-1.7.docx), is a Word document; its Appendix A lists the unfinished work.

The [scaling roadmap](../../../docs/roadmap/scaling.md) reviews 1.6 and
proposes work across Server, Matrix and Lens; where it and these pages
differ on Server 1.7, these pages govern. The settings named here are in the
[configuration reference](../../README.md#configuration-env-vars), running
several Servers in [clustering](../ops/clustering.md), and the measuring
method in [measuring performance](../guides/measuring-performance.md).
