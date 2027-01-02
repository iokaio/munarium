# Connect through PgBouncer

Each Server keeps its own connections to PostgreSQL. With many Servers their
sum can exceed `max_connections`, although most connections are idle. PgBouncer
in transaction mode lets all Servers share fewer sessions. Session pooling
also works and needs none of the settings on this page, but saves no sessions
while Servers are connected.

## Set it up

1. Install PgBouncer 1.26.2 or later. Transaction mode needs its support for
   prepared statements, which began with 1.21. Releases up to 1.26.1 have a
   memory fault in it (CVE-2026-145681).
2. Configure the pool. `default_pool_size` is the number of sessions in
   PostgreSQL, and `max_client_conn` must hold the connections of all Servers:

   ```ini
   [pgbouncer]
   pool_mode = transaction
   default_pool_size = 80
   max_client_conn = 2500
   max_prepared_statements = 200
   ```

3. Set two values on the database role of Server, here `munarium`, then
   reconnect PgBouncer. Server refuses to start behind a pooler without them:

   ```sql
   ALTER ROLE munarium SET idle_in_transaction_session_timeout = '60s';
   ALTER ROLE munarium SET plan_cache_mode = 'force_custom_plan';
   ```

   The first one frees the locks of a Server that disappeared. Without a
   pooler, Server sets it for each connection. The second one lets PostgreSQL
   plan a search for its own collection. With many collections, a plan for all
   of them can use up the [lock table](index-deletion-runbook.md#postgresql-lock-capacity).

4. Give Server both addresses:

   | Setting | Address |
   |---|---|
   | `MUNARIUM_DATABASE_URL` | PgBouncer |
   | `MUNARIUM_DATABASE_DIRECT_URL` | PostgreSQL |

Server needs the second address because migrations hold a lock of their
session. It opens that connection at start, runs pending migrations and closes
it. It opens it once more while it
[checks the stored claims](../guides/server-1.7.md#check-that-stored-claims-can-be-read),
and while it builds the indexes for
[append checks by key](../api/rest.md#append-checks-on-large-versions).
The commands `migrate`, `recovery-epoch`, `object-check`, `document-defaults`, `artifact-damage`,
`console-fleet`, `replicas` and `platform-enroll` use it as well. If the address is
missing, Server usually stops at start and names the setting. It does not
notice if PgBouncer has `extra_float_digits` in `ignore_startup_parameters`,
so remove that entry.

With the Helm chart, set
[`database.poolerSecretName`](../../deploy/helm/munarium/README.md#connect-through-pgbouncer)
instead. It sets both addresses. For a separate read pool, see
[physical standby reads](../guides/replica-reads.md#with-a-primary-transaction-pooler).
Server checks that both primary addresses reach the same writable database
before migrations, even when the standby is disabled.

## The owner's address without a pooler

`MUNARIUM_DATABASE_DIRECT_URL` also serves an installation without a pooler whose
Server role does not own the database. Write the same host or socket, port and
database in both addresses; only the role and its password differ. Server then
connects as without a pooler and needs no value on its role. Migrations, the
division of the table `claims`, the ranges of session turns, the partitions of the
ledger and of the audit and the commands above use the owner's role. Requests never
do.

A Server role that does not own the database needs these rights.
Run this as the owner, after the first start or `migrate`, with your schema and
your role in place of `public` and `munarium`:

```sql
GRANT USAGE ON SCHEMA public TO munarium;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO munarium;
GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO munarium;
GRANT EXECUTE ON FUNCTION public.create_collection_partition(text) TO munarium;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO munarium;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO munarium;
```

With [Code Mode](code-mode.md#worker-settings) the role also needs `EXECUTE` on the
queue functions of versions v2, v3 and v4 (`cq_*_v2`, `cq_*_v3`, `cq_*_v4`),
which the migrations take from `PUBLIC`.

The function `create_collection_partition` runs with the owner's rights. It adds
the partition of a new collection and nothing else. Server warns at start if the
right on it is missing. After an index build, PostgreSQL skips the `VACUUM` of the
collection's partition for a role that does not own it, with a warning in its log;
autovacuum does that work.

Server compares the two addresses and not what they lead to. If they name one
PostgreSQL in two ways, such as by name and by IP address, it takes it that there
is a pooler and asks for the two values of step 3. Both addresses of one pooler
count as no pooler, so give the second one the address of PostgreSQL itself.

### When no audit range is left

If the role of the requests does not own the tables, set
`MUNARIUM_DATABASE_DIRECT_URL` to the owner's address. Server then prepares the
ranges of the audit a week ahead, at start and every day. Without that address
nothing prepares them, and a restart fails as soon as a further range is due.

Server warns at start that the role lacks the right. While it runs, the metric
`munarium_audit_ranges_low` becomes 1 when less than two days are left, also if
the daily work keeps failing; alert on that value. The console's monitoring page
then shows `audit ranges: warning, fewer than two days prepared`.

Once no range is left for the time of a record:

- A request that changes something is refused, and nothing is done.
- A read gets an error, a stream at its end, and its record is lost.
- A record that is written without waiting is lost and only counted.

Each lost record is counted in `munarium_interactions_insert_failures_total`
and is not written later.

## Choose the sizes

At each deployment level, count the [request and seal budget](clustering.md#pool-math)
plus two clients per Server for the heartbeat and runbook leases. Add three
clients per Server in the Code Mode queue, one for claims and two for the
reservations of its worker. Include the pods that overlap in an update. With a budget of 40, 35 clients serve requests and five serve seals.
For 50 participating Servers, allow
2,250 clients before [audit export](audit-export.md). If enabled, add one
per destination and one coordinator per Server. The `table_work` of the scale
report does not pass through PgBouncer; it is in the sum below.

The sessions behind PgBouncer have to fit into PostgreSQL:

```text
default_pool_size × PgBouncer instances
  + one direct connection for each Server that starts at the same time
  + three for the table work of each Server, four with an audit archive
  + monitoring, backup and administration
  < max_connections
```

A transaction that waits for a lock or for a file keeps its session. Watch
`cl_waiting` and `maxwait` in `SHOW POOLS`. If clients wait while PostgreSQL has
free processors, raise `default_pool_size`. If its processors are busy, more
sessions do not help. Queue claims and reservations have their own clients,
but can still wait for a PostgreSQL backend. Heartbeats and lease renewals can also wait. A
Server whose heartbeat waits too long looks stopped to the others.

`idle_session_timeout` ends sessions that PgBouncer keeps open. Do not set it
for this role.
