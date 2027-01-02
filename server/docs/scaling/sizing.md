# Sizing the scaling levels

This page gives the calculations behind the machines that
[the scaling levels](README.md) name. Numbers are marked **(m)** measured,
**(c)** calculated from the stated inputs and **(a)** assumed. None was
measured at the size of a level: take the results as the place to start
measuring, not as a capacity.

## Search

A collection is searched in PostgreSQL or in an index of sealed parts that a
Server holds on its own disk ([Datastore guide](../guides/datastore.md)).

**Search in PostgreSQL** is the way of small, of small collections at every
level and of a medium installation that wants no object store. Keep a
collection that is searched there at 100,000 passages at most with learned
vectors and 250,000 with words (m). These are the largest sizes measured whose
searches stayed within 1,000 ms at the 95th percentile; for words, what a
larger one needs depends on how common the words of a search are. A search by
learned vectors there scans one index version: about 1 GB for 250,000 passages
(c: a vector of 1,024 numbers of four bytes for each passage).

A collection above the boundary belongs in parts. To keep its passages only
there, set `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM` to the boundary, under the
conditions of
[passages only in the parts of an index](../guides/datastore.md#passages-only-in-the-parts-of-an-index).
It is one number for both kinds of index, so a deployer with learned vectors
sets 100,000. It is off by default.

**One search, measured** (m: 768 numbers, one search at a time, warm, one
Server of 4 processors and 3 GiB, PostgreSQL with 4 processors, 4 GiB and
default settings). Processor seconds and p95. The words of a search stand in
at most ten passages, in a tenth of them or in every one; the ranges cover the
three. The learned searches served from parts are the exception: they were
measured with exact vectors and with words that no passage holds, so that the
vectors alone answer.

| Collection | Searched in PostgreSQL: processor seconds of the database; p95 | Served from parts: Server and database; p95 |
|---|---|---|
| Words, 91,660 passages | 0.01 to 0.39; 16 to 386 ms | about 0.006 and 0.005; 13 ms |
| Words, 250,000 passages | 0.02 to 0.72; 29 to 749 ms | about 0.006 and 0.005; 13 ms |
| Learned, 100,000 passages | 0.58 to 1.26; 245 to 905 ms | 0.018 and 0.012; 44 ms |
| Learned, 250,000 passages | 1.30 to 2.11; 488 to 1,382 ms | 0.029 and 0.012; 55 ms |

**Processors for the searches of a level** (c, from the figures above and the
rates of the level; searches alone, without the other requests). The ordinary
words of a level are half in at most ten passages, four tenths in a tenth of
the passages and one tenth in every passage (a).

| Level and way | Words | Primary, hour / peak | All Servers together, hour / peak |
|---|---|---|---|
| Small, PostgreSQL | none in every passage | 1.6 / 3.2 | — |
| Small, PostgreSQL | every search in every passage | 3.6 / 7.1 | — |
| Medium, parts | ordinary | 0.3 / 0.7 | 0.4 / 0.8 |
| Medium, parts | every search in every passage | 0.4 / 0.7 | 0.5 / 0.9 |
| Medium, PostgreSQL | ordinary | 13.1 / 26.3 | 0.8 / 1.6 |
| Medium, PostgreSQL | every search in every passage | 30.0 / 60.1 | 0.8 / 1.6 |

Small's 16 processors carry either. On 8, a peak of searches with words of
every passage leaves less than one processor for everything else, which is not
shown to suffice. Medium in PostgreSQL needs a primary of 32 processors, which
run out at the peak when about a quarter of all searches use words of every
passage. The collection of 2 million passages was not measured: its time is
taken from that of 250,000 (a).

**Index files at medium.** One version of every collection takes about 21 GiB
on each Server (c, from the bytes a passage measured). A version stays on disk
while it may still be read: the one in use, and those that sessions or the
horizon of the [rollout](../guides/datastore.md#6-prewarm-promote-and-select-datastore-serving)
keep. Three versions of every collection that share no part would take about
63 GiB (c).

**Learned vectors in parts: exact, or a graph.** A build of fewer than 500,000
passages keeps its vectors exact: a search compares every passage and finds
what a full comparison finds. This covers the collections of small and medium.
A larger build makes a graph. On synthetic vectors with topics or few free
directions it found 0.95 to 0.99 of the ten nearest passages with a search list
of 100, and 0.99 to 1.00 with the 200 that new graphs record; on random vectors,
which embeddings of text are not, 0.10 and 0.18. No real embeddings were
measured (m, 768 numbers, up to 250,000 passages). The number is counted for
the passages of the whole index version, not of one part, and a deployer can set it
([Datastore guide](../guides/datastore.md#exact-or-approximate-vectors), which
also says how to compare both with your own questions). An exact search took
0.018 s of Server processor at 100,000 passages, 0.029 s at 250,000 and
0.042 s at 500,000, with p95 of 62 to 72 ms at 500,000 on 4 processors and one
search at a time (m, 768 numbers). All vectors are read in every search, so a
search Server needs about 3 KB of page cache for each passage of a 768-number
model: 1.55 GB for 500,000 (m), 3 GB for the ten collections of 100,000
passages of medium (c).

**The index in parts at large.** One copy of the index for 60 million
passages is 153 to 155 GB on disk, and 399 to 401 GB with full vectors (c).
About 69 GB of it, the codes and the graph of all collections, must stay in
memory for full speed (c). If each of 8 to 12 Servers held a copy, the same
index would take 1.2 to 1.9 TB of disk and 550 to 830 GB of memory. A Server
that starts with an empty disk must first copy what it serves: 13 to 33
minutes for one copy at 200 MB a second (c, the rate assumed). Such a Server
cannot be relied on to carry its share of a ten-minute peak in time; a
Server that restarts reuses its local files. Two search Servers hold two
copies: 306 to 310 GB of disk, 798 to 802 GB with full vectors, and 138 GB
in memory together (c). A serving Server holds none.

**At extra large** the parts for 200 million passages are divided over four
groups of two search Servers: about 128 GB of disk, 332 GB with full vectors,
and 58 GB in memory for each Server (c). Recall and speed at 20 million
passages in one collection are not measured.

Vectors from [Lens](../guides/lens.md) have 768 numbers; the figures above
assume 1,024.

## The one primary

Every protected request needs the PostgreSQL primary for its access decision
and its audit record. Rights, denial and retention of the actual result are
read on the primary again before protected content is released, so a replica
never decides what a caller may read. Replicas add capacity for data and
none for decisions. In this source tree eligible word search candidates and
direct fact reads can come from a standby; behind a pooler a Server also
needs the direct address of the primary
([replica reads](../guides/replica-reads.md)).

What reaches the primary at extra large, 3,000 requests a second, before
audit has a database of its own (c):

| Term | A second | Basis |
|---|---|---|
| Decision statement | 3,000 | one for each request; upper bound |
| Check of the result | about 800 | searches, turns and originals, whose result names documents that the decision could not know (a) |
| Writes of the requests | about 1,500 | appends, turns, sessions, documents and tokens; about 1,300 of them commit durably (a) |
| Code Mode queue | 1,200 | 8 calls for a run (m, counted on one installation); 150 runs a second |
| **These four** | **6,500** | |
| Token read before the body | 400 to 1,200 | 400 if only people's requests carry issued tokens; 1,200 if applications use them as well (a) |
| Request quota | about 10 | refills early in the minute for a tenant that uses a limit of 180,000 requests a minute (a); about 12 a second over a minute that it uses up (c) |
| Audit operations | 4,120 to 4,270 | a result for each request, 3,000, and an admission before every request that is not a plain read, the 600 searches included, and before every original: 1,120 (a). The higher figure adds an admission for each of the 150 Code Mode runs |

| Configuration | Operations a second | Durable commits a second, if each audit operation committed alone |
|---|---|---|
| People's tokens only, the lower admissions | 11,030 | 5,430, of them audit 76 percent |
| Application tokens, the higher admissions | 11,980 | 5,580 |

These are operations. Audit records that wait together share a commit, so
the number of commits and of flushes of the log is lower, and how much lower
is not measured. At the peak most terms double. With audit in a database of
its own, 6,910 and 7,710 operations a second remain on the main primary
under the same assumptions (c).

Whether one primary carries this for a tenant that holds 80 percent of the
load is not known. A test of the primary alone, at the extra large rate and
without the documents of the level, is planned before anything else of extra
large is measured ([the level tests](tests.md)).

## Serving Servers and connections

The numbers of serving Servers, 2 to 3 at medium, 4 to 12 at large and 12 to
50 at extra large, are assumed (a); the level tests give the first measured
ones. A Server sizes its database pool, its request slots and its request
memory together. With a direct connection to the primary it also reports
whether all planned Servers fit the database
([pool math](../ops/clustering.md#pool-math)). Through
[PgBouncer](../ops/connection-pooler.md) it cannot know that: budget the
pooler by the rule on its page. A Server behind a pooler reads from a
standby when it has the
[direct address of the primary](../guides/replica-reads.md#with-a-primary-transaction-pooler);
budget the standby's connections separately.

**More load than the installation carries.** A request of a client that sets
no deadline waits inside the Server, for processor time and for a database
connection. `MUNARIUM_MAX_CONCURRENCY` bounds the requests in flight on each
Server and plane; the next one is refused at once, with 503 `overloaded` on
REST and `RESOURCE_EXHAUSTED` on gRPC ([admission](../ops/admission.md)). Its
default, 128 for each processor as far as the memory for audit records allows,
and at least 512, allows a long wait. To hold the wait near what you accept, set it
to about the requests a second that a Server completes at its limit, measured,
times the seconds of wait that you accept. Setting it turns the default bound
on heavy requests off: set `MUNARIUM_HEAVY_CONCURRENCY` with it.

## Code Mode workers

A program runs on one processor core. On the machine on which the recorded
programs were measured, the program that uses up the work limit takes 22 to
24 of its 30 seconds (m). The figures below assume workers whose single core
is at least 0.9 as fast (a): at 0.85 the same program would take 26 to 28
seconds (c), with little left of its limit. Measure a candidate machine
before you size by them.

Workers at the peak, before headroom (c):

| | Small | Medium | Large | Extra large |
|---|---|---|---|---|
| The recorded programs | 1 of 4 processors | 1 of 8 | 4 of 8 | 10 of 8 |
| If 7 percent of the runs were large programs that take 22 s and succeed (a) | 1 of 5, or 2 of 4 | 6 of 8 | 14 of 16 | 40 of 16 |

The second row is a supposition: the long program that was measured ran into
its work limit and did not succeed.
[Code Mode operations](../ops/code-mode.md) describes the queue and the
worker settings.

## Lens and the answering model

On a graphics processor Lens groups the compatible inputs of one request
when its FP16 graph passes the check at startup. Otherwise, and always on
processors, it embeds and scores one text for each call and scales by
several copies behind one address. The number of Lens machines for a level
is not calculated here: it depends on the model and the device, and neither
was measured at a level's rate. What Lens must carry can be calculated:
embedding the 200 million passages of extra large once, within 30 days, is
about 77 passages a second (c).

The Server's limit of model calls in flight is
`MUNARIUM_INFERENCE_CONCURRENCY` (default 8). Size it as calls a second
times the seconds that one call takes.

## Storage

| | Small | Medium | Large | Extra large |
|---|---|---|---|---|
| Originals | 50 GB | 500 GB | 3 TB | 10 TB |
| New documents a day (a) | 1,000 | 10,000 | 60,000 | 200,000 |

What the database and the object store gain each day, and what may be
deleted, is in [growth](moving.md#growth).

What rows take in PostgreSQL (m): table, indexes and large values after a
vacuum, in one trial with documents of 4,000 bytes and about 500,000
passages, of which one collection of 100,000 had learned vectors of 768
numbers, built twice; without long use.

| One of | Takes |
|---|---|
| Passage in one index version | 3.9 KB |
| Learned vector | 4.4 KB |
| Passage in one version of a learned-vector index, which holds its own copy of the passage and the vector | about 8.3 KB |
| Fact | 1.6 KB, and 0.6 KB for an idempotency record that expires |
| Audit record | 2.9 KB |

In this layout and with vectors of 768 numbers, every further version of a
learned-vector index takes about that much a passage again until the earlier
one is deleted; other vector widths and passage sizes take other amounts. An
index whose passages are
[only in its parts](../guides/datastore.md#passages-only-in-the-parts-of-an-index)
does not hold them in PostgreSQL.
