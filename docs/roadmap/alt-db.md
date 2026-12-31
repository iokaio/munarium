<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Alternative database backends

Some enterprises standardize on a database other than PostgreSQL, or on
a managed cloud data platform, and ask whether Munarium can run on it.
This page:
- names the popular database and cloud data platforms;
- says which of them could back Munarium without losing functionality;
- lists the differences an implementation would have to handle.

Nothing on this page is decided. Platform facts other than Munarium's own
code describe vendor features as generally documented at the time of
writing. Check them against the vendor's current documentation before any
design work starts.

## 1.6 today

**Server.** Production Server stores everything in PostgreSQL. The only
other value of `MUNARIUM_STORE` is `memory`, which is for development and
testing and is not a cluster store ([configuration](../../server/README.md#configuration-env-vars)).
The [docker compose file](../../server/docker-compose.yml) uses PostgreSQL 16
with the pgvector extension. The PostgreSQL code lives in
`munarium-store-pg` (74 migrations) and `munarium-retrieval-pg`. More SQL
sits directly in the `munarium-server` crate; [architecture Server item
2](architecture.md#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)
proposes moving that SQL behind store traits.

**Matrix.** Matrix keeps its own state in its own PostgreSQL store
(`munarium-matrix-store`, 22 migrations at
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-store)).
That state covers the registry, budgets, the job queue and document
source state. This is separate from the many databases Matrix reads *from*
as data sources: PostgreSQL, MySQL, SQL Server, Cosmos DB and DynamoDB
adapters already exist, and they are not affected by this page.

**Lens.** Lens has no database.

**Datastore tier.** Server can already move eligible search work out of
PostgreSQL into immutable artifacts on object storage
([Datastore guide](../../server/docs/guides/datastore.md)). Its catalog,
bindings and build queue stay in PostgreSQL.

### What Munarium relies on in PostgreSQL

These counts were measured in Server at `467e087`. Each feature exists to
protect one of Munarium's guarantees, so a replacement must provide the
same guarantee, not just similar syntax.

| PostgreSQL feature | Where it is used | Guarantee it protects |
|---|---|---|
| Row locks (`SELECT … FOR UPDATE`) | 19 files, including the ledger lineage head | Ledger sequence numbers are allocated in order with no gaps or duplicates |
| `FOR UPDATE SKIP LOCKED` | Build job queue, artifact repair, job-event pruning | Several workers claim different jobs without blocking each other |
| Advisory locks (`pg_advisory_lock`, `pg_try_advisory_lock`) | 16 files: runbook execution, console sessions, MCP generations, budgets, replica fleet, command recovery, collection retention | One writer at a time for a named piece of work across replicas |
| Triggers written in PL/pgSQL | 9 migrations: governance claim and version guards, append-only collection governance, immutable money records, build-job event sequence | History cannot be changed even by code that bypasses the application, and the database stamps certain records itself |
| `INSERT … ON CONFLICT` and `RETURNING` | 37 and 32 files | Idempotent writes and receipts in one round trip |
| `jsonb` | 54 files | Flexible, queryable payloads such as provenance and settings |
| Full-text search (`tsvector`, `to_tsvector('english', …)`, `plainto_tsquery`, `ts_rank`) | Lexical side of hybrid retrieval | Keyword matching and ranking, fused with semantic results |
| pgvector, with HNSW indexes and exact scans | Semantic side of hybrid retrieval | Nearest-neighbour search over embeddings |
| Declarative partitioning | Ledger partitioned by range of `tenant_seq`; collection chunks partitioned by list of `collection_id` | Ledger growth and per-collection index management |
| Generated columns, identities, `bytea` | Search vectors, keys, small binary values | Derived values always match their source |

Matrix's store uses the same patterns on a smaller scale: `SKIP LOCKED`
queue claims, serialized budget reservations and `jsonb`.

## Platform families

### 1. PostgreSQL services: no loss of functionality

These run PostgreSQL itself, so Munarium works unchanged when the service
offers a supported PostgreSQL version and the pgvector extension.

| Platform | Notes |
|---|---|
| Azure Database for PostgreSQL (flexible server) | pgvector must be allow-listed as an extension |
| Amazon RDS for PostgreSQL and Amazon Aurora PostgreSQL-Compatible | Aurora uses its own storage layer but runs PostgreSQL; failover and replica lag differ from self-managed replication |
| Google Cloud SQL for PostgreSQL and AlloyDB for PostgreSQL | AlloyDB adds its own vector index types; Munarium would use standard pgvector |
| Self-managed PostgreSQL, and distributions such as EDB, Crunchy and Percona | The same as the reference deployment |
| Citus (PostgreSQL extension, also offered as Azure Cosmos DB for PostgreSQL) | Works on a single node. Distributing tables needs a distribution key and changes how cross-shard locks, triggers and unique constraints behave, so it needs its own qualification |

**What remains.** Qualify each service against the
[deployment designs](deployment.md#tested-deployment-designs) and the
[external database mode](deployment.md#external-database-mode-in-the-charts).
Document minimum versions, required extensions, connection limits,
pooler compatibility with session-scoped advisory locks, and the identity
options from [cloud identity](identity.md#cloud-identity-for-server-deployments).
This is the recommended answer for almost every customer who asks for
"our cloud's managed database".

### 2. Distributed databases compatible with PostgreSQL: partial

These accept the PostgreSQL wire protocol and most of its SQL, but not all
of the features above. Each needs a feature-by-feature check.

| Platform | Main differences to account for |
|---|---|
| YugabyteDB | Supports pgvector and PL/pgSQL triggers. Advisory lock and `SKIP LOCKED` support and behaviour depend on the version. Hot rows such as a ledger lineage head contend across nodes. Partitioning works differently from PostgreSQL's |
| CockroachDB | Uses serializable isolation by default, so transactions retry and callers must handle retry errors. Advisory locks are not available. Triggers, full-text search and vector search are newer and narrower than PostgreSQL's. Needs replacements for the advisory locks and for some triggers |
| Google Cloud Spanner (PostgreSQL interface) | No extensions, so no pgvector or PostgreSQL full-text search. No triggers or advisory locks. Spanner's own vector and full-text search would need a separate retrieval backend |
| Amazon Aurora DSQL | Optimistic concurrency, no extensions and no triggers. Not a fit for the ledger without redesign |

**Conclusion.** Distributed engines need the same store-trait work as
family 3, plus a retry-aware transaction layer. Their benefit is
multi-region writes. [Scaling](scaling.md) recommends one primary writer
for each ordered ledger, so this benefit does not apply to the ledger
itself.

### 3. Other relational databases: possible with a second store implementation

These can provide every guarantee, but through different features. Each
needs its own implementation of the store traits and its own migrations.

| Platform | Equivalents and differences |
|---|---|
| Microsoft SQL Server and Azure SQL Database / Managed Instance | Row locks with `UPDLOCK, ROWLOCK`; `READPAST` in place of `SKIP LOCKED`; `sp_getapplock` in place of advisory locks; T-SQL triggers; `MERGE` or guarded inserts in place of `ON CONFLICT`; `OUTPUT` in place of `RETURNING`; JSON functions in place of `jsonb`; Full-Text Search with different ranking; a native vector type in recent Azure SQL and SQL Server releases, with approximate vector indexes newer than pgvector's. Partitioning uses partition functions and schemes |
| Oracle Database (23ai and later, including Autonomous Database) | `FOR UPDATE SKIP LOCKED` is native; `DBMS_LOCK` in place of advisory locks; PL/SQL triggers; `MERGE` in place of `ON CONFLICT`; `RETURNING INTO`; native JSON; Oracle Text for keyword search; AI Vector Search with its own vector type and indexes. Partitioning is mature but separately licensed in some editions |
| MySQL 8 and later (including Amazon RDS, Azure Database for MySQL, Google Cloud SQL) | `SKIP LOCKED` and `GET_LOCK` exist, and triggers are available. There is no `RETURNING`; `ON DUPLICATE KEY UPDATE` has different semantics; the `JSON` type is not `jsonb`; full-text ranking differs. Vector support is new or limited to particular editions, so semantic search would likely use the Datastore tier or an external index |
| MariaDB 11.7 and later | Similar to MySQL, adding `RETURNING` on some statements and a vector type with an approximate index |
| IBM Db2 | Relational equivalents exist for locks, queues and triggers, but vector support varies, so there is little demand to justify the cost. Not proposed |

**Differences every relational port must handle:**
- **Ledger ordering.** The lineage-head lock and gap-free sequence
  allocation must keep the same isolation. Some engines default to
  different isolation levels or escalate locks.
- **Session locks.** Advisory locks held for a whole session become
  application locks in a lock table or the engine's equivalent. They must
  be released on disconnect and stay safe behind connection poolers.
- **Immutability in the database.** Every trigger that refuses an update
  or delete must be reproduced. Otherwise the append-only guarantee would
  depend only on application code.
- **Idempotency.** Upsert and receipt patterns must keep exactly-once
  results under concurrent retries. `MERGE` is not atomic in every engine
  without extra locking.
- **Retrieval quality.** Keyword ranking and vector search differ between
  engines, so answers would change. Each backend needs the frozen
  evaluation set to pass at the same quality before it is supported.
- **Partitioning and retention.** Pruning and retention must keep
  historical versions available for point-in-time reads.
- **Migrations.** One migration history for each engine, kept additive and
  in step. Schema drift checks must compare each engine against the
  shared logical schema.

### 4. Document, key-value and wide-column databases: not as the primary store

Examples: Azure Cosmos DB (NoSQL API), Amazon DynamoDB, MongoDB and
MongoDB Atlas, Google Firestore, Apache Cassandra and Amazon Keyspaces.

Some of these offer transactions, conditional writes and vector search.
None offers the combination Munarium's ledger depends on:
- gap-free ordered sequences;
- multi-row transactions across tables;
- database-enforced immutability;
- relational joins for audit and point-in-time reads.

Running on one would mean redesigning the ledger, the audit trail and the
job queue. That is a loss of functionality, not just a port.

**Where they fit.** They remain Matrix *sources*: Cosmos DB and DynamoDB
adapters exist today. They can also hold derived, rebuildable data, such as
Datastore artifacts or caches, where losing the copy costs only a rebuild.

### 5. Cloud data warehouses and lakehouses: not as the primary store

Examples: Snowflake, Databricks, Google BigQuery, Amazon Redshift, Azure
Synapse and Microsoft Fabric.

They are built for analytical reads, not for many small transactional
writes, row locks and work queues. Running Munarium's ledger on one would
cost more and lose its guarantees.

**Where they fit.**
- **Matrix sources** for governed numbers. The Power BI semantic layer is
  planned in [reporting R7](reporting.md#r7-bi-semantic-layers-as-matrix-sources).
- **Destinations** for the governed BI data service and Parquet snapshots
  ([reporting R5](reporting.md#r5-governed-bi-data-service)) and for usage
  data ([usage U10](usage.md#u10-usage-datasets)).

Most "use our data platform" requests are met this way, without moving
Munarium's own store.

## Summary

| Family | Platforms | Functionality | Effort |
|---|---|---|---|
| PostgreSQL services | Azure Database for PostgreSQL, Amazon RDS and Aurora PostgreSQL, Cloud SQL, AlloyDB, self-managed, Citus on one node | Full | S per service: qualification and documentation |
| Distributed, PostgreSQL-compatible | YugabyteDB, CockroachDB, Spanner (PostgreSQL interface), Aurora DSQL | Partial without redesign | L, after store traits |
| Other relational | SQL Server and Azure SQL, Oracle, MySQL, MariaDB | Full, through a second implementation | L per engine, after store traits |
| Document and key-value | Cosmos DB, DynamoDB, MongoDB, Firestore, Cassandra | Not as primary store | Redesign; not proposed |
| Warehouses and lakehouses | Snowflake, Databricks, BigQuery, Redshift, Synapse, Fabric | Not as primary store | Use as sources and export destinations |

## Code changes needed for a second backend

1. **Store traits first.** Finish [architecture Server item
   2](architecture.md#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)
   so that no SQL remains in `munarium-server` and every feature reaches
   storage through traits. This is needed anyway, and is the largest part
   of the work.
2. **Separate the guarantees from the SQL.** Give ordered appends, named
   locks, job claims and immutability their own traits with conformance
   tests, so each engine proves the guarantee rather than copying syntax.
3. **Split retrieval.** Keep lexical and semantic search behind the
   `munarium-retrieval` coordinator, so an engine without good vector or keyword search
   can use the Datastore tier or an external index instead.
4. **One crate per engine.** For example `munarium-store-mssql`, with its
   own migrations and a CI job against a disposable container. PostgreSQL
   remains the reference implementation.
5. **A shared conformance suite.** The same store tests, ledger property
   tests and frozen retrieval evaluation run against every backend, and a
   backend is listed as supported only when all pass.
6. **Matrix.** Its store is smaller, but the same approach applies. It
   should follow Server, not lead it.

## Work units

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| DB1 | Qualify and document managed PostgreSQL services (family 1) | Server, Matrix | S each | External database mode in the charts |
| DB2 | Guarantee traits and conformance suite for ordered appends, locks, job claims and immutability | Server | M | Architecture Server item 2 |
| DB3 | SQL Server and Azure SQL store implementation | Server | L | DB2 |
| DB4 | Oracle store implementation | Server | L | DB2 |
| DB5 | Matrix store traits and a second implementation | Matrix | M to L | DB2 design, one Server backend proven |
| DB6 | Assessment of a distributed PostgreSQL-compatible engine | Server | M | DB2 |

## Decisions needed

1. **Answer to "can we use our cloud's database?".** **Recommendation:**
   yes for managed PostgreSQL on all three clouds (DB1). Document this
   first, because it covers most requests at the lowest cost.
2. **First non-PostgreSQL backend.** **Recommendation:** SQL Server and
   Azure SQL, because they are the most common enterprise standard after
   PostgreSQL. Build it only for a committed customer need, after the
   store traits exist.
3. **NoSQL and warehouses.** **Recommendation:** do not support them as the
   primary store. Support them as Matrix sources and export destinations.
4. **Support level.** **Recommendation:** a backend is supported only when
   it passes the full conformance suite and frozen evaluations, and it is
   added to the [support policy](lifecycle.md#support-and-version-policy).
