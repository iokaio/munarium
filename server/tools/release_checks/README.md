# Release checks

These programs start real Server processes on a disposable PostgreSQL and compare what they
store and answer. They cover behavior that needs several processes, an update from 1.6.0, real
waiting times or a full restore. `cargo test` covers the rest.

## Before you start

- Linux with Python 3.11 or later, `curl` with HTTP/2, and `psql`, `pg_dump` and `pg_restore` of version 16.
- PostgreSQL 16 with the extension `vector`, on loopback, with a superuser. Use a server with no
  other data. Each case makes a database named `check_…` and drops it at the end.
- A built `munarium-server`. Cases that update also need the program of 1.6.0.

No case calls a model or an outside service. Every port is on loopback. The address of PostgreSQL has a password, so
it is an environment variable and not an argument:

```sh
export CHECK_POSTGRES_URL=postgres://postgres:throwaway@127.0.0.1:5432/postgres
cd server/tools/release_checks
python3 turn_ranges.py numbers removal --server ../../target/release/munarium-server \
    --work /tmp/turns --revision "$(git rev-parse HEAD)"
```

`--work` is a new directory. It keeps the logs of the Servers, the backups and `receipt.json`. `-h` lists the
cases of a program. `all` runs every case except those that need much time or room; name these.
The exit code is 0 only if every chosen case passed.

## The receipt

`receipt.json` has the SHA-256 of both programs, the revision that you gave, the version of PostgreSQL, the cases
that were not chosen, and for each case every check, every measurement, its limits and its result:

- `passed` or `failed`: the checks of Server.
- `error`: the case could not go on. That says nothing about Server.

It has no credentials. The logs and the backups beside it have test data only.

## The programs

| Program | What it checks | Usual time |
|---|---|---|
| `turn_ranges.py` | Session turns in ranges: numbers of turns, the update from 1.6.0, removal and restore | 15 minutes |
| `turn_ranges.py locks size` | Locks by number of ranges, and the conversion of a large table. These measure, so nothing else should run beside them | by `--sessions` and `--gigabytes` |
| `retention_clock.py` | The removal of old turns with real times | three to four days |
| `facts.py` | Fact reads while 1.6.0 and this Server write, before and after the claims are divided, and after a restore | 15 minutes, 11 of them for `owner` |
| `appends.py` | Appends: the stored rows, the checks by key, the change to them under load and the build of their indexes | by `--claims` |
| `appends.py reads rates` | Times of fact reads by size of a lineage, and rates of appends. These measure, so nothing else should run beside them | by `--sizes` and `--seconds` |

Correctness does not depend on the speed of the machine, so these cases can run on a hosted runner.

`retention_clock.py` keeps its state in `--work`. After an interruption, run the same command again: it goes on with the
same database, and the receipt says how long it stood still. `state.json` has the tokens of its
Servers, so do not publish it.

## What is left to `cargo test`

- A tool set that hides collections answers for a removed turn as for an unknown one:
  `set_policy_rechecks_old_cursors_receipts_and_sessions` in `mcp_tests.rs`.
- In a pinned view, claims with equal numbers in a parent and its child stay in order:
  `fact_reads::a_pinned_view_with_equal_numbers_stays_as_it_is` in `munarium-store-pg`.
- Writes of a parent leave the past of its child as it was: `tests/lineage_numbers.rs` in `munarium-store-pg`.
- A claim that replaces or disputes a fact ends the use of a certified answer:
  `facts_require_live_claims_and_static_authority` in `certified_cases.rs`.
- A governance policy that changes while appends run: `tests/append_claims.rs` in `munarium-store-pg`.
