# The level tests

A [scaling level](README.md) is proved by one test at full size. This page
says what the test contains, what the runner does of it today, where each
level's test can run and how long it is estimated to take. Numbers are
marked **(m)** measured, **(c)** calculated and **(a)** assumed.

**State.** No level test has run at full size. Small and medium must pass at
full size before Server 1.7.0 is released. Neither large nor extra large has
run at its size, and 1.7.0 may be released without those two tests; the
estimates for them are here so that a deployer or the project can plan the
test. Nothing on this page is an order or a budget.

## What a test contains

The zone-loss drill for 1.7.0 is pending. It uses a small cluster on one
machine with nodes labelled for three zones. Stop all nodes in one zone.
Check that searches continue, the standby takes over when the primary is
lost, writes resume and every acknowledged write survives. Bring the nodes
back and check that they serve again. Record the outcome separately from
the full-size tests. Loss of a real zone has not been tested.

The test of a level is a series of runs, carried out by a person, whose
receipts are put together afterwards. Each installation builds its fixture
once and uses it for all its runs. A test may be split over two
installations, as medium is below: the rates, the variants and the loss of a
process on one machine, and the mix on three Servers, the loss of a machine
and the restore on three. Each part then loads its own fixture, and the
parts count as one test only when their receipts name the same runner, the
same workload, the same Server image and a fixture built for the same case.
A passed part does not close a gap in the other. The series:

1. **The fixture**, built once through the API and used by every later run:
   the documents, each a Word file of 500 KB, the index, and the lineages
   with their facts.
2. **The mix** of ten kinds of request at the level's rate for an hour and
   at twice that rate for ten minutes. A request counts as successful only
   when its audit record was found with the right user and result.
3. **The variant runs**, each changing one thing: each kind alone, an even
   spread over the tenants, one hot lineage and 16 lineages, the request
   quota on and off, 1 to 8 Servers (16 at extra large), and one tenant
   alone. That is 18 runs at small, 20 at medium and large and 21 at extra
   large. The seventh variant, the audit count across sudden stops, is
   carried by the failures.
4. **The failures**, each during a run with full windows: the loss of a
   process at small, and there also a run with a slow disk for the log; the
   loss of a machine at medium; of a search Server, a serving Server and the
   primary at large; of a zone at extra large. The person who runs the test
   stops and starts the processes and machines. The audit count must hold
   across each.
5. **One restore** from a backup after the failures, timed.

## What the runner does today

The runner is [`server/tools/capacity.py`](../../tools/capacity.py) with a
level case; [Run a level case](../guides/measuring-performance.md#run-a-level-case)
has the commands and the receipt. One invocation is one run: the mix, or one
run of one variant. Small is tested with its search in PostgreSQL. Medium is
tested as it is meant to run, with every collection served from index parts
([run a level case](../guides/measuring-performance.md#run-a-level-case));
the fixture and the build of the sustained window then include the parts and
the switch, and the receipt says from where the searches were answered.

- **It does:** build the fixture, with several local writing processes if
  asked, or use a built one from its file; draw the words of searches and
  turns in the shares of the case, which are assumed, or ask every time for
  words of every passage (`--queries common`, which decides nothing); run the
  mix against as many
  Servers as `--servers` names; in a run with a loss, count every ten seconds,
  read back what it wrote and say what the run shows of the loss; spread the
  collections over the
  tenants by the shares of the level; offer the mix in both windows, look up the audit record of every request it counts,
  download originals and compare their digests, start Code Mode runs, and
  write a receipt that names everything the run did not show.
- **It checks each Server that you name:** for a level, give `--ops` once for
  each Server. Before and after the two windows the runner reads from each the
  name of its process, whether it checks appends, and how many reads it has made
  for those checks. A Server stays in `level.not_reached` unless the same
  process answered both times and for no other address given, the check of appends was
  on, and the difference shows at least one read by key and no read of a whole
  ledger or for comparison (`append_checks` in the receipt). The counts are of
  the whole process: they include appends that the run did not send. This has
  not been run against two real Servers.
- **It only records what the person declares:** the request quota on or off
  and a sudden stop. For the Server-count runs it checks the configured
  number. It does not show which Server answered the other requests, and it
  cannot see a Server that `--ops` does not name.
- **It does not yet:** send from several processes or machines, which the
  rates of large and extra large need; cause or observe a loss; check that the installation is configured as its level requires; or put the
  receipts of a series together. All of this is in work.

`level.shown` in a receipt speaks of its one run: it is true only when the run
completed, nothing is in `level.not_reached` and no goal is missed. It is not
the proof of a level, which needs the whole series. No run at full size has
been made.

A run with divided sizes, shortened windows or a variant shows a shape and
never a level.

## Where each test can run

On one machine with 64 logical processors and 128 GiB of memory, with 16 GiB
kept free (a, estimates; nothing was loaded at these sizes):

- **Small at full size: yes.** About 32 GB of memory and 60 GB of disk when
  loaded.
- **Medium at full size, for its rates and the loss of a process: yes.**
  About 40 GB of memory and 700 GB of disk when loaded. The loss of a
  machine needs three machines.
- **Large and extra large: only a shape**, the same mix divided by 10 for
  large and by 20 to 30 for extra large. It shows which resource fills first
  and how the rate rises with 1, 2, 4 and 8 Servers.

## Machines and hours

The machine lists and the hours are assumed (a); the sums of hours are
calculated from the schedule below (c). Other machines change the hours.

| Test | Machines | Hours |
|---|---|---|
| Small, whole | one machine | 16 to 18 |
| Medium: rates, variants, loss of a process | one machine | 17 to 25 |
| Medium: the mix on three Servers, loss of a machine and the other failures, with its own loading | three of 16 processors with local disks, and the load side apart from them | 10 to 20 |
| Medium, whole, on three machines | the same three, one loaded fixture | 21 to 32 |
| Medium: a heavy Code Mode mix afterwards | the same three and two more of 16 processors for the workers | 3 to 5 |
| A candidate machine for Code Mode workers, before a fleet is chosen | one | 1 |
| Search reference: one collection of 20 million passages | one of 32 processors and 256 GiB with fast local disks | 24 |
| Large, whole | 3 database, 3 object store, 8 serving Servers, 2 search Servers, 7 workers, 2 builders, 2 load machines | loading 3 to 14, then 21 to 31 |
| Extra large: the one primary alone, before the documents are loaded | 2 database, 16 serving Servers, 2 search, 4 load machines | loading the facts 6 to 14, then 4 to 8 |
| Extra large, whole | 4 database, 6 object store in three zones, 16 serving Servers, 8 search Servers, 20 workers, 4 builders, 4 load machines | loading 11 to 51, then 26 to 39 |

Not in the lists: machines for Lens, since the tests make learned vectors with
a stand-in and no model; a graphics processor for the search reference; and
Code Mode tests with up to 50 Servers and up to 128 workers, which nobody has
assigned to machines yet.

**The schedule behind the hours (a).**

- Loading uses only the machines that loading needs; the search Servers,
  the workers and the rest start when the index is built. The fast end of
  large and extra large writes the facts beside the documents; every other
  figure adds its parts one after the other.
- Documents arrive at 250 to 50 MB a second at medium and at 1,000 to 200 at
  large and extra large. **Nobody has measured that rate.** At 100 MB a
  second loading alone is 22 hours at large and 78 at extra large (c).
- Facts arrive at 2,000 to 500 a second at medium and 5,000 to 2,000 at the
  larger levels. The index build takes 1 to 3 hours of its own work at
  medium and large and 3 to 9 at extra large.
- The mix and the failures run with full windows. A variant run has windows
  of 15 and 5 minutes, the run with one tenant alone 15 and 10, and each run
  takes 0.13 hours beside its windows; a Server-count run adds 0.2 hours for
  the restart. With full windows for every variant run, a test takes 15 to
  17 hours more (c).
- One to three runs are repeated.
- Small is calculated with one sending process and one writer of the
  fixture. From medium on, the loading hours assume that several processes
  write the fixture side by side. The 0.13 hours beside the windows of a run
  assume that a run is prepared, and the audit report read, for the tenants
  side by side; they do not assume several readers of one tenant's report.
  The runner does neither yet; with it as it is, loading and the reading of
  the audit report take longer from medium on.

## The order

The cheap test comes before the dear one, and a later test starts only when
the one before has passed:

1. On one machine: the upload rate with the small level, which replaces the
   assumed rate; small at full size with its failures; the shape of large at
   one tenth.
2. The candidate worker machine.
3. Medium.
4. The search reference.
5. Large.
6. The one primary at the extra large rate, alone. If it shows that one
   primary does not carry the largest tenant, the 10 TB of extra large have
   not been loaded for nothing. Then extra large.

A test on rented machines is built and removed by script and ends at a
fixed time. It stops at once on a lost audit record or a failed check of
tenant, user, provenance or history, and it stops when loading is slower
than the rate that its plan assumed.
