# Munarium Server — release notes

These are source release notes. See the [container publication record](CONTAINER.md#versions-and-verification)
for registry availability, digests and public signing instructions. The detailed
[Server 1.3.0 release notes](docs/guides/release-notes-1.3.0.md) cover every PR since
1.2.1 and the subsequent image publication.

## 1.7.3 (unreleased)

- A Server could fail to start with `duplicate key value violates unique
  constraint "tenants_slug_key"` when another process added the same new tenant
  at that moment. It now finds the row that the other process added. 1.6.0 has
  the same fault.

- A new version of an index could not come into use on a collection served from
  the datastore beside search Servers: a promotion waited until every search
  Server had the version open, and they open only a version that is or was in
  use or that waits to become active. A promotion that is refused for this now
  has them open it, so send it again after a minute. The same applies where an
  expectation wants the staged artifact open before the promotion.

- On HTTP/1, a REST reply given before Server read the whole request body, such
  as a refused search, now carries `Connection: close`. Server could already
  close the connection after such a reply without saying so, and a client that
  kept it then lost its next request.
- Citations of a PDF now return the [rectangles of the cited lines](docs/reference/citation-locators.md#open-a-cited-page)
  in `regions`, and one rectangle around them in `region` if it covers no
  other text. Citations of a Word file return the page of the last save when
  the file records it consistently. `page_missing` and `region_missing` name
  the reason when a part is unknown. Office files record no line positions and
  get no rectangle. This needs an `exact@1` index built by this release.
  Existing versions keep their answers, and nothing is built without a request.
  [The next requested build](docs/reference/citation-locators.md#upgrade-an-exact-index-for-rectangles)
  of an `exact@1` scope makes a new, complete version. It takes text that a
  document service recovered, and vectors of unchanged chunks, from the
  previous one. Reading a large PDF takes about twice as long as before.

- A new version of a semantic index copies the vectors of unchanged chunks from
  an earlier version in the same vector space, the newest one that was in use,
  and requests vectors only for the other chunks.

- A new serving pod could get searches before the network let it reach the
  search Servers, and answered them with 503 during a rollout. A Server that
  asks search Servers is now ready once every listed search Server of each
  live group has answered it, or after 60 seconds with a warning. It does not
  become unready by this later.

- With a Code Mode worker, losing a synchronous standby also stopped `/readyz` and
  `/metrics`: the reservations of the worker waited for the commits and took the
  request connections, until Kubernetes removed every Server from its Service.
  Reservations now have two connections of their own, so a participating Server
  can open 17 primary connections where it opened 15, with a budget of 10. A
  reservation, a heartbeat and the check of a Server's requirements now end their
  own wait for a lock before the Server gives them up, so they no longer leave
  sessions waiting for locks in PostgreSQL. Requests still wait for the standby.

- Index artifacts are built with exact vectors up to 499,999 passages of a version;
  the default of `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` was 4,096. An exact
  search finds the nearest passages; the graph does not find all of them. The count
  is the version's, also where the version is divided into parts. New graphs record
  a search list of 200, not 100, set by `MUNARIUM_DATASTORE_VECTOR_SEARCH_LIST`.
  Artifacts that exist keep their vectors and their list. See
  [exact or approximate vectors](docs/guides/datastore.md#exact-or-approximate-vectors).

- A Server without a build workspace refused to read, verify, bind and promote
  index artifacts with 400, and the console's promotion failed. A Server that
  only answers requests has no such directory, so a chart installation with
  search Servers could not promote an index. Only a build asks for it now.

- Helm chart: `searchServers.enabled` needs `builder.enabled=true` and
  `builder.staging.sizeLimit`, and the render fails without them. The serving,
  builder, search and migration pods no longer get a variable for each Service
  of the namespace (`enableServiceLinks: false`).

- `POST /v1.2/search` now returns the `execution` object that `/v1/search`
  returns: with `disclose_execution: true`, and for a collection with inference
  stages also without it. Before, it returned none.

- The console page of findings is fast with many findings. Migration 0184 adds indexes
  by severity and time, of all findings and of those of gate and Matrix rules, which
  `migrate --prepare` builds before the update without stopping writes. Without them, one
  page of 9.5 million findings took 8 seconds; with them, under 0.1 seconds. The lists of
  findings, sessions and tokens now count up to 10,000 rows and say "of more than 10,000"
  above that.

- The audit report of a large installation was slow, in 1.6 too: its statement sorted
  by the text of the time, so that PostgreSQL read and sorted every audit record. It
  now reads the index on the time. On 22 million records a page took 91 seconds with
  bodies and 37 seconds without; now it takes 0.1 seconds with bodies and 0.06 seconds
  without, and the next page the same. The lists of findings, runs, tokens, drafts and
  index versions sorted the same way and are corrected.

- A search statement no longer runs on without a limit after the deadline of its
  request. Server gives it the time left as its `statement_timeout` and sends
  none when it finds no time left, so an overloaded Server stops work that nobody
  waits for. PostgreSQL counts the limit for each exchange, so a statement can
  still end after the deadline. A search answers 503
  `inference-stage-unavailable` when Server refuses one of its statements for
  lack of time, or takes the statement's cancellation for the deadline, also
  under `prefer`, and a question over several collections then fails as a whole.
  Under an explicit `collection_availability` policy a collection that ran into
  the `timeout_ms` of its own binding, while the caller has time left, is instead
  reported `unavailable` with the reason `binding_timeout` and contributes
  nothing, as for a failed inference stage.
  [Details](docs/guides/inference-endpoints.md#search-statements-and-the-deadline)

- A failed automatic vocabulary generation now names the class of its error in
  the warning (`error_class`, for example `provider-error` or `timeout`), without the
  error text.

- Restarts and updates behind a load balancer no longer lose requests while a
  Server ends: `MUNARIUM_SHUTDOWN_DELAY_SECS` keeps the listeners open after the
  stop signal while `/readyz` reports 503. It is 0 unless set. The Helm chart
  sets 10 seconds for serving and search pods (`shutdownDelaySecs`) and adds it
  to their termination grace.
  [Details](docs/ops/clustering.md)

- A search of learned vectors that PostgreSQL answers is faster. In a measurement with
  100,000 vectors of 768 values and no document filter, the statement that reads the
  vectors took about 400 ms on one processor instead of about 900 ms. PostgreSQL can now
  also use [several processors](docs/guides/retrieval-sizing.md#semantic-vector-dimensions)
  for it, with and without a filter. Results are as before.

- Server supports PostgreSQL 16 only. At startup it now logs
  [a warning](docs/guides/server-1.7.md#check-the-version-of-postgresql) if the
  database has another major version, and continues.

- Index builds and the binding of many sources now work on large collections. Each
  document took a lock of its own until the transaction ended, so that about 12,500
  documents stopped with `out of shared memory` on PostgreSQL with its default
  settings. While Servers of 1.6 still run, their builds keep that limit.

- You can now limit how long Server keeps the questions, answers and evidence of
  sessions. Set [`MUNARIUM_SESSION_RETENTION_DAYS`](docs/guides/server-1.7.md#remove-old-turns).
  It also expires sessions that are idle for this time. `POST /v1/session-holds` keeps
  the turns of one session beyond it. Unset, Server keeps all turns as before.

- The table of claims is now divided into parts by lineage, so that its indexes
  stay small when it grows large. After the upgrade, one Server
  [divides the table](docs/guides/server-1.7.md#claims-in-parts) in the background while
  requests go on. It begins when no older Server is left. `MUNARIUM_CLAIM_PARTS`
  sets the number of parts, 16 if unset. With very many claims, choose it before the
  upgrade, because it cannot be changed later. IDs of new claims have the same length and form as before.

- The turns of sessions are now stored in ranges by time, which prepares
  the removal of old turns without deleting single rows. Nothing is removed by this. After the
  upgrade, one Server [converts the table](docs/guides/server-1.7.md#session-turns-in-ranges)
  in the background while requests go on. It begins when no older Server is left.
  `MUNARIUM_SESSION_TURN_RANGE` sets the width of a range.

- The passages of very large collections can be only in the parts of their index,
  and no longer in PostgreSQL. `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM` sets the
  size from which a queued build does this. It is off by default and needs
  `MUNARIUM_RECOVERY_WINDOW_DAYS` and an object store for the parts. See
  [Passages only in the parts of an index](docs/guides/datastore.md#passages-only-in-the-parts-of-an-index).

- Server can now remove index files that nothing uses any more from the artifact
  store. Until now they stayed for ever. It does so only if
  `MUNARIUM_RECOVERY_WINDOW_DAYS` is set and, if sessions never expire,
  `MUNARIUM_DATASTORE_RETIRED_RETENTION` too. Old versions of an index then stop
  being searchable after `MUNARIUM_DATASTORE_RETIRED_RETENTION`, a setting that had
  no effect before. Read
  [what to decide first](docs/guides/server-1.7.md#files-of-old-index-versions). The new command
  `munarium-server erased-index-files` names the files that still have passages
  of an erased document, and what each one waits for. A version whose passages
  are not in PostgreSQL cannot be built again once it is given up. A warning,
  the answer to a search and the refusal to activate it say so.

- Separate Servers can now hold the search indexes. Set
  `MUNARIUM_SERVER_ROLE=search` on them and `serving` on the Servers that answer
  requests. Rights are decided and checked only by the serving Servers, and the
  connection needs a certificate on both sides. Without the setting, one Server
  does both as before, without a network call. A new version of an index becomes
  active by itself as soon as every running search Server has it open, and the
  Helm chart can run them with `searchServers.enabled`. With
  `MUNARIUM_SEARCH_GROUPS`, each group of search Servers holds only some parts of
  every index, so an index can be larger than one machine. The results are the same
  as from one Server, and searches go on while the groups change. The scale report
  shows the disk of each group and why a version that waited cannot become active.
  See [Search Servers](docs/ops/search-servers.md).

- The new command `munarium-server migrate` updates the database before the Servers are
  replaced, and `migrate --check` shows what it would do. In the Helm chart a job runs
  it in every upgrade, and pods now have 10 minutes to start. A migration no longer
  waits for a table without limit while requests wait behind it. The commands
  `artifact-damage`, `console-fleet`, `platform-enroll` and `sign-in-settings` no
  longer update an older database without saying so. See
  [Update the database first](docs/ops/deployment-runbook.md#update-the-database-first).

- `munarium-server migrate --prepare` does the long work of eleven migrations while 1.6
  Servers still run, so that large tables are locked only for moments. See
  [Prepare large tables](docs/ops/deployment-runbook.md#prepare-large-tables).

- For this, the migrations 0104, 0109, 0114, 0116 and 0118 changed after they had been
  on `main`. They make the same schema, and a
  [database from a build of `main`](docs/ops/deployment-runbook.md#a-database-from-a-build-of-main)
  keeps working.

- `MUNARIUM_REPLICA_URL` lets a [physical standby](docs/guides/replica-reads.md)
  serve word search candidates and direct fact reads with or without a limit.
  The primary still checks rights and sets the bounds of each read. On existing
  installations, grant the standby read role `SELECT` on `public.claims` and
  `public.index_version_replaced`. The primary continues to answer reads that
  the standby cannot serve.

- The console can now [run an evaluation](docs/guides/console-evaluations.md): upload
  a question file of `mmctl eval`, check the number of model calls, start the run
  and read its result. Several Servers share the work, and a question that was
  sent is never sent again. Server stores the expected answers in one PostgreSQL
  table, so they are also in backups. They go when all answers are graded unless you choose
  otherwise. `mmctl eval` remains the way without keys in Server.
  `GET /v1/evaluations` and `GET /v1/evaluations/{id}` return results to the
  management role. Starting needs the new permission `evaluation.start` and
  `token.issue`. New settings are `MUNARIUM_EVALUATION_MAX_QUESTIONS` and
  `MUNARIUM_EVALUATION_PARALLEL`. Migration 0170 adds four tables.

- **Needs attention** in the console now shows
  [certified answers that Server withdrew because their evidence changed](docs/guides/certified-answers.md#when-the-evidence-changes),
  with a link to their review items. Only an operator who may change review items
  sees the entry and its count.

- A single question can now report
  [possible conflicts between collections](docs/guides/multi-collection.md#ask-a-single-question).
  Send `"multi_collection": true` to `POST /v1.2/query` or `POST /v1.2/answers`,
  the same gRPC operations or MCP `ask` with `collections`. The reply names the
  collection behind each statement and pairs verified quotations. An empty list
  does not establish agreement. Without the option the prompt and the reply are
  unchanged. Earlier Servers refuse the field. Accuracy with a real model has not
  been measured.

- Fact reads with `limit` or `scope_prefix` no longer read every claim of the
  version, so their time no longer grows with it, except for a scope with few
  facts. See [Time of a fact read](docs/api/rest.md#time-of-a-fact-read). After
  the first start, Server adds a constraint to the table `claims` and
  [checks the stored claims](docs/guides/server-1.7.md#check-that-stored-claims-can-be-read)
  in the background. PostgreSQL then refuses a claim that Server cannot read.

- The new setting `MUNARIUM_GATE_READS` lets the checks of an append read only the
  claims with the proposed keys, so that the time of an append no longer grows with
  the version. The default `full` keeps the present reads. See
  [append checks on large versions](docs/api/rest.md#append-checks-on-large-versions).

- A facts layer of a research profile can read only its newest facts, with the new
  field `newestFacts`. A turn on a version with many facts is then faster. If facts
  are left out, the layer has `truncated: true` in the response. See
  [facts of a long version](docs/guides/evidence-hierarchy.md#facts-of-a-long-version).

- A collection with more than about 10 million files can now get a vocabulary.
  Previously each generation failed, also a manual one. A generation no longer loads
  the list of all files into memory, and its result is kept if other files than the
  sampled ones change meanwhile. See
  [Large collections](docs/guides/collection-vocabularies.md#large-collections).

- Automatic vocabulary generation now starts again only when the number of files in a
  collection has changed by 1 percent, or a sampled file has changed. Previously one
  new file among millions started another model call. Collections with up to 100 files
  keep the earlier behavior. Set `MUNARIUM_VOCABULARY_CHANGE_PERCENT=0` to keep it for
  all. See [When a changed collection gets new terms](docs/guides/collection-vocabularies.md#when-a-changed-collection-gets-new-terms).

- Facts of a parent and a child version with the same sequence number now have a
  fixed order, by claim ID. Before, their order was not stable: a read with the
  same `as_of_seq` could give another order after a later append.

- An evidence upload no longer needs memory for the whole artifact when Server
  stores it. Server copies it in pieces of 1 MiB to the file store and of 8 MiB
  to Azure Blob, S3, GCS or PostgreSQL. A failure before the copy is complete
  also no longer uses up the upload grant. The limit of 256 MiB and the form of
  the stored data are unchanged. See
  [raw evidence uploads](docs/ops/admission.md#raw-evidence-uploads). For S3 and
  GCS, add a [rule for parts of unfinished uploads](docs/guides/source-stores.md#parts-of-unfinished-uploads).

- With these stores, `PUT /v1/sources` and the gRPC stream `PutSource` no
  longer keep a large document in memory. It waits in a temporary file, which
  counts against `MUNARIUM_DOWNLOAD_DISK_BYTES`, so give that setting room for
  the documents that arrive at the same time. A container with a read-only root
  filesystem needs a writable temporary directory, as the Helm chart provides.
  Downloads of originals already need one. See
  [large documents](docs/ops/admission.md#large-documents).

- With the file store, Azure Blob, S3 or GCS, one document can now have up to
  1 GiB, and up to 5 GiB with the new setting `MUNARIUM_DOCUMENT_BYTES`. This
  applies to `PUT /v1/sources` and the gRPC stream `PutSource`. PostgreSQL and
  requests to the JSON routes stay at 256 MiB. A document above 256 MiB is
  accepted only when every Server supports it. Read
  [what to check first](docs/ops/admission.md#large-documents).

- One batch and one chunk of a bulk upload can now have 5,000 files instead of
  500. The request still has at most 256 MiB. Update every Server before you send
  more than 500 files at once, also with `mmctl bulk upload --chunk-files`. See
  [upgrading request limits](docs/api/rest.md#upgrading-request-limits).

- The profile `s3` of `docker-compose.yml` now starts SeaweedFS instead of
  MinIO, whose pinned image can no longer be downloaded. The service is called
  `s3`, creates its bucket itself and has new
  [test credentials](docs/guides/source-stores.md#local-dev-with-an-s3-service-end-to-end).
  `MUNARIUM_HOST_S3` replaces `MUNARIUM_HOST_MINIO`. The volume `miniodata` of an
  earlier start stays and is not read.

- A bulk upload with its manifest in parts can no longer start while a Server of an
  earlier release runs. That Server could not find the session, so a long upload
  could fail in the middle. The refusal names it. See
  [upgrading request limits](docs/api/rest.md#upgrading-request-limits).

- You can now limit how long Server keeps expired access tokens, receipts of
  application operations and the application audit history. Set
  [`MUNARIUM_IDENTITY_RETENTION_DAYS`](docs/guides/application-credentials.md#keep-tokens-and-their-history-for-a-limited-time).
  Unset, Server keeps them as before. One Server at a time now removes old
  records, in small batches, and ends idle sessions. Previously every Server
  did this for all old idempotency records, MCP operation keys and sessions.
  Migration 0162 adds four indexes and briefly holds writes to these tables.

- The new operator command `munarium-server object-check` tells after a restore
  whether the object store holds every original, sealed evidence object and search
  artifact file that the database names, and whether erased bytes are there again.
  `DELETE /v1/evidence/{id}` now removes the bytes of evidence that was already
  purged, in case an older copy of the store brought them back. See
  [Check every object](docs/ops/backup-restore.md#check-every-object).

- A REST, gRPC, MCP or console request whose body stops arriving is now refused
  after 60 seconds with 400 `invalid-input` (gRPC `INVALID_ARGUMENT`), which
  names `request.idle_seconds`. Previously it kept its memory, and outside the
  console its request slot, until the client or a proxy closed the connection.
  An upload that keeps arriving may still take as long as it needs. Set the
  time with `MUNARIUM_REQUEST_IDLE_SECS`. See
  [Request bodies that stop arriving](docs/ops/admission.md#request-bodies-that-stop-arriving).

- A write to a memory version now takes a number above every number of its
  lineage. Previously it did not look at child versions. A later claim on a
  parent could get a number that lay below the head of a child. Then a read of
  the child pinned at an earlier number changed, and a command on the child did
  not notice the new claim. Numbers that were already given stay as they are,
  so a read pinned between such numbers keeps its present result. Migration
  0145 briefly holds ledger writes. During a rolling update, older instances
  still number in the old way until they stop.

- Server now works out its [database connections](docs/ops/clustering.md#pool-math)
  and [request slots](docs/ops/admission.md#settings) from the processors, the
  memory and what the database permits. Values that you set stay as they are.
  Without `MUNARIUM_REPLICA_COUNT` a Server keeps its 10 connections, unless the
  database permits fewer.
  `GET /v1/reports/scale` and the Health page warn if all planned Servers need more
  connections than the database permits. Server 1.8 will refuse to start then.

- On builders with `MUNARIUM_DATASTORE_DIRECT_SPOOL=enabled`, the memory, the
  sources at once and the disk of a build now follow the request memory, the
  processors and the free staging disk. Before, they were 256 MiB, 2 and 8 GiB
  on every machine. Values that you set stay as they are, and a builder with
  little memory or disk no longer needs smaller settings. See
  [direct-build preparation](docs/guides/datastore.md#postgresql-direct-build-preparation).

- Reads with a known largest reply now reserve memory for it before they start:
  audit pages with bodies, evidence rows, lists of feedback, vocabulary proposals
  and reviews, and MCP calls if `MUNARIUM_MCP_RESULT_MAX_BYTES` is above 2 MiB.
  While the request memory is full they get 503 `overloaded` with `Retry-After`.
  Before, Server went above its limit. If the largest reply does not fit even
  into the whole request memory, these calls get 413 `result-too-large`. Then
  ask for fewer rows with `limit`, raise `MUNARIUM_REQUEST_MEMORY_BYTES`, or for
  MCP lower the result size. Reads without a known largest reply, such as facts,
  sessions and whole lists, reserve it in steps while it is written and can get
  the same answers. Facts, findings and contexts are counted as soon as their rows
  arrive from PostgreSQL. Evidence from Matrix waits for room within the deadline of its
  layer, and is unavailable if twice its size is more than the request memory.
  Replies of writes are never refused. See
  [memory for large requests and replies](docs/ops/admission.md#memory-for-large-requests-and-replies).
  `GET /v1/reports/scale` also shows what small requests can take beside it.

- `deadlineMs` of a research profile layer now has a limit of 600000 milliseconds,
  `session.layer_deadline_ms`. Values above the limit are refused when the runbook
  is validated. See
  [time limit of a Matrix layer](docs/guides/evidence-hierarchy.md#time-limit-of-a-matrix-layer).

- Heavy requests such as builds, runs and answers now get at most three quarters
  of the request slots, so that they cannot shut out short ones. Set
  `MUNARIUM_HEAVY_CONCURRENCY=0` for the earlier behavior. Nothing
  changes if you set any of the three settings for slots.

- A request that waits too long for a database connection now fails with 503
  [`database-busy`](docs/api/errors.md#problem-database-busy) instead of 500
  `storage-error`.

- The default of `MUNARIUM_REQUEST_MEMORY_BYTES` is no longer larger than the
  container. This changes only containers below 1 GiB.

- Many Servers can now share fewer database sessions through
  [PgBouncer in transaction mode](docs/ops/connection-pooler.md). The new
  setting `MUNARIUM_DATABASE_DIRECT_URL` names PostgreSQL itself for migrations.

- After a restart, Server now uses the datastore artifacts on its local disk
  again. Previously it fetched all of them from the artifact store, and the old
  files stayed beside the new ones. Every byte is compared with the manifest
  before the first use, and a changed file is fetched again. Each Server process
  needs [its own local directory](docs/guides/datastore.md#storage-and-engine-selection):
  a second one on the same directory no longer starts in Datastore mode.
  In the embedded library, `L1Cache::reconcile_startup` keeps complete
  artifacts and takes the directory for one process.
- A new version of a collection with 500,000 passages or more now stores only
  the passages of changed documents in PostgreSQL and reads the others from an
  older version. Such a build no longer reads unchanged documents again.
  `MUNARIUM_INDEX_CHANGED_ROWS_FROM` sets another size or `off`. Builds store
  complete versions while an older Server is live. Read
  [Changed passages in PostgreSQL](docs/guides/datastore.md#changed-passages-in-postgresql)
  before you return to an older release. Migration 0154 adds the two tables
  that name the older version and the replaced documents.

- Open datastore indexes now use much less memory. Text and full
  vectors stay in the local files, and a short copy of the vectors in memory
  finds the passages to compare. Scores do not change, and artifacts need no
  rebuild. A limit for
  [their memory](docs/guides/datastore.md#memory-of-open-indexes) replaces the
  limit of eight open indexes. It is one quarter of the request memory, and
  256 MiB without a container limit, which is too little for large indexes.
  `MUNARIUM_DATASTORE_L0_BYTES` changes it. `GET /v1/reports/scale` shows it
  and counts it with the other memory.
  In the embedded library, `OpenShard::record` and `OpenShard::records` now
  read from the artifact and return results, and `LocalFileStore::mapped`
  opens an artifact in this way.

- A runbook run now continues on [another Server](docs/ops/clustering.md#diagnosing-a-crash-orphaned-run)
  if its own stops, loses the database or the caller disconnects. Previously
  the run stayed `running` for good. An interrupted step that needed approval
  asks for it again. Runs no longer hold a database connection each beside
  the pool. All runs of a Server share one. This adds migration 0138.
- A search of one collection sends fewer commands to PostgreSQL. The token, the
  collection with its access level, its retention, the index version, the
  vocabulary revision and the inference binding are now read in one statement,
  on every request and on the primary. Refusals and their order are the same.
- A session turn sends fewer commands to PostgreSQL too. One statement reads the
  token, the session, its runbook and the retention of earlier turns, and one
  more reads all collections of the runbook. After a wait for a model or an
  embedding endpoint the collections are read again.
- The lists of collections and runbooks read their collections in one statement,
  however many there are. Before, each collection cost two or three statements.
- A read of facts, of a context or of a head walks the chain of its version once.
  The parts of a context now come from one point in time, and the head that a
  fact read returns is never below the facts beside it.
- Any number of turns can now run at the same time in one session. Each gets its
  number from the session in one statement. Before, a turn could end with a
  storage error after its answer was made, when several took the same number.
  Migration 0156 adds a column to `sessions`.
- `GET /v1/sessions/{id}` and `ServerApiService.GetSession` accept `limit` and
  `after_ordinal`, to read a long session in parts. Without them the reply has
  all turns, as before.

- A new version of a collection now builds only the documents that changed in
  the datastore. It keeps the artifacts of the active version for all others,
  and search reads them as one index. A large index is sealed in several parts
  of at most 500,000 passages, and a build holds the passages of one part at a
  time. Keep those artifacts in storage also
  after their version was retired. `MUNARIUM_DATASTORE_PART_PASSAGES=off`
  restores one complete artifact for each version. Builds do so by themselves
  while an older Server is live. Read
  [Indexes in parts](docs/guides/datastore.md#indexes-in-parts) before you
  return to an older release. Migration 0147 adds the table of parts.

- Creating a collection no longer stops searches. Previously it waited until
  the running searches of all collections in PostgreSQL had ended, and every
  later one, also of other tenants, waited for it. Existing collections need
  no change.

- Creating the next partition of the ledger no longer stops ledger reads and
  writes. Previously it waited for every running read of the ledger, and all
  later requests that use the ledger waited for it. If a read of the whole
  ledger is running, the sweep now gives up at once and tries again after five
  minutes.

- Semantic search now works in `datastore` retrieval mode for collections that
  the rollout selector leaves on PostgreSQL. Previously it was refused for all
  collections in this mode.

- Document filters now work with an approximate vector index in the datastore.
  Previously such a search was refused. Existing artifacts need no rebuild.

- New datastore artifacts carry the path, media type, content digest and date
  of each document. Document filters are applied inside the artifact, and
  PostgreSQL no longer sends a list of all matching documents for each search.
  Older artifacts still work with that list. Build them again to gain the
  speed. Servers of 1.6.0 can read the new artifacts.

- The datastore now serves semantic indexes. A backfill or rebuild of a
  semantic index copies its learned vectors, without a call to the embedding
  endpoint. Promote the artifact before you route the collection to the
  datastore. Artifacts of semantic indexes from earlier releases must be built
  again. If the endpoint fails and the policy permits an answer by words only,
  the datastore gives that answer too.

- A copy of a PostgreSQL index in the datastore now gets an approximate vector
  index from `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` chunks on, as direct
  builds do. Set it to `off` to keep exact vectors. Existing copies stay as
  they are.

- The OpenAPI document now describes the body of `PUT /v1/quotas`
  correctly, as `QuotaChange`. It showed the fields of a review decision
  instead, which Server refuses with 422. The body of `POST /v1/reviews/{id}`
  is now named `ReviewChange`, with the same fields as before. Server itself
  accepts what it accepted before. See
  [Application quotas](docs/ops/quotas.md).

- State the [date of a document](docs/api/rest.md#document-dates) when you
  upload it, and restrict search, ask and session turns to an inclusive range
  of dates with `document_date` in the [document filter](docs/api/rest.md#document-filters).
  Server derives the date from nothing else. Documents without a date match
  no range. Migration 0132 adds the columns. Build a collection index again
  to apply dates. An index built before this release refuses a date range
  until then.

  **An upload without a date removes an earlier one.** A 1.6.0 client or
  `mmctl` states no date. If it uploads a dated file again, the date is gone
  and that client does not mention it. The response says
  `document_date_removed: true`, and `GET /v1/sources/{source_id}` shows the
  stored date. Upgrade loaders before you state dates. `mmctl bulk upload`
  takes the dates from a file with `--document-dates`. In bulk sessions a
  changed date now makes a file `needed` although its bytes are stored.

- [Audit reports with bodies](docs/api/rest.md#audit-pages-with-bodies)
  now page at 8 MiB of JSON by default. Operators can change
  `MUNARIUM_REPORT_AUDIT_BYTES`. A larger first entry is sent whole
  on its own page. A default page of 100 rows with two 32 KiB captures
  per row generally fits, but a request for more than about 125 such rows
  can return fewer than requested. **Update 1.6 clients that stop on a
  short page** to follow `next_cursor` until absent or they can miss
  records. `next_before` remains available for older clients.

- Fixed the gateway of the [Helm chart](deploy/helm/munarium/README.md#gateway).
  In 1.6.0, every gRPC call through it failed, because Envoy Gateway sent it
  to the REST port. A REST request that took longer than 15 seconds ended
  with 504, or broke off if it was a stream. gRPC and REST now share one route, and
  two new values, `gateway.requestTimeout` and `gateway.streamIdleTimeout`,
  set the time limits. The chart now needs Envoy Gateway 1.8 or later. The
  Envoy files for Compose had the same limit of 15 seconds for REST.

- Evidence tables now load side by side. Previously one slow read held up the
  first page of every other table in the process, and verifying a large table
  held up unrelated requests. Readers of the same table share one load and its
  memory. `MUNARIUM_EVIDENCE_CACHE_BYTES` sets how much is kept for further
  pages, and a fixed maximum of 16 tables no longer applies.

- The caches for embedding responses and shape validation now have a limit in
  bytes, set by `MUNARIUM_EMBEDDING_CACHE_BYTES` and
  `MUNARIUM_VALIDATION_CACHE_BYTES`. Validation results were never removed
  before, and embedding responses were counted without regard to their size.
  The [scale report](docs/ops/admission.md#memory-for-large-requests-and-replies)
  and the Health page compare request memory and caches with the memory limit
  of the container, and warn if they do not fit.

- Collection queries now lock only the partitions they need. Previously
  PostgreSQL could report `out of shared memory` on a server with many
  collections, even during a search in one collection. In a single session
  on PostgreSQL 16.15 with default settings, filtering sources first failed
  at 2,519 empty collection partitions and verifying an index at 2,520.
  Concurrent operations can exhaust lock space sooner. Planning with the
  collection ID on each call can add one database round trip per search
  statement. See [PostgreSQL lock capacity](docs/ops/index-deletion-runbook.md#postgresql-lock-capacity).

- The local capacity suite adds a [Server limits trial](docs/guides/measuring-performance.md#run-the-server-limits-trial)
  with generated documents, mixed traffic, a second tenant and interrupted
  upload recovery. Receipts distinguish planned boundaries from observed results.

- [Bulk uploads](docs/guides/loading-corpora.md) can now declare up to
  1,000,000 documents and send the manifest in resumable parts. Upgrade all
  replicas before using parts. The existing single request still accepts up
  to 100,000 entries and returns the full list of filenames still needed.

- [Code Mode](docs/ops/code-mode.md) passes a table on to the compute worker
  while it reads it. Server no longer holds the whole table in memory, which
  took twice the size of the table. With sources in PostgreSQL such a read
  takes part in the allowance for original downloads.

- [Large tables for Code Mode](docs/ops/code-mode.md#large-tables), up to
  1,000,000 rows and 256 MiB, can be allowed with `COMPUTE_LARGE` on the worker
  and `MUNARIUM_COMPUTE_LARGE` on Server. Both are off by default. The setting
  stays off until its own containment check, its load test and the accuracy
  evaluation have passed. Limits and results of other tables do not change.

- The Helm chart can give the serving pods resources, an autoscaler, a
  disruption budget and a spread over nodes. All of it is optional. The
  production profile turns all of it on, with two to six serving pods. Check that
  your nodes have room for them and that the cluster has a metrics server, or set
  `autoscaling.enabled: false` and `replicas`. The chart now always states the number of
  Server processes in `MUNARIUM_REPLICA_COUNT`; before, it did so only with
  `providerReplicaCount`. Remove an override of that variable and use the
  value. See [more serving pods](deploy/helm/munarium/README.md#more-serving-pods).

- Quotas, large vocabularies, larger document defaults and console sessions can
  now be enabled with any number of running replicas, so also with an
  autoscaler. Before, the number had to equal `MUNARIUM_REPLICA_COUNT` on every
  replica. That variable now only states how many processes the database
  connections are planned for. A replica that stops in order signs off. One that
  disappears holds such a change back for 10 minutes, or until
  `munarium-server replicas confirm-stopped` records that it has stopped.
  Each replica opens one database connection more, for its heartbeat. See
  [replicas that stop or lose contact](docs/ops/clustering.md#replicas-that-stop-or-lose-contact).

- All replicas now count the `rpm` and `tpm` limits of a provider configuration
  together in PostgreSQL. Each replica used to enforce its own share, or the
  whole limit when `MUNARIUM_REPLICA_COUNT` was not set, as with the plain Helm
  chart. Replicas can now be added and removed at any time. The count no longer
  starts again when the configuration changes or a replica restarts. Replicas
  of earlier versions still count alone during an upgrade. See
  [provider limits](docs/ops/clustering.md#provider-limits).

- Forms of the administration console now work on every replica with the
  default sign-in too, and after a restart. Before, a form was refused as
  stale when its answer reached another replica than the page. While a replica
  of an earlier version is still running, this can happen with it.

- A Code Mode result with an unpaired surrogate now names that cause.

- The [capability report](docs/api/capabilities.md#features-that-need-postgresql)
  has a new field, `postgres_features`. It lists the features that need
  PostgreSQL and says what the replica does with each of them. On the memory
  store most are refused. Capability tokens are issued there without a record,
  and provider settings last until the process ends.

- PostgreSQL now releases the original download queue when a waiting
  replica goes silent for five seconds, even if its connection stays open.

- **New limits for silent database connections.** PostgreSQL now ends a
  transaction of Server after 60 seconds without a statement. A Server that
  vanished behind a proxy could keep it. The right to execute a runbook run
  ends after 30 seconds without a renewal. After a short network fault a live
  run goes on only if no other instance has taken it. Before you upgrade, check
  [your own limits and connection poolers](docs/guides/server-1.7.md#check-database-limits-and-connection-poolers).

- [Raw REST evidence uploads](docs/ops/admission.md#raw-evidence-uploads)
  now share temporary disk space with original downloads. In a local Windows
  test with the memory store, the process working set fell from 85 to 22 MiB
  for one 64 MiB upload and from 652 to 23 MiB for ten concurrent uploads.
  Senders paused after 63 MiB each. Publication still needs the complete
  artifact in memory. Server now allows 60 seconds without data and 540
  seconds to receive the body. A 256 MiB upload needs about 0.5 MB/s.
  After a timeout, restart the PUT while the grant is still valid.
  A `Content-Length` that conflicts with the manifest now returns 409
  before Server reserves upload quota or temporary space.

- [Original downloads](docs/ops/admission.md#postgresql-original-reads)
  verify the full document in one storage read before returning any range.
  PostgreSQL readers share a 256 MiB allowance and use up to half the pool.
  Older replicas do not count toward the allowance until upgraded.
  Allow at least 60 seconds for client and proxy timeouts. A download that
  times out waiting for capacity or staging returns 503 with `Retry-After`.

- The startup log reports [document memory requirements](docs/guides/document-intelligence.md#isolated-pdf-extraction)
  and warns when the default skip policy can omit a full-size document.
  The console shows deferred document counts for each version on a
  tenant's build job page and explains how to recover.

- [Isolated workers](docs/guides/document-intelligence.md#isolated-pdf-extraction)
  now use smaller defaults when the process pool cannot hold one full job.
  This keeps small workbooks and PDFs searchable on fresh installations
  with the 1 GiB fallback pool. Explicit settings still take precedence.

- Database operators can [preview and accept document defaults](docs/guides/document-intelligence.md#review-document-defaults)
  one at a time. Server checks live replicas and records the reviewed effect.
  After a worker change, processes keep serving but leave builds queued until
  they restart.

- [Large document jobs](docs/guides/document-intelligence.md#large-document-jobs)
  stream Word bodies up to 512 MiB and support up to 1,000 local OCR pages.
  Existing databases keep the previous isolated PDF and local OCR defaults
  until the operator opts in. Size the process pool before switching.

- The [extraction cache](docs/guides/datastore.md#choose-extraction-cache-sizes)
  accepts up to 128 MiB of text and 16 MiB of coordinates. Existing deployments
  keep their previous limits until the database operator accepts the change.
- [Spreadsheet extraction](docs/guides/document-intelligence.md#exact-span-extraction)
  reads up to ten million cells, 128 MiB per XLS file and 1 GiB per unpacked
  workbook archive. Upgrade all workers before submitting larger inputs.
  Upload limits stay unchanged.
- The [Helm chart](deploy/helm/munarium/README.md#compute-worker) and a second
  Compose file can run the compute worker for Code Mode. Both leave it off by
  default. `tls-init --client <name>` generates the client certificate with
  which Server identifies itself to the worker.

- The image of the Code Mode worker has one known vulnerability finding,
  CVE-2026-146838 in the C library (`libc6`). Debian 12 has no corrected
  package. The defect needs a locale with the character set CP1255. The image
  has the file of this character set, but no locale. Vulnerability scanners
  still report the finding.
  Releases [accept it](docs/guides/releasing.md#accepted-scan-finding) through
  31 March 2027 only. The Server image does not contain this library.

- The Helm chart now drops all Linux capabilities from the serving and builder
  pods. Until now a namespace that enforces the Pod Security Standard
  `restricted` refused them. All released charts have this gap.

- [Server metrics](docs/guides/measuring-performance.md) now report cumulative
  wait seconds for PostgreSQL connections, evidence and inference admission,
  and direct build memory reservations. The pool series cover only explicit
  checkouts for quotas, evidence totals and the runbook lock. Caches report
  `munarium_cache_entries` and, where known, `munarium_cache_bytes`.
  Older Servers do not expose these new series.

- **Changed transcript access.** Access tokens must still permit every
  collection that supplied a stored passage, even for ordinary turns.
  If access is missing, Server withholds the whole transcript. A 403 or
  gRPC `PERMISSION_DENIED` on close can mean the session is closed and the
  turns were withheld. Repeating the close is safe. See
  [session transcripts](docs/api/rest.md#session-transcripts).
- [`ServerApiService`](docs/api/grpc.md#services) is the canonical gRPC surface.
  The eight older services retain their methods and fields.

- Runbook starts and approvals now release the PostgreSQL run lock before
  replying. An immediate approval no longer has to wait for PostgreSQL to
  notice a closed connection. Concurrent executors still receive `run-locked`.

- **Changed document searches in open sessions.** A turn can search a
  collection only if the opening clearance and the current token both
  permit it. A narrower token can yield fewer results or a 403 when it
  removes every permitted collection. A wider token cannot expand the
  session. Multi-collection and statement-support reports still require
  the full opening clearance. See the [upgrade guide](docs/guides/server-1.7.md#check-open-sessions-after-a-token-change).
- **Changed transcript access.** Access tokens must still permit every
  collection that supplied a stored passage, even for ordinary turns.
  If access is missing, Server withholds the whole transcript. A 403 or
  gRPC `PERMISSION_DENIED` on close can mean the session is closed and the
  turns were withheld. Repeating the close is safe. See
  [session transcripts](docs/api/rest.md#session-transcripts).
- PostgreSQL deployments can [export audit metadata](docs/ops/audit-export.md)
  to HTTPS and OTLP receivers. Migration 0119 copies no history. Capture
  starts at registration. The index expires after 30 days. A receiver
  refusal retries with a bounded pause. OTLP partial replies delay the
  next batch and report known event losses. A gap records the interval
  when capture stopped after prolonged inactivity.

## 1.7.2 (unreleased)

- Concurrent questions can reuse the same [certified answer](docs/guides/certified-answers.md)
  without waiting for one another to finish checking the evidence. A withdrawal
  still prevents any later decision to reuse that answer.

- A slow log reader no longer holds up requests. The 1 MiB log queue
  discards the oldest waiting lines when full. A line larger than the queue
  is dropped whole. Check `munarium_log_dropped_lines_total` on the ops
  listener for losses. A warning reports the gap when output resumes.
  Shutdown waits at most 250 ms for outstanding lines.

- Server, Matrix and Lens accept and return `x-munarium-request-id` and
  [W3C trace context](../docs/reference/telemetry-profile.md#following-a-request).
  Each service starts a new trace unless `MUNARIUM_TRACE_TRUST_INBOUND=true`.
  The [upgrade guide](docs/guides/server-1.7.md#find-a-request-in-the-audit-trail)
  explains upgrade order and how to interpret caller-supplied IDs.

- Server and Matrix images default to JSON logs. Set `MUNARIUM_LOG_FORMAT=text`
  for text. Check the [common log settings](../docs/reference/telemetry-profile.md#reading-server-and-matrix-logs)
  before upgrading. Logging errors never stop startup. Invalid filters and
  formats warn and use the default. Invalid tenant redaction warns and
  enables hashing. Empty redaction leaves it off.
  JSON lines now carry `request_id`, `tenant_id`, `method` and `path`
  at the top level instead of under `span` when present. Each refused request
  writes one INFO line. To silence it, use `MUNARIUM_LOG=info,munarium_refusals=warn`.

- The optional [`approvals` list](docs/guides/console-proxy-sign-on.md#two-person-approval)
  requires two named console operators for each listed change. Server refuses
  those changes through static and management credentials or shared sign-ins.
  Migration 0124 stores the requests and decisions in PostgreSQL. Restart
  all replicas with the same list. An absent or empty list keeps the current
  behavior.

- `POST /v1/indexes/{shape_ref}/build` accepts `activate=false` to build a
  version without serving it. The new approval name `shape.index.activate`
  requires two people for the activation and refuses the one-call form. Update
  all replicas before using either.

- A cloud workload can exchange a signed identity token of its platform for
  a capability token, in the place of an application key. It is off until an
  operator [configures an issuer and binds a workload](docs/guides/application-credentials.md#sign-in-of-cloud-workloads).
  Migration 0133 adds the tables. An older Server does not start with a
  grant policy file that lists workload issuers.

- Two people can be required to approve who may
  [sign in to the console](docs/guides/console-proxy-sign-on.md#sign-in-settings).
  List `console.sign-in-settings` in `approvals` and approve the settings that
  every replica runs with. New operator rules then wait for approval, and a
  start with settings that let more in is refused. Taking access away never
  waits. Off by default. Migration 0134 adds the tables. An older Server
  refuses an operator file that contains the name.

- Inference and evidence reports take their default end from the PostgreSQL
  clock. A Server clock behind the database no longer hides the newest entries.

- Searching Server logs by user ID no longer works. Use `request_id`
  to find the [audit record](docs/guides/server-1.7.md#find-a-request-in-the-audit-trail),
  which still includes the user ID. Query expansion logs report a count
  instead of the generated terms.

- The Server binary starts through an internal library. Its command line and log targets stay the same.

- **Direct build defaults stay unchanged (D28-22 item 1).** [Spooled direct builds](docs/guides/datastore.md#postgresql-direct-build-preparation)
  still use two sources, 256 MiB of preparation memory and 8 GiB of spool
  space by default. The [roadmap proposal](../docs/roadmap/limits.md#index-builds)
  of eight sources, 1 GiB and 64 GiB stays opt-in to preserve shared resource
  limits on upgrade. Builds wait for memory before claiming work and check
  staging space before extraction. Set the process pool to at least twice
  the preparation budget before upgrading a builder with spooling enabled.

- Operators can set [tenant and application quotas](docs/ops/quotas.md)
  for requests per minute, daily intake and stored bytes on PostgreSQL.
  Migration 0122 enables shared counters and audited changes.
  The console shows use. No quota is set on upgrade.

- Enable [certified answers](docs/guides/certified-answers.md) per collection
  on PostgreSQL. Reviewers can approve a stored answer from the queue, REST
  or gRPC. A matching query or first turn checks current evidence and access,
  marks reuse and spends zero model tokens. Invalidations enter the queue.

- **Upgrade impact.** Migration 0116 builds four indexes and blocks writes to
  the affected tables while it builds them, taking about one second per
  million rows per index on the test machine.

- Runbooks can [attribute statements to collections](docs/guides/multi-collection.md)
  and report proposed conflicts with two verified quotations. A capability
  holder who loses access to a named collection cannot read or close a
  session containing that report until access returns.
- [Collection vocabularies](docs/guides/collection-vocabularies.md) support
  5,000 groups of up to 50 phrases after the fleet upgrade, with up to
  16 MiB of UTF-8 phrase text per collection. PATCH can insert or remove
  groups at a position. While a replica restarts, users can still disable a
  vocabulary or remove whole groups. Questions can read the previous revision
  while a save is in progress. The server indexes phrases with each
  document revision and adds at most 2,400 phrases per question. Vocabulary
  search and governed query replies report when more terms matched.
- PUT and PATCH reject a revision different from the document loaded for the
  edit, including when another writer reaches the requested revision during
  the update.

- Review disputed claims, individual gate findings, vocabulary proposals
  and flagged answers in the [queue](docs/guides/review-queue.md) or over
  REST and gRPC. Assignments and decisions keep a history. Management can
  issue the new `review` scope for flags and proposals. Read the
  [migration and restore notes](docs/ops/backup-restore.md#upgrading-and-restoring-gate-findings)
  before upgrading a large findings table.

- The [runbook planner](docs/guides/console.md#plan-a-frozen-evaluation)
  calculates a call bound and prepares commands for a frozen evaluation.
  [mmctl eval](docs/guides/evaluation-cli.md) shows progress in the terminal
  and can write an offline HTML report that includes expected answers.

## 1.7.1 (unreleased)

- [Original downloads](docs/ops/admission.md#temporary-disk-for-original-downloads)
  share a 128 GiB temporary disk budget per process across REST and gRPC.
  Set `MUNARIUM_DOWNLOAD_DISK_BYTES` to fit the available volume. A download
  that would exceed the budget returns `overloaded` before staging begins.
  The Helm chart mounts a disk-backed `/tmp` for these files in every Server
  pod and sets a budget of
  [16 GiB](deploy/helm/munarium/README.md#temporary-disk) for each. Upgrade
  the chart together with the image.

- [Request limits](docs/api/rest.md#upgrading-request-limits) rise from 2 to
  8 MiB for ordinary JSON, from 1 to 8 MiB decoded for inline seals and
  from 1 to 4 MiB for MCP input. Seal JSON has its own 13,281,964-byte
  ceiling. The working allowance stays at 2 MiB. Explicit settings stay.
- Endpoint and console action [report pages](docs/api/rest.md#report-pages)
  accept up to 1,000 rows instead of 200. Defaults stay at 20 and 50.
  Twelve reports support continuations over REST and named gRPC calls.
  Existing evidence page sizes, MCP replies and grant lifetimes stay unchanged.
  Audit and endpoints still clamp limits to 1 through 1,000. Server 1.8
  will return HTTP 400 for limits outside that range.

- [Issue read grants](docs/guides/application-credentials.md#read-grants-for-a-user-or-a-scheduled-service)
  for signed-in users and scheduled services. Applications can list and
  revoke their own grants. Upgrade all replicas through migration 0121
  before configuring tenant rules. Issued grants expire within 15 minutes
  and require current authority on every use.

- [Register applications](docs/guides/application-credentials.md), rotate expiring
  keys, exchange them for scoped Ed25519 capabilities and revoke credentials on
  every replica. Migration 0109 adds registration, audit and reconciliation rows.
- **Upgrade impact.** Revocation now defaults to on, adding an indexed PostgreSQL
  read per capability use. Only HS256 accepts `MUNARIUM_TOKEN_REVOCATION_CHECK=false`.
  Keep existing HS256 and static credentials through the 1.7.x rollout. Upgrade
  every serving replica before enabling Ed25519 signing.
- Query, answers, vocabulary search and MCP accept questions up to 32,000
  UTF-8 bytes. Query and MCP collection requests accept up to 64 collections.
  [Higher passage and checked-answer limits](docs/api/rest.md#questions-passages-and-citations)
  are opt-in. Spending defaults stay the same. An optional model window
  lets Server omit whole passages and report how many it sent. Session
  clients also expose the affected retrieval stages.
- Session verification now accepts valid sealed-row citations and typed
  assertions, including on models with no declared context window.

- Server validates tokens with `jsonwebtoken` 10.4.0, which refuses a
  wrongly typed `exp` or `nbf`
  ([GHSA-h395-gr6q-cpjc](https://github.com/advisories/GHSA-h395-gr6q-cpjc)).
  It was 9.3.1. Signatures are still made and verified with `ring`. The
  accepted algorithms, issuer, audience, key selection and clock tolerance
  are unchanged.
- **Behavior change:** the console refuses a forwarded ID token whose `nbf`
  is `null`. `exp` remains required. `nbf` remains optional, because
  several identity providers omit it, and must be a number when present.
  [Time claims](docs/guides/console-proxy-sign-on.md#enable-sessions-and-map-operators)
- The error for a refused capability token names the kind of problem, such as
  `bad signature` or `malformed`. It no longer repeats the JSON parser's
  message, which could quote a claim value.

- Runbook versions can [check statement support](docs/guides/statement-support.md)
  after completion. Opt in to return per-sentence matches or withhold a weak,
  unsupported or unchecked answer. The local reranker called 9 of 20
  unsupported statements supported, so the result is no basis for releasing
  an answer or skipping a review.

- New inference attempts and the public `inference-stage-unavailable` detail
  keep two Lens reasons. `service_auth_required` replaces `unauthorized` for
  that code and `inference_unavailable` replaces `status_503`. Neither is
  retried. Historical records keep their original reasons.
- Server honors `Retry-After` on `overloaded` within the attempt limit and
  deadline. Reranking keeps input order when scores differ only by the sign
  of zero.
- Live readiness now requires a ready status and at least one stage. An
  empty 200 yields the new `unverified` state with reason
  `readiness_not_reported`. See [live status and reporting](docs/guides/inference-endpoints.md#live-status-and-reporting).

- Read the capability report with `GET /v1/capabilities` or the gRPC method
  `mmp.v1.ServerApiService/GetCapabilities`. Both require the new
  `capabilities_read` permission, which no existing token has. Migration
  `0106` records installation identity and recovery epoch. Use
  `recovery-epoch` and `MUNARIUM_RECOVERY_WITNESS` to track restores.

- `GET /v1/limits` and `ServerApiService.GetLimits` report request limits,
  `munarium_limit_refusals_total` counts refusals by limit, and refusal
  messages include the size and limit when known.

- Download a retained original by citation pin over REST or streaming gRPC.
  Each request checks access and the full digest, including range reads.
  Migration 0108 records original reads. Checked references include known
  page numbers and identify governed publications.

- Record [answer feedback and vocabulary proposals](docs/api/rest.md#answer-feedback-and-vocabulary-proposals)
  through REST or gRPC, then page through authorized history. With `query`
  alone you see only your own flags. Reading others' flags also requires
  `vocabulary` and clearance for every searched collection. Migration 0107
  adds storage for these records. Include it in tenant retention procedures.

- The `munarium-core` crate has removed the Rust trait `RetrievalBackend`,
  retrieval through REST, gRPC and the SDKs is unchanged, and
  `boundaries.crates` now checks every row of the crate table.

- [Document filters](docs/api/rest.md#document-filters) restrict search and
  session turns by source path prefix or media type. Governed questions also
  accept publication IDs. Responses and turn records include the applied
  filter.
- Check credentials, route permissions and declared lengths before collecting
  uploads. A refused credential or oversized declaration can now take precedence
  over a busy replica. Public login forms accept up to 64 KiB. Large concurrent
  transfers share a [process memory budget](docs/ops/admission.md#memory-for-large-requests-and-replies)
  and return `overloaded` before work starts when a request cannot fit.
  Finished replies count toward the budget and are delivered even above it.

## 1.7.0 (unreleased)

- Code Mode keeps a separate primary connection so ordinary requests cannot
  occupy every connection needed to claim and seal a run. Allow
  [one additional client](docs/ops/clustering.md#pool-math) per Server in the queue.

- Servers behind a transaction pooler can now read direct facts and word
  candidates from a [physical standby](docs/guides/replica-reads.md).
  Server checks both primary addresses before migrating. The scaling page
  shows separate client totals for the primary and the standby and names
  the limits to check on each pooler.

- The policy for MCP tool sets can now limit ledger lineages as well as
  collections. Version 2 of the file lists the sets that may read the facts
  of each lineage through a runbook, a stored session or a trace. Version 1
  files keep their meaning. Upgrade all replicas before using version 2.
  [Rules for ledger lineages](docs/ops/mcp.md#rules-for-ledger-lineages)

- Some requests outside a limit still work in this release, now with an
  `x-munarium-limit-notice` header or gRPC metadata entry. Server 1.8 refuses
  them. `GET /v1/limits` says for each limit what happens outside its range.
  [The full list](docs/api/rest.md#requests-that-server-18-refuses)

- Lists of findings, access tokens, evidence accesses and index build jobs say
  `"truncated": true` when more rows match than they hold. The console and the
  `artifact-damage` commands say it too. The console can activate an index
  version that is older than the newest 50.
  [Lists that end early](docs/api/rest.md#lists-that-end-early)

- [Code Mode](docs/ops/code-mode.md) adds an optional worker for computing
  over a sealed CSV table. The `evidence` tool set and the tenant switch
  start off. Server builds include `compute_evidence` by default. This
  adds the Code Mode controls to the console and validates the four worker
  settings together, even with MCP disabled. Existing tool lists and token
  grants stay unchanged. Custom builds can omit the tool with
  `--no-default-features`.

- Fixed [MCP version negotiation](docs/ops/mcp.md). In 1.6.0, Server
  returned `-32602` when a legacy client proposed a different revision in
  `initialize`. Server now offers `2025-11-25` as the MCP lifecycle requires.
  Clients that accept it can continue with that revision. A missing or
  non-string version still returns `-32602`.

- Typed gRPC services and the Server API bridge now send `RetryInfo` whenever
  REST sends `Retry-After`. Existing status codes and reasons are unchanged.

- In 1.6.0, the full MCP input schema for `ask` used top-level `oneOf`.
  When a client forwards that catalog unchanged, a provider that rejects
  top-level alternatives can refuse the entire request. The schemas for
  `ask`, `usage_report` and `compute_evidence` now use plain objects.
  Field descriptions explain which arguments go together. Server checks
  the combinations before dispatch.

- Collection inference, usage and cost reports now return [large token
  totals](docs/api/rest.md#large-token-totals) as decimal text alongside
  the required integer. The console shows the full total. A database
  failure during MCP admission logs a diagnostic and keeps the same
  general error for the caller.

- Evidence row pages preserve sealed NULL as JSON `null`, empty text as `""`,
  and line breaks inside strings. This applies to the existing REST route,
  gRPC bridge and MCP `get_evidence`. Applications that assume every cell is
  a string should handle `null` when upgrading. Server reuses verified CSV
  tables across page requests. Explicit pages can request up to 10,000 rows,
  with a default of 100. Malformed files return a named error.
  [Evidence row pages](docs/api/rest.md#evidence-row-pages)

- A new tenant-scoped console page, `/admin/mcp/whole-table-reads`, reports
  how often one token was sent every row of a sealed table through MCP
  `get_evidence`, grouped into seven table-size classes. `/admin/mcp` links
  to it and does not wait for its query, which reads the tenant's whole
  retained access history. Each Server process runs one such query at a time
  and stops it after `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS` (15 seconds
  by default), so it cannot use up the shared database connections. The page
  then says that exact totals are unavailable, and
  `munarium_mcp_whole_table_totals_total` counts each outcome.
  A separate count covers allowed row accesses with
  no recorded MCP call, even when the request later failed.
  Additive migration `0105_evidence_read_measurement.sql` adds nullable
  `evidence_access.mcp_invocation_id` and `mcp_invocations.evidence_table_rows`
  columns with no changes to public APIs or SDKs.
  [Whole-table evidence reads](docs/ops/mcp.md#whole-table-evidence-reads)

- Recorded token spend above 9223372036854775807 now counts as an exhausted
  allowance. MCP calls get `mcp-allowance-exhausted` (429) instead of
  `mcp-accounting-unavailable`, and provider budgets get `daily-cap-reached`
  (429) instead of `storage-error`. The budget report and MCP receipts stay
  readable: when a total does not fit its integer field, that field is
  9223372036854775807 and means "at least", and the exact total is text in
  `settled_tokens_exact`, `held_tokens_exact` or
  `outstanding_reserved_tokens_exact`.
  [Large totals](docs/tokenbudgets.md#large-totals)

- **Check your allowances before upgrading.** Server does not start when an
  MCP generation policy has `request_tokens` or `daily_tokens` above
  9223372036854775807, and it refuses a provider configuration with a larger
  `dailyTokens` tier. The error names the setting. A provider configuration that
  is already stored keeps working with 9223372036854775807 as its ceiling.
  Omit a tier for no ceiling.

## 1.6.0

- Console OIDC discovery and key fetches preserve IPv4 and IPv6 DNS
  results for issuers with large address lists, including Entra on
  IPv4-only Docker networks.

- Proxy logout can return to a public **Signed out** page at the console
  origin. A rejected console handle requires deliberate sign-in and is
  cleared even on the login page.

- Proxy console sign-out can end identity-provider SSO with
  `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL`. After sign-out or revocation,
  a refreshed proxy token cannot reopen the session. **Sign in again**
  starts a new OIDC authorization and accepts a backdated ID token
  immediately. Successful re-entry restores ordinary sign-in and expiry
  behavior. `/admin/` serves the console overview, whose sign-in return
  path is `/admin`.
  [Proxy console sign-out](docs/guides/console-proxy-sign-on.md#sign-out-and-revocation)

- The release rehearsal uses the published 1.5.3 image as its upgrade baseline
  and checks migration 0100, the TLS startup default, and the explicit plaintext opt-out.

- Console help links open in a new tab and follow the running Server version’s release tag.

- See the [1.6 upgrade guide](docs/guides/server-1.6.md) for HTTPS
  defaults, settings and database migrations, and the
  [operator console guide](docs/guides/console.md) for the unified console.

- Added a local Playwright tier for the unified console, with desktop and
  phone captures over verified HTTPS and a plaintext opt-out run.

- Overview shows Server, Matrix, and inference status and previews the
  console's Needs attention page. The full list links to checks for TLS,
  identity, jobs, drift, denials, collection indexes, and inference.
  [Console overview](docs/guides/console.md#overview-and-needs-attention)

- Collection reviews can activate a built index with a same-tenant `rw`
  credential and enroll or roll back inference against the reviewed binding
  revision. Capability token issuance supports all seven API scopes and
  shows the claims for review before minting. [Console guide](docs/guides/console.md)

- The Matrix console can probe and introspect sources, queue sync and reconcile
  jobs, run verification and query-document slices, reset document passes,
  acknowledge denials, and make mapping decisions. Results link the Server
  audit record and Matrix journal by request ID.
  [Matrix console actions](docs/guides/console.md#run-a-matrix-action)

- Matrix Author in the Server console seeds, validates and diffs asset YAML,
  exports the draft and its SHA-256 manifest, and supports reviewed applies
  with a decision ID and protection against stale registry state.
  [Matrix author guide](docs/guides/console.md#author-assets)

- The console adds opt-in, one-time bootstrap on PostgreSQL, management-token
  guidance, and operator, role and sign-in kind columns in Console sessions.
  Console HSTS, plaintext banners and public-origin sign-in links follow
  the listener and configured public URL.

- The Server console's Matrix group shows readiness, version compatibility,
  queues and budget totals. Operators can inspect source syncs, document
  skips and denials, and filtered jobs with their refusal reasons.
  [Matrix console guide](docs/guides/console.md#matrix)

- The Matrix console tabs in Server show the filterable journal, verification
  history, mapping promotion gates and jobs, and all seven registry asset kinds.
  Asset versions show applied YAML and a line-by-line diff with three lines of
  context. Legacy drift entries are labelled when Matrix omits the asset kind.

- The operator console's read-only Settings page shows effective Server and
  Matrix configuration, tenant records, and stored and live inference
  settings. Health links to Settings. The page marks plaintext opt-outs
  and shows secret presence and certificate file paths.

- The unified console discovers Matrix capabilities over verified HTTPS and
  compares the current operator with Matrix on the Operators page. Split-role
  deployments can set a separate Matrix control address. Document-source pass
  resets and denial acknowledgements require Matrix `mgmt`. Mapping decisions
  carry the console action ID so they can be found in the Matrix journal.

- The operator console supports opt-in [proxy sign-on](docs/guides/console-proxy-sign-on.md).
  Server verifies the proxy's ID token on each console request and binds a
  revocable session to the mapped operator, tenant and role. Migration 0093
  adds the session identity fields. The console action report includes
  sign-ins, sign-outs and sign-in refusals with a verified tenant.

- The inference console shows tenant endpoints, collection bindings, the
  latest probe, and attempt and latency reports. Management operators can run a
  free live check or review and launch a budgeted conformance probe. The
  console flags endpoints configured for plain HTTP and explains TLS failures.

- The console records token issues, token and console session revocations,
  and run step approvals, including tenant-scoped refusals. View the records
  in the console or through the management report on REST and gRPC. Token
  issuance records the operator subject when the console has resolved one.

- Management callers can check live inference readiness and model discovery
  without spending inference budget, and report tenant-scoped attempts,
  fallbacks and measured latency. Migration 0096 adds nullable attempt latency.

- Update `serde_json` to 1.0.157 and fix literal JSON decoding from
  `serde_json::Value` via `from_value`. With `preserve_order` enabled, literal
  object keys now follow the input order.
- **Breaking deployment change: HTTPS by default.** The REST listener (API,
  `/mcp`, `/docs`, the console) and the direct gRPC listener serve TLS from
  `MUNARIUM_TLS_CERT_FILE` and `MUNARIUM_TLS_KEY_FILE`. With neither set and
  no opt-out, Server exits with status 2 and binds nothing.
  `MUNARIUM_TLS=disabled` is the explicit plaintext opt-out and logs a
  warning. A TLS port never answers or redirects plain HTTP. The ops listener
  (9090) and the platform profile's mutual TLS are unchanged.
- Server refuses a TLS key that other users can read (Unix): a key owned by
  any user but root must be `0600` or stricter, a root-owned key `0640`.
- One-shot subcommands (`console-fleet`, `artifact-damage`,
  `platform-enroll`) bind no listener and need no certificate or opt-out.
- `munarium-server tls-init` generates a CA certificate and an ECDSA P-256
  certificate and key for each of Server, Matrix and Lens. It never writes the
  CA key, never overwrites a file, and writes the set atomically: a failed
  run leaves nothing behind. `--keep-existing` succeeds without writing only
  when the existing set is complete, matches, chains to `ca.crt` and is
  within its validity period.
- `MUNARIUM_CONSOLE_PUBLIC_URL` states the console's browser origin. With a
  TLS listener or an `https://` public URL every console cookie, the default
  v1.4 login's `__munarium_admin` included, is always `Secure` with the
  `__Host-` name and `Path=/`; `MUNARIUM_CONSOLE_COOKIE_SECURE` now applies to
  every login and decides only on a plaintext path. Operators sign in again
  once.
- `mmctl` defaults to `https://localhost:8080` and trusts extra roots from
  `MUNARIUMCTL_CA_BUNDLE_FILE`, for Server and for `mmctl matrix`.
- The Helm chart mounts a certificate Secret, probes over HTTPS, and has the
  gateway verify Server's certificate; `tls.enabled: false` is the opt-out,
  and an `http://` `tls.publicUrl` with TLS fails the render. The Gateway's
  listener serves HTTPS on 443 with the `gateway.tls.secretName` Secret;
  `gateway.tls.enabled: false` is its explicit opt-out (HTTP on 80).
- The dev Compose stack generates a set with a one-shot `tls-init` service.
  Each container mounts only its own files; Envoy serves TLS on :8443 and
  never holds Server's key. Remove an older dev set with `docker compose
  down -v`, because the set now includes Envoy's certificate.
- The endpoints report (`GET /v1/reports/endpoints` and the console's
  Endpoints page) groups REST calls by route template, so requests to
  different ids are one row. Migration 0095 adds the nullable
  `interactions.route_template` column; the audit trail's `method` still
  records the literal request line. Calls recorded before the upgrade, gRPC
  calls and MCP calls are grouped by `method`, as before.
- The console's Usage page names the unit of every count, and the Endpoints
  page says when a window has no requests.
- The Health page's concurrency caption wraps inside its tile, and an empty
  build queue shows "none pending" as caption text instead of a value.
- Repository: `AGENTS.md` is now the only agent instruction file and points to
  the AI documentation in `docs/ai/`. `CLAUDE.md` is removed, and the hygiene
  and gate-equivalence checks reject it if it returns.
- Outbound calls to Matrix and to `openai-compatible` inference endpoints
  require HTTPS by default (`MUNARIUM_OUTBOUND_TLS=required`). An `http://`
  `MUNARIUM_MATRIX_BASE_URL` stops startup, `POST /v1/providers` refuses an
  `http://` inference endpoint, and a stored one is refused before any
  connection. `MUNARIUM_OUTBOUND_TLS=optional` is the explicit opt-out.
  `MUNARIUM_CA_BUNDLE_FILE` adds trust anchors to the built-in public roots.
  TLS failures are reported with a fixed reason (certificate not trusted,
  name mismatch, expired, not yet valid, handshake failed, plaintext
  refused). **Breaking for deployments that call Matrix or an inference
  endpoint over plain HTTP:** set the opt-out or move the peer to HTTPS.
  Outbound clients no longer follow redirects: Matrix, inference, Ollama,
  OpenAI, OpenRouter and Anthropic calls treat a redirect answer as a
  failed call instead of carrying credentials to the new address. Point
  the configured endpoint at its final address.
- Add the console page-test harness: every console page is rendered in
  each listed state against loopback Matrix and inference stubs, and
  checked for scripts, labels, CSRF fields, styles, state markers, secret
  markers, stacked-table labels, served links, `view` forms and the
  plaintext banner. A navigation page without cases fails. Test-only.
- Console page fixes (1.6.0 unit S-04). The collections list has six
  columns: collection, status, active index, documents, last source bound
  and inference; the other facts are on each collection's page. Recent bulk
  uploads count files stored and files skipped as already held separately.
  The audit trail's request id wraps inside its card. The providers and
  tiered-storage legends no longer split around inline code or emphasis.
  An empty build jobs list explains that runbook `buildIndex` steps build
  in-process, and links recent runs. The runbook page's API line shows `@`
  rather than `%40`.
- A recorded session turn keeps the collections it skipped and the reason for
  each. `GET /v1/sessions/{id}` returns them as `skipped` on each turn, and
  `SessionService.GetSession` as `skipped_json`; both are absent or empty on
  turns recorded earlier. The console's session page shows them. Additive
  migration `0097_session_turn_skipped.sql` adds the nullable column.
- The operator console's navigation has the eight 1.6.0 groups: `matrix` and
  `inference` are new, providers move to `inference`, and `platform` gains
  settings. Pages that later 1.6.0 changes implement (needs attention, the
  Matrix pages after status, console
  actions, operators and settings) are already routed and show "not yet
  available". Every existing console URL still serves.

## 1.5.3 — 2026-12-07

- Rebuilding a prefix- or media-bound collection skips denied sources and
  records each exclusion on the new index version. Search resumes after
  cutover with permitted content only. Affected historical versions, direct
  reads and explicit bindings still return `source-denied`.
  [Upgrade notes](docs/guides/server-1.5.md#server-153)
- Datastore backfill reports denied historical versions as
  `retention-unavailable` and continues with the current version.
- Semantic indexing skips denied chunks.
- Migration 0092 is additive.

Matrix 1.5.3 replaces declaration-order selection for interactive Mode B with
a refusal when two or more permitted authorization classes tie at the highest
access level. Use [Matrix 1.5.3](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/CHANGELOG.md#153--released-2026-12-07)
with Server 1.5.3.

## 1.5.2 — 2026-12-06

The image and client packages are published. See the
[publication record](CONTAINER.md#last-published-image-152) for the signed
image digest and qualification evidence.

- Add a [Lens guide](docs/guides/lens.md) for semantic search, deployment and enrollment.
- Support semantic embedding dimensions from 64 through 4,096, including
  768-dimension gte endpoints. Existing 1,024-dimension indexes keep their
  storage and identities. Add migration `0091_semantic_dimensions.sql` for
  other dimensions. Switching dimensions requires a new index version.
- The wire API is unchanged. Rollback across the additive migration requires
  restoring a pre-upgrade backup.

## 1.5.1 — 2026-12-06

This maintenance release is the first Server image published from this
repository's signed workflow. Its cosign certificate identity is
`https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main`.
The source release dates to 2026-12-05; the image was published on 2026-12-06 UTC. See the
[publication record](CONTAINER.md#previous-image-151) for the
digest and qualification evidence.

- Native AMD64 and ARM64 image certification passed, followed by approved
  candidate publication, verification and promotion.
- The 1.5.1 upgrade rehearsal used the immutable 1.5.0 digest as its baseline;
  the 1.5.0 image and signing record remain unchanged.
- No Server API changes are included in this maintenance release.

## 1.5.0 — 2026-12-05

### Breaking changes

- Server MCP now offers six tools. `list` selects collections or runbooks,
  `search` replaces `search_collection`, `ask` combines stateless questions,
  session creation and turns, and `get_evidence` also pages evidence rows.
  Opening a runbook session through `ask` now requires
  `MUNARIUM_MCP_PAID_TOOLS=enabled`, even with `complete: false`. The former
  `open_session` tool could run with paid tools disabled.
  Publication authorization uses native REST. Recover outstanding operations
  using the old catalog before upgrading, then refresh client tool definitions.
  [MCP migration guide](docs/ops/mcp.md#migrate-mcp-callers-to-15)

### Other changes

- Add opt-in inference for enrolled collections through an `openai-compatible`
  endpoint. `MUNARIUM_INFERENCE` defaults to `disabled`; probes, binding,
  enrollment and rollback have dedicated routes. See [inference endpoints](docs/guides/inference-endpoints.md).
  The reference endpoint, [Munarium Lens](https://github.com/iokaio/munarium-lens), is coming in its own
  repository; it is not yet released and not required for this release.
- Add opt-in MCP over `POST /mcp`, with scoped capabilities, durable admission,
  budget controls and recovery. Add build-job progress, events and per-version
  reads, cooperative cancellation, fair claiming and fenced publication.
- Add optional retrieval execution and partial-coverage disclosure, typed retry
  guidance and stable build-job failure codes. See the [REST reference](docs/api/rest.md)
  and [error registry](docs/api/errors.md).
- Align the Matrix consumer publisher and CI checkout with Matrix 1.5.0 at
  `67074b7692ed0e80553aba2c735a378932966a95`; the audited contract extraction
  remains at `2203173`. Matrix is published separately and its former submodule
  has been removed. See [Matrix pin receipts](docs/design/matrix-switch-receipts.md).
- PowerShell validation entry scripts restart in a fresh `pwsh -NoProfile -File`
  process when invoked from a session, forwarding parameters and exit status.
  CI uses cargo-deny 0.22.3. See [validation](docs/guides/validation.md).

- Build with Rust 1.100.1, pinned in `rust-toolchain.toml` and in the Dockerfile
  builder (`rust:1.100.1-alpine`, by digest), so local builds, CI and the image
  use the same compiler. The pin was 1.98.0.
- Update `ed25519-dalek` to 3.0.0 and `curve25519-dalek` to 5.1.0 for
  RUSTSEC-2026-0620, `url` to 2.5.9 for RUSTSEC-2026-0592, and the yanked
  `pin-project-lite` 0.2.17 to 0.2.19. Ed25519 key and signature encodings are
  unchanged, and the existing signing and verification tests pass unmodified.
- The additive-migration gate now accepts `DROP CONSTRAINT` when the same
  migration adds a constraint to the same table, which is how PostgreSQL widens
  a CHECK constraint. Dropped tables, columns and unreplaced constraints are
  still rejected.
- Extend opt-in PostgreSQL build metrics to direct and semantic builds, with
  extraction-cache outcomes, spool and artifact phases, and embedding endpoint time.

- Add the opt-in `reuse@1` index recipe. It binds effective chunker settings,
  including `max_chars`, across build paths and reuses complete extraction
  results within a PostgreSQL tenant and collection. PostgreSQL original
  cleanup also deletes linked extraction cache entries.

- Add the opt-in `exact@1` chunker for format-specific paragraph, line,
  spreadsheet cell and PDF page locators in search-hit metadata. Migration
  0089 records per-version source outcomes for report-only verification.
  Set `MUNARIUM_PDF_EXTRACTION=isolated` to enable workbook extraction on
  64-bit Linux.
  The worker checks grids, records and expanded values before parsing.
  Build jobs preserve committed results when coverage cannot be read.
  See the [citation locator guide](docs/reference/citation-locators.md).
- Add an opt-in P13 ledger diagnostic for disputed claims, corrections, pinned
  source replay and revoked access. It records native checks and five mandatory
  negative controls alongside the scripted answer and citation results.
- Add opt-in, ordered preparation for queued PostgreSQL direct builds. The
  builder verifies fetched source hashes, stages chunks in a quota-limited
  attempt spool, and commits under the existing job fence. See the
  [Datastore guide](docs/guides/datastore.md#postgresql-direct-build-preparation).
- Add opt-in, bounded Datastore sealing for queued direct builds with the
  preparation spool and exact vectors. Records and vectors stream into
  attempt-owned staging, and component checksums are verified during upload.
  See the [Datastore guide](docs/guides/datastore.md#bounded-datastore-direct-build-sealing).
- Deduplicate exact passage inputs within each semantic build request, fill
  every matching chunk, and split serial requests at the configured JSON byte
  limit. Budget accounting follows the inputs sent to the endpoint.
- Add opt-in PostgreSQL collection and shape build metrics for exclusive
  phase timings, source outcomes and complete-build chunk goodput.
- Freeze the opt-in isolated PDF profile at 30 CPU seconds and 60 seconds
  elapsed. Deferred extraction under the `fail` policy has a typed problem
  and job code.
- Replay pinned and restored PostgreSQL hash reads with exact vector search
  and deterministic tie-breaking. The I3 runner keeps the embedding-only
  qualification and rollback replay measurements independently.
- Share one MCP generation policy across Helm serving and builder pods.
  Replica heartbeats carry its digest (migration 0088) and MCP generation
  pauses during digest disagreement. Token reservations use a per-model
  estimate. Observed excess is recorded, charged and counted.
- Publish Server/mmctl 1.5.0 for Linux AMD64 and ARM64 and update installation
  defaults. SDK packages 1.5.0, with target range 1.5/1.4, are published
  separately. Matrix is maintained independently.
- Add migrations 0043–0047, 0050, 0060, 0070 and 0080–0090 (build
  publication fencing and job records, console sessions, artifact damage, MCP
  endpoint, inference stages and placement, replica heartbeats, source outcomes
  and extraction reuse). A v1.4.0 binary does not start
  against a database that carries them: take a backup before upgrading and
  roll back by restoring it. Data written after the upgrade is lost on
  rollback. See the [1.5 upgrade and rollback guide](docs/guides/server-1.5.md).
- Add replica heartbeats and a fleet-wide console login mode (additive
  migration 0087). `GET /v1/reports/scale` and the console Health page show
  live replicas against `MUNARIUM_REPLICA_COUNT` and warn when more are live.
  `munarium-server console-fleet enable` switches console sessions on for the
  whole fleet, refused while a live replica cannot serve them or the live
  count differs from the expected one; `disable` returns to the v1.4 login
  and increments an epoch that ends every earlier session handle.
  `MUNARIUM_CONSOLE_SESSIONS=enabled` alone no longer starts sessions. See
  [console sessions](docs/design/console-sessions.md#cutover).
- Remove the Windows Job Object binding from isolated PDF extraction, so
  `munarium-extract` forbids `unsafe` code. Production runs on Linux, where
  the child's memory and CPU limits come from `setrlimit` (`os=rlimit`).
  Windows builds are for development and testing only: they apply no OS limit
  and their extractor identity records `os=none` instead of `os=job`.
- Mark the isolated PDF child non-dumpable on Linux before it reads a
  document. `RLIMIT_CORE=0` does not stop a host whose `core_pattern` pipes
  dumps to a handler (systemd-coredump, apport, a crash collector), and a
  child that reaches its memory limit aborts, so its address space reached
  that handler. Extracted text and the extractor identity are unchanged.
  Linux measurements of the provisional limits on public documents, with
  proposed production limits for review, are in
  [the B4 record](docs/design/pdf-isolation-measurements.md#linux-measurements-20-november-2026).

## 1.4.0 — 2026-10-09

- Support explicit `claude-haiku-5-5` requests by omitting temperature, including
  query expansion and structured completion. Legacy sampling and built-in tier
  defaults remain unchanged; select Haiku with `spec.models.fast` explicitly.
- Add opt-in OpenRouter reasoning controls for exact model IDs, preserving
  downstream routing restrictions and output ceilings. Omission keeps defaults.
- Normalize echoed model-only repair envelopes before checking narrative answers
  for ordinary and streamed session turns. Verification metadata from the model
  remains untrusted; citation, quotation, usage and bounded-retry checks remain.
- Add opt-in platform authority, enrolled governance attestations, bootstrap
  retirement, direct REST/gRPC mTLS and independent checkpoint fencing (#75).
- Add protected decision/replay custody and governed Stage 2 action archives,
  lifecycle records, exact acknowledgements and bounded recovery permits (#75–76).
- Add a Server activation participant that independently checks Council, Gate
  and Registry evidence and commits its receipt, transition archive and audit
  event atomically. Activation does not enable execution (#77).
- Add migrations 0041–0042. Unenrolled deployments retain legacy defaults;
  platform mode supports one Server replica and remains experimental. Proposed
  contracts are not human acceptance or production/effect/restore qualification.
- Publish Server/mmctl 1.4.0 for Linux AMD64 and ARM64 and update installation
  defaults. SDK source versions are 1.4.0 with target range 1.4/1.3; SDK package
  publication remains separate. Matrix is maintained independently.

See [release, testing and deployment guidance](docs/guides/server-1.4.md)
for the complete source range, upgrade requirements and qualification gaps.

## 1.3.0 — 2026-09-26

Published for Linux AMD64 and ARM64. See the [container record](CONTAINER.md#versions-and-verification)
for exact image/source identities, signature verification and qualification scope.
The [1.3 release guide](docs/guides/server-1.3.md) reviews changes since the 1.2.1
image and records upgrade requirements and the build/release checklist.

### Breaking and upgrade changes

- **Source change for Rust embedders:** `munarium_datastore::Error` is now
  `#[non_exhaustive]`; a `match` on it outside the crate needs a wildcard arm. The
  crate is marked `publish = false`.
- **Operator-visible:** an occupied REST or gRPC port, or a shutdown-signal handler
  that cannot install, now ends startup with one `startup error:` line and exit
  status 1 instead of a panic with exit status 101. Configuration errors keep exit
  status 2.

**Upgrade:** migrations 0035–0040 follow the 1.2.1 schema. Back up the database,
sources and artifacts; drain and upgrade every relevant process before activating
new policies. A legacy image rollback needs the matching pre-upgrade database and
reconciliation of authoritative recovery/retention records. It is not sufficient
to restore a backup after new irreversible effects and serve it immediately.
See [upgrade and rollback](docs/guides/server-1.3.md#database-and-configuration-upgrade).
MMP stays major 1 and REST paths retain `/v1` and `/v1.2`. Matrix remains
unchanged. Server SDK source packages move to unreleased 1.3.0; image and
package publication remain separate release actions.

- **Upgrade action:** upgrade all writers before adopting a profile, transition
  existing memory versions explicitly, review assessments, and rebuild affected
  collections (or all collections in a small deployment). Re-extraction, publication
  pins and fresh sessions may also need updating. Follow the
  [governance-policy upgrade guide](docs/ops/governance-policy-upgrade.md), including
  rollback and retention steps. Installing the migration alone does not adopt
  exact semantics or rebuild existing collections.

### Highlights

- Preserve token reservation origins and usage certainty; reconcile late evidence
  with append-only adjustments and retain the original accounting day.
- Add opt-in config-wide `dailyTotalTokens` admission for every physical completion
  and embedding attempt, including retries. Managed provider diagnostics require
  management authority and capped tenant configs; free diagnostics expose only
  explicit safe credential aliases and bounded outcomes.
- Add per-model Claude effort/thinking controls without increasing output ceilings.
  Retry session token exhaustion at most once with the larger ceiling; empty text
  alone no longer triggers that retry. Reject incomplete final answers and preserve
  accounting. Revise bundled evidence prompts with runbook version increments.
- Add optional PostgreSQL monetary accounting with immutable tariffs, per-attempt
  liability and observations, and reports that retain unknown/partial coverage.
  This does not provide prices, an entire provider bill or a monetary admission cap.
- Commit runbook checkpoints and transitions atomically, retain Matrix execution
  receipts, and supervise critical runtime tasks through readiness.
- Add opt-in `guarded-v1` PostgreSQL command claims: ambiguous outcomes remain
  unresolved and cannot be automatically executed again. Activation is one-way;
  the protocol does not guarantee exactly-once remote effects.
- Add stable-path source denial, holds, and durable retryable PostgreSQL original
  cleanup. Derived artifacts and external copies remain separately retained.
- Preserve exact wire integers and reject unknown enum values, qualify JSON
  persistence/feature combinations and Linux datastore permissions, and expose
  sparse retrieval candidate work with deterministic baseline fixtures.
- Add immutable evaluation inputs/results and truthful validation receipts.
  Share portable local/CI gates while retaining automatic hosted coverage.
- Add immutable governance profiles for memory versions, opt-in exact string
  comparison, explicit existing-history transitions and retained assessments.
  Governed claim evaluations commit with their findings; original decisions remain
  unchanged. PostgreSQL migration 0036 retains legacy defaults and rejects old
  writers on governed versions.

### Details

- Fail a `verifyDataViews` step when Matrix answers 200 with a body that is not a
  verify response (not JSON, or no integer `failed`). Such a body previously read as
  zero failed questions and marked the data view verified.
- Report crafted datastore artifacts as integrity errors instead of panicking: a
  lexical archive entry whose declared length overflows its offset, and a DiskANN
  header that declares an impossible vector count. DiskANN now sizes its vectors
  from the bytes present rather than the header.
- Keep serving after a panic elsewhere poisons a metrics, readiness, cache, shape
  registry or token-cache lock; the in-memory source store and provider rate budget
  refuse with a storage error instead. Rate-budget arithmetic no longer overflows,
  so an enormous token estimate can no longer pass under a tpm limit in release builds.
- Return a storage error instead of storing or returning `null`/`{}` when a turn,
  draft validation or runbook value fails to serialize. A turn whose result cannot be
  rendered ends its stream with an `error` event, not `done` with `{}`.
- Deny `unwrap`, `expect`, `panic!`, `unreachable!`, `todo!` and `unimplemented!` in
  production code across the workspace, with two reasoned exemptions. See
  [panic boundaries](docs/panic-boundaries.md).
- Support `munarium-datastore` as an embedded Rust library, consumed as pinned source:
  a declared public surface under semantic versioning, minimum supported Rust 1.92
  (`rust-version`, measured in four feature sets), and an isolated consumer that CI
  builds outside the Server workspace. Every other crate remains internal. See
  [embedded library support](docs/embedded-support.md).
- A datastore build without the `lexical-tantivy` feature now compiles without warnings;
  as before, it refuses to seal or open artifacts, which a new test pins.

## 1.2.1

- Update rustls to 0.23.45 and refresh dependency notices for the patched build.
- Add collection-scoped query orchestration, retained publication governance,
  and original-file authorization over REST and native gRPC. Query callers send
  their question and collection scope; Server selects governing versions,
  applies vocabulary, retrieves passages and composes the narrative.
- Add append-only migration 0034 and revision-checked publication snapshots.
  Withdrawals do not revive superseded originals; a governance change during
  completion rejects the in-flight answer. Applications keep serving file bytes.
- Publish model routes and budgets by exact access clearance, and apply the
  collection's model/processing policy to vocabulary generation. Only activated
  indexes may be registered as published sources.
- Preserve explanatory answers and verified citations for insufficient and
  review results. Request provider-native structured output for answer and
  vocabulary protocols while retaining ordinary completion behavior.
- Keep per-index BM25 statistics separate during cross-file ranking, without
  letting index names or task completion order starve later files of context.
- Support explicit OpenRouter downstream routing through ProviderConfig.
- Give the answer model request-local passage IDs and map checked citations back
  to the caller's original IDs. Keep source paths, hashes and opaque caller IDs
  out of the model's citation namespace. Unknown IDs and altered quotes fail closed.
- Clarify generic answer instructions for keyword topics and partially supported
  requests without adding domain-specific aliases or inferred facts.
- Extend REST/gRPC regressions for forged provenance, access levels, collection
  scopes, user/tenant isolation, expired tokens and invalid model citations.
- Derive the generated client API inventory's version from OpenAPI.
- Align all four Server SDK target constants with 1.2.1 and check them against
  the compatibility record. Live conformance uses those checked constants.

Published from merged commit `c638a8e56fff45cef358ff2f4a5b5ba57957ba59`.
See the [container qualification record](CONTAINER.md#versions-and-verification)
for exact image identities, verification and database-restore rollback requirements.

## 1.2.0

- Add the complete `ServerApiService`: every documented REST operation has a
  named native RPC, including streaming turns and formerly REST-only management
  operations. All four Server SDKs expose the complete surface, generated from
  the same contract and checked for drift. Both transports use the same handlers.
- Add REST `/v1.2` APIs for collection vocabularies, configurable default-on sampled
  generation, explicit refresh, revision-checked editing and enable/disable controls.
  Apply vocabulary expansion in scoped search and session retrieval.
- Add checked narrative answers with server-resolved source references. Applications
  retain and serve original files; source IDs and hashes are not download grants.
- Carry pinned extraction locations through PostgreSQL and Datastore, distinguishing
  PDF pages from DOCX paragraphs and declaring UTF-8 versus Unicode-scalar offsets.
- Preserve the indexed source hash in Datastore after later source changes. Legacy
  artifacts resolve hashes from their pinned chunk rows, never the current source.
- Add migrations 0032/0033 and make Cargo rebuild its embedded migrator when the
  migrations directory changes. Existing indexes remain immutable.

See [configuration, API and upgrade details](docs/guides/collection-vocabularies.md).
The new APIs are available over REST and `ServerApiService` gRPC. Automatic
generation is on by default, including after
upgrade; configure it before loading credentials if existing collection policies
need review. New location metadata requires a new index build.
## 1.1.1

- Apply an allowed session-turn model override to both model-based query
  expansion and answer generation. Previously, expansion always used its
  runbook default, even when the caller selected another provider or tier.
- Reject invalid or disallowed overrides before query expansion can call a
  provider, including when expansion is optional.

Without an override, each task retains its configured model. Retrieval-only
turns still reject nonempty model overrides. Selecting a higher tier now also
applies that tier to query expansion and can increase its cost and latency.
No wire-contract or database migration is required. Rollback to 1.1.0 restores
the previous routing behavior without changing stored data or configuration.

## 1.1.0

- Add the `ollama` provider with native chat completion, batched embeddings and
  named model-health checks over REST and gRPC. Local configurations require an
  explicit endpoint and may omit credentials; authenticated proxies use the
  existing environment/file secret references.
- Support named Ollama configs and explicit family selection with configured
  model tiers. Automatic cloud-provider priority remains unchanged.
- Preserve token budgets, invocation provenance and truncation handling; include
  provider family in embedding-cache identity. Validate Ollama response shapes
  and reject unsupported tool requests and oversized embedding inputs.
- Add a pinned Docker Desktop evaluation stack, model digest checks and live
  REST/gRPC acceptance covering embeddings, retrieval and grounded completion.

The MMP wire major remains 1; no database migration is required. Upgrade from
1.0.0 with the existing PostgreSQL volume and configuration. Existing cloud
providers retain their credential requirements. Ollama weights live in its own
volume and are not distributed with the Munarium image.

Rollback to 1.0 requires moving Ollama-dependent runbooks to a provider that 1.0
supports. Existing ledger data and cloud configurations remain compatible.

Ollama completion is non-streaming with thinking disabled. Index builds continue
to use the existing local embedder; provider-backed index embeddings and tool
execution are not included. The prior release's other accepted limitations remain.

## 1.0.0

The first public release.

**What 1.0 commits to.** The MMP wire contract under the N/N−1 policy, the
`MUNARIUM_*` configuration contract, and additive-only database migrations,
all under semantic versioning. It does not claim every planned capability is
finished. The list below is that gap, stated rather than implied.

### Accepted limitations

- **Direct gRPC TLS is not implemented.** The listener serves plaintext;
  earlier documentation incorrectly advertised `MUNARIUM_GRPC_TLS_CERT/KEY`.
  Terminate TLS at an external proxy. The Helm gateway's default listener is
  HTTP on port 80 and also needs explicit TLS configuration for remote use.

- **PostgreSQL hardening is unfinished.** Slice resolution is not yet pushed
  into SQL. Correction to the original build guidance: queries are runtime-checked
  strings, so compilation needs neither a database nor a sqlx offline cache.
  PostgreSQL integration/conformance tests provide query validation.
- **The AKS Terraform example has never been applied end to end.** It passes
  `terraform fmt -check`, `terraform init -backend=false` and
  `terraform validate` in CI, and the Helm chart has been installed and probed
  on kind. Neither is a claim that a full apply, or a restore drill, has been
  exercised. Backup drills remain.
- **gRPC parity for the platform surface is a follow-up.** The uid contract,
  capability tokens, compartmentalized collections, runbook applications,
  sessions, ingestion and reports are complete over REST. `session.proto` has
  no server-streaming `Turn`, so a gRPC client gets the unary turn and nothing
  in between.
- **No native OpenTelemetry export, and no Grafana dashboard bundle.** The
  Prometheus surface, the structured logs and the interaction records are all
  present and an external platform can integrate them today; OTLP would be an
  adapter over that, not a prerequisite. See `docs/observability.md`.
- **Local OCR does not cover every PDF encoding.** JBIG2- and CCITT-encoded
  pages have no pure-Rust decoder and extract as `empty`. Those encodings are
  common in older court filings. The Azure Document Intelligence escalation
  (`munarium-docintel-az`, off by default) is what handles them; it bills per
  page and sends documents outside the cluster.
- **The Helm chart requires an explicit image repository.** Its default is
  empty, so rendering fails until `image.repository` is supplied. Use
  `iokaio/munarium` for the public Server image or your own source build.
- **Releases are cut outside this repository.** Everything needed to *operate*
  Munarium without Ioka is here — deployment runbooks, clustering, backup and
  restore, troubleshooting, the conformance suites. The publishing workflow
  is not public. This does not prevent checking an image using published
  release-specific Cosign instructions; see the container publication record
  above for which releases have those instructions.

### Known-gaps ledger

`docs/guides/dev-guide.md` §13 carries the working ledger of what is folklore,
missing or half-built, kept current rather than aspirational. It is more
detailed than this file and is the right place to look before filing an issue.
