# Reading facts and word search candidates from a physical standby

Use this option only with a fenced PostgreSQL writer and its direct physical
standby, serving the same database. Leave it off on managed services that do
not expose streaming receiver state. Server works with the primary alone.

Set `MUNARIUM_REPLICA_URL` through the same secret input as
`MUNARIUM_DATABASE_URL`, using a separate read-only login, TLS and the
standby's verified hostname. Set `MUNARIUM_REPLICA_RECEIVER=replica_ops.receiver`.
Use a schema and function name made of lowercase ASCII letters, digits and
underscores. Set `MUNARIUM_REPLICA_MAX_CONNS` to the standby connection
budget per Server. Its default is the primary pool size. Allow for that many
additional connections and size admission for every request on the primary.
Restart Server after changing these settings.

The startup log and `sizing.database.standby` report the standby budget
separately from the primary. Multiply the pool limit by
`MUNARIUM_REPLICA_COUNT` for normal operation. During a rolling update
allow another quarter of the Servers, rounded up. For example, four Servers
with 20 standby connections each need 80 connections normally and 100 during
an update. Check the larger total against the standby's usable connections
after reservations, the database and read role limits, and any pooler
limits. Allow for other clients. Server opens this pool on demand and
cannot assume a direct connection to PostgreSQL, so it starts without
probing the standby. The primary fit check excludes these connections.
With the Helm chart, the reported total is an upper bound because only API
pods open standby connections.

Word candidates for a primary-approved tenant, collection and index
version can move. The request must have a lexical plan, no semantic leg
and no source filter. The built-in vector leg stays on the primary. Decisions, rights, retention, provenance and the
last source check stay on the primary. So do session reads. This
option provides no benefit for a search that reads Datastore artifacts.

Direct REST and gRPC fact reads with or without a limit can also use the standby.
A scope containing NUL takes the primary path. The primary checks the tenant
and policies and supplies each version's head in one snapshot. Both routes
apply these bounds and the caller's pin to claims and corrections. The reply
reports the maximum head even at an older pin. Append gates, snapshots and
runbook layers including `newestFacts` stay on the primary.

For fact reads, include the primary decision in the cost below. Six warm
exchanges cost 15 ms at 2.5 ms each. If the standby fails, the primary
uses the original bounds. It reads the full chain if `claims_readable_1`
has not been validated. Only primary errors reach the caller. In
`munarium_replica_events_total`, compare `fact_read` with the sum of
`fact_fallback_*` events. Each fallback counts once by cause. Count
`fact_probe` separately. A missing claims grant, unvalidated constraint or
claim decoding failure pauses facts alone. A slow statement pauses facts
after a second without a successful fact read. Connection and history
failures pause both routes. If the constraint is unvalidated, a limited or
scoped request can pause all facts for one second, including plain reads
that do not use the constraint.

If an unlimited claims statement times out, Server retries on the primary
and sends subsequent unlimited reads of that tenant and version straight
to the primary for 60 seconds. Scoped and unscoped reads have separate
entries. A timeout also counts toward the ordinary fact pause.
Limited reads remain eligible. The first timeout counts as
`fact_fallback_timeout` and the later skips as `fact_fallback_slow_version`.
Each Server keeps tenant and version IDs, a scoped flag and expiry times
for up to 300 entries per configured standby connection, one minute of
statement timeouts at 200 ms each. At capacity the earliest expiry is evicted. Losing the record
only permits another attempt.

## With a primary transaction pooler

Follow [the PgBouncer setup](../ops/connection-pooler.md). Point
`MUNARIUM_DATABASE_URL` at a pool for just one database on the fenced
writer. Point `MUNARIUM_DATABASE_DIRECT_URL` at that same database directly.
Use the same Server role. Give both paths the primary permissions below.
At every pooled startup, before migrating, Server checks that both addresses
reach a writable primary with the same database name, OID and PostgreSQL
start time. A mismatch stops startup. These checks catch configuration
mistakes. They cannot enforce the pooler's choice of backend after startup.
If the direct role cannot read the system identifier, Server disables
standby reads. The direct connection registers the history marker
and closes. Each pooled admission checks the marker, epoch, database and
timeline again. Never mix writers or route primary clients to a reader.

The read URI can reach the physical standby directly or through its own
transaction pooler. On the scaling page and in the startup log, compare
the primary client totals including update overlap with `max_client_conn`
and `SHOW POOLS`. Server cannot see the pooler's limits or how many clients
share its backends. Check the sum of backend and reserve pools across
instances plus direct startup sessions against the PostgreSQL limit logged
for the direct role. Budget standby clients separately as described above.

For the [Helm chart](../../deploy/helm/munarium/README.md#connect-through-pgbouncer)
set both `database.poolerSecretName` and `database.replicaSecretName`.
For local Compose, provide the three URI settings above through the process
environment. Use disposable databases with the example's development
credentials only. From `server/` run
`docker compose -f docker-compose.yml -f docker-compose.replica.yml up`.
The overlay configures both Server groups. It does not provision PgBouncer
or replication. The base example still starts its local PostgreSQL service.

## Installation

For an existing word search installation, run the following on the primary.
Fact reads need `SELECT` on `public.claims`, and word searches also need
`SELECT` on `public.index_version_replaced`. If either grant is missing,
the primary continues to answer the affected reads.

```sql
GRANT SELECT ON public.claims, public.index_version_replaced TO replica_reader;
```

Server 1.7.0 [divides `claims` into parts](server-1.7.md#claims-in-parts) and reads the parts by their names. The
division gives each part the rights that roles have on `claims` at that time. If
`claims_00000` exists when you run a grant on `claims` from this page, the division is done, and the role also needs
`SELECT` on every part. This statement gives it:

```sql
DO $$
DECLARE part regclass;
BEGIN
    FOR part IN SELECT inhrelid FROM pg_inherits WHERE inhparent = 'public.claims'::regclass LOOP
        EXECUTE format('GRANT SELECT ON %s TO replica_reader', part);
    END LOOP;
END $$;
```

Apply migrations first. On the primary, as the database administrator, replace
`app_primary` and `replica_reader` with your existing Server and standby roles.
The latter needs database access but no write rights. Use the application
schema in place of `public` where appropriate. Only trusted administrators may
create objects in these schemas. Keep the observer role inaccessible to both
application logins. The function and permissions reach the standby by replay.

```sql
BEGIN;
CREATE ROLE replica_observer NOLOGIN;
GRANT pg_read_all_stats TO replica_observer;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_control_system(),
    pg_catalog.pg_control_checkpoint() TO replica_observer;
CREATE SCHEMA replica_ops AUTHORIZATION replica_observer;
REVOKE ALL ON SCHEMA replica_ops FROM PUBLIC;
SET LOCAL ROLE replica_observer;
CREATE FUNCTION replica_ops.receiver()
RETURNS TABLE(status text, received_tli integer, flushed_lsn pg_lsn,
              checkpoint_tli integer, system_identifier bigint)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog
AS $body$
  SELECT r.status, r.received_tli, r.flushed_lsn,
         (pg_catalog.pg_control_checkpoint()).timeline_id,
         (pg_catalog.pg_control_system()).system_identifier
    FROM pg_catalog.pg_stat_wal_receiver AS r
$body$;
REVOKE ALL ON FUNCTION replica_ops.receiver() FROM PUBLIC;
GRANT USAGE ON SCHEMA replica_ops TO replica_reader;
GRANT EXECUTE ON FUNCTION replica_ops.receiver() TO replica_reader;
RESET ROLE;
GRANT USAGE ON SCHEMA public TO replica_reader;
GRANT SELECT ON public.collection_chunks, public.claims, public.index_version_replaced,
    public.replica_history TO replica_reader;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_control_system() TO app_primary;
ALTER ROLE replica_reader SET default_transaction_read_only = on;
COMMIT;
```

The primary login needs to read and register the marker in `replica_history`,
read `server_installation` and use `pg_control_system`, `pg_is_in_recovery`,
`pg_current_wal_insert_lsn` and `pg_walfile_name`. The reader uses
`pg_is_in_recovery`, `pg_last_wal_replay_lsn`, the five-field helper and
the usual settings and text search functions, including
`matching_index_sources` where execution rights have been restricted.
Only the helper owner needs the statistics role and checkpoint function.
See [PostgreSQL function permissions](https://www.postgresql.org/docs/16/sql-createfunction.html)
and [WAL receiver fields](https://www.postgresql.org/docs/16/monitoring-stats.html#MONITORING-PG-STAT-WAL-RECEIVER-VIEW).

## What to expect

Admission reads a marker and WAL insert position in the existing primary
statement. Each new primary connection checks system and database identity.
Without the setting the request adds no column or command. The standby must
be streaming in recovery with matching system, database, marker, received
and checkpoint timelines. Flush and replay must both cover the position.
A transaction pooler must pin the same backend through commit. Statement
pooling is unsupported. On each standby transaction Server checks the actual
backend and its marker, even on a reused pool connection. Use a transaction
pooler that supports protocol-level prepared statements. Use the same
read-only role on every backend of the standby pooler. A pooler that switches
sessions within a transaction could separate the proof from the data read.

On a warm pool, a read uses six commands in five exchanges. The first sends
`BEGIN` and a transaction-local statement timeout together. The next four
check replay, fetch the data under a fresh read-committed snapshot, check
recovery again and commit. At 2.5 ms per exchange this is 12.5 ms, or 10 ms
more than a single primary fetch, excluding SQL execution and pool overhead.
These are command exchanges. The uncached candidate query also needs a prepare
exchange on either route. With cached proof statements the standby path then
takes six network exchanges (15 ms) before the result, plus the asynchronous
pool return ping. Budget extra prepares on a fresh connection or a pooler
without prepared statement caching. One replay recheck can add another 2.5 ms plus a 2 ms wait. The statement
limit is at most 200 ms and the whole attempt has a 250 ms budget.
A word statement exceeding 200 ms runs again on the primary, adding up to
the attempt budget to its latency. Server discards unsuccessful results and
falls back to the primary. A connection or history failure pauses attempts
for a second, then one caller probes. Lag can pause both routes after a second
without successful proof. Word statement errors pause only the word route
after a second without a successful word read. Watch
`munarium_replica_events_total` by event for reads, lag, unavailable or
wrong-history connections, timeouts, paused requests, probes and disabling.

Fence the old writer and reconcile acknowledged commits before failover.
Drain Server traffic and stop the old pooler sessions first. After fencing
and promotion, change the direct address first, point the pooler at the
same new writer and reconnect its backends. Keep traffic drained until both
agree. Restart Server on the verified writer after a promotion or restore.
An existing process can use the new writer as soon as the pooler does.
An admission that requests a WAL position on a recovering server fails.
A different marker or timeline sends reads to the primary until Server
restarts and registers the new history. Keep traffic drained during the
switch because other primary queries rely on the pooler to reach the writer. A new
timeline or recovery epoch needs a new marker. Never let two independent
writers use the same history. A standby following a promoted writer may
still report the old checkpoint timeline until a restart point. Allow minutes
with the [default five-minute checkpoint interval](https://www.postgresql.org/docs/16/runtime-config-wal.html).
[Restart points](https://www.postgresql.org/docs/16/wal-configuration.html)
require a replayed checkpoint record and can take longer.

To turn routing off, unset the three settings and restart Server. To remove
the helper and its dedicated owner on the primary, reverse only the grants
made for this installation. Preserve any pre-existing grants. The reader
keeps its read-only default. Retire that login separately if no longer needed.

```sql
BEGIN;
DROP FUNCTION replica_ops.receiver();
DROP SCHEMA replica_ops;
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_control_system(),
    pg_catalog.pg_control_checkpoint() FROM replica_observer;
REVOKE pg_read_all_stats FROM replica_observer;
DROP ROLE replica_observer;
REVOKE SELECT ON public.collection_chunks, public.claims, public.index_version_replaced,
    public.replica_history FROM replica_reader;
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_control_system() FROM app_primary;
COMMIT;
```
