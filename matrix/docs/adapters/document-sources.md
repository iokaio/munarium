# Document sources

A Matrix `DocumentSource` reads file bytes and preserves the source item ID,
relative path, version and known read grants. The worker validates the listed
scope, selects the export media type when supplied, and checks that the fetched
bytes match the listed version.
Binary documents go through Munarium Server's bulk ingest API.

## Connector coverage

Each connector declares its change detection, ACL coverage, native export and
version pinning. Matrix requires version pinning to sync. A connector that can
enumerate a complete scope may detect omissions by comparing complete sets.
An interrupted or partial enumeration provides no deletion evidence. A
connector with snapshot or watermark reads and no authoritative set comparison
must declare no deletion detection.

| Asset connector | Store | Change detection | Read ACLs | Native export | Version pinning | Stable rename identity | Registered in 1.5 | Local validation | Live validation |
|---|---|---|---|---|---|---|---|---|---|
| `sharepoint` | [SharePoint Online](msgraph.md) | Graph delta with deletes and worker-managed baseline and resync | Best effort, unbounded lag | No | Yes | Yes | No | Foundation conformance against a Graph HTTP fake | To be validated |
| `onedrive` | [OneDrive](msgraph.md) | Graph delta with deletes and worker-managed baseline and resync | Best effort, unbounded lag | No | Yes | Yes | No | Foundation conformance against a Graph HTTP fake | To be validated |
| `gdrive` | [Google Drive](gdrive.md) | Drive changes feed and worker-managed baseline enumeration | Per-item grants, including shared-drive inheritance | Docs, Sheets and Slides to Office | Binary revision and checksum. Native version checked before and after export | Yes | No | Drive HTTP fake and foundation conformance | To be validated |
| `box` | [Box](box.md) | Full enumeration with advisory user events and confirmed trash events | Visible direct and in-scope inherited grants | No | Box version ID and SHA-1 | Yes | No | Box HTTP fake and foundation conformance | To be validated |
| `dropbox` | [Dropbox](dropbox.md) | Cursor feed with stable-ID file deletes and re-baselines for folder tombstones | Visible per-item and inherited grants, distinct link audiences | Advertised DOCX, XLSX, PPTX, PDF | Download and export revision checks | Yes | Yes | Dropbox HTTP fake and foundation conformance | To be validated |
| `confluence` | [Confluence Cloud](confluence.md) | Full enumeration with worker reconciliation and incremental CQL | Inherited user and group grants, limited visibility | Markdown | Yes | Yes | Yes | Confluence HTTP fake, foundation conformance and PostgreSQL OAuth store tests | To be validated |
| `azblob` | [Azure Blob Storage](document-object-stores.md) | Full prefix enumeration | None | No | ETag (`If-Match`) | No | Yes | Azure Blob HTTP fake, foundation conformance and Azurite | To be validated |
| `s3` | [Amazon S3](document-object-stores.md) | Full prefix enumeration | None | No | ETag (`If-Match`) | No | Yes | S3 HTTP fake, foundation conformance and MinIO | To be validated |
| `gcs` | [Google Cloud Storage](document-object-stores.md) | Full prefix enumeration | None | No | Object generation | No | Yes | GCS HTTP fake, foundation conformance and fake-gcs-server fetch and listing refusal | To be validated |
| `folder` | [Local or mounted folder](local-folder.md) | Full enumeration | None | No | SHA-256 content check | No | Yes | PostgreSQL worker and read-only Docker example against a local Server | Cloud-sync mounts not yet qualified |

## Registration in 1.5

[`DocumentConnectorRegistry::builtins()`](../../src/munarium-matrix-server/src/document_sources.rs)
registers `dropbox`, `confluence`, `azblob`, `s3`, `gcs` and `folder`.

`box`, `gdrive`, `sharepoint` and `onedrive` ship as libraries. The stock
service returns `adapter_not_available` for their syncs. Registration awaits
live validation with dedicated test tenants.

Core accepts the asset grammar for all ten connectors. Each connector's
documentation specifies vendor calls, permission scopes and tested coverage.

## Connector test requirements

Connector crates enable the `munarium-matrix-docsource/testkit` feature in
dev-dependencies. A fixture implements `ConnectorFixture` with vendor-shaped
HTTP responses, then runs `assert_conformance` against the real connector.
The harness checks cursor recovery, version integrity, scope and access
changes. Fixture assertions also check the outbound requests against the
vendor documentation.

Pagination reads at least three pages from the same connector instance in
one sync run. The run retains its enumeration state across page boundaries.
MidPageFailure covers restarting with a new connector instance from the
last serialized cursor after a page fails.

The mandatory Rename scenario follows
`DocumentSource::stable_identity_across_renames()`. The default is `true` and
requires `DocChange::Moved` with the original item ID. Key-based connectors
return `false`. Their scenario must show `Delete` for the old key followed by
`Upsert` for the new key in the same scope, with identical fetched bytes and
no `Moved`. A fresh, completed enumeration can establish the old key's
removal by omitting it from the observed set.

## Full enumeration and cursor state

Connectors that declare `ChangeDetection::FullEnumeration` or
`ChangeDetection::FeedWithDeletions` can use `DocumentSource::list_page` for
worker-managed enumeration. The default implementation wraps `list_changes`
in a `DocumentListing` with no enumeration metadata. Feed pages outside a pass
can carry explicit `Delete` events. Pass pages cannot carry `Delete` events.

A feed connector can enumerate to establish its initial baseline or rebuild it
after the vendor expires a saved feed position. On intermediate pages, return a
cursor that resumes the traversal. When the pass completes, return the vendor
feed position that follows the traversal as `ChangePage::next_cursor`. Matrix
commits that position with the completed pass and supplies it on the next read.
The connector must establish an authoritative enumeration and a feed position
that covers changes after it, according to the vendor's API.

Set `DocumentListing::enumeration` to an `EnumerationPass` on every page of a
traversal. Use the same pass ID, from 1 to 256 UTF-8 bytes, and independently
verified scope ID on each page. Set `first` only on the opening page and
`complete` only after traversing the entire scope. A completed page sets
`ChangePage::more` to false. Matrix compares the items observed in all committed
pages of that pass against the items it already knows for the same tenant,
source asset version and scope. Omitted items become pending deletion denials
only when a pass completes. If cancellation interrupts completion, Matrix
keeps the input cursor and the prior visit marks so the terminal page can be
retried. Keep the pass ID and vendor paging position in the cursor to resume an
interrupted pass. A page with `complete: false` and `more: false` closes its
pass, preserving its visit marks and returned cursor without inferring deletions.
Use `complete: false` and `more: true` for a pass that can continue from the
returned cursor after an interruption.

To replace an active pass, override `DocumentSource::list_sync_page` and
return `DocumentSyncPage::from(listing).superseding(old_pass_id)` on the first
page of a new pass with a different ID. Matrix requires the supplied ID to
match the active pass, drops the old pass without inferring deletions, and
starts a fresh visit epoch. Each sync run can supersede at most one pass,
and only a pass carried over from an earlier run. If a replacement pass
also expires, the connector can request a supersession on the next run.
Ordinary opening pages require no active pass.
The default `list_sync_page` delegates to `list_page_with_provenance`.

If a cursor cannot resume the stored pass, use a Matrix management
credential to run `mxctl reset-document-pass <name>` or send
`POST /v1/document-sources/{name}/reset-pass`. This clears the active pass and
its cursor and preserves item state and visit marks. A subsequent sync starts
with no cursor and uses a fresh epoch. The reset can be retried safely and
leaves a completed feed checkpoint in place.

`list_page` receives a `KnownDocumentLookup`. Look up an item by its source ID
to obtain its last committed path, version and principal digest. Use
`principal_digest` to compare the current set of typed read grants. The helper
ignores grant ordering and duplicates. A missing item or digest needs a fresh
observation. Include unchanged IDs in `EnumerationPass::seen`. Changes and
skips already count as observed, so only put additional IDs in `seen`. Every
skip in an enumeration needs an item ID. The total of changes, skips and
additional seen IDs must stay within `DocLimits::max_items`.

Use `KnownDocumentLookup::visited_in_active_pass(&mut self, item_id: &str)`
to check if a present item already has a committed visit mark in the active
pass for this tenant, asset version, and scope. It returns false when there
is no active pass or the item has no mark in that pass. The lookup refers to
the input checkpoint while the connector builds a page. Resuming the same
pass preserves its marks, and a replacement starts a fresh epoch once its
opening page commits. When continuing a pass and an item leaves scope,
check this lookup and observations already made on the current page.
Implementations without visit tracking default to `Err(DocError::Unavailable)`.

To retire a prior upload for a verified item that still exists in scope, mark
an `Invalid`, `UnsupportedMedia` or `TooLarge` skip with
`DocumentSyncPage::retiring_skip(skip_index, verified_scope)`. The index is
zero-based in `page.skipped`, and the skip must contain the stable item ID.
Matrix counts the item as seen, clears its upload binding and cached ACL
digest, and queues an `acl_removed` denial when there was a prior upload.
Ordinary skips keep their existing upload binding.

For deletion notices that supply only a path, call
`KnownDocumentLookup::lookup_path(&mut self, path: &LogicalPath)`. It returns
the item ID and the last committed state for an exact match among present
items in the same tenant, asset version and scope. Use the same logical path
normalization for listing and deletion notices. Unknown and deleted paths
return `None`. An ambiguous path returns `DocError::Invalid`. Existing lookup
implementations can use the default `Ok(None)` response.

For a path-only folder tombstone, call
`KnownDocumentLookup::has_present_descendants(&mut self, prefix: &LogicalPath)`.
It checks for present items below that prefix in the same tenant, asset
version and scope. For example, `a` matches `a/report.txt`. The path `a`
itself and paths below `ab` do not count. If the result is `true`, re-baseline
the source so the completed enumeration can account for removed descendants.
The default is `Ok(true)` for implementations without a descendant check.

The cursor limit is 65,536 UTF-8 bytes before JSON serialization. Use
`Cursor::try_new` to check it during construction. Matrix checks incoming and
returned cursors before a page publishes or advances its checkpoint. An
oversized cursor returns `DocError::TooLarge`, mapped to `result_too_large`.
Migration 0009 adds durable visit marks and principal digests to PostgreSQL.
Cursor size stays independent of the number of documents. See the
[1.5 upgrade notes](../ops/upgrade-1.5.md) for migration and checksum details.

## Configure an asset

Give the connector a stable vendor scope identity in `scope.id` that covers the
tenant, site or account as applicable. Scope IDs come from the connector's
documentation. An optional `scope.pathPrefix` constrains paths by segment.

Both `scope.pathPrefix` and `serverTargets.<class>.pathPrefix` use
slash-separated relative paths. Matrix reserves `evidence` and paths starting
with `evidence/`. It also rejects colons, backslashes, NUL bytes and empty,
`.` or `..` segments. The scope prefix can be up to 1,024 UTF-8 bytes. A Server
target prefix can be up to 900 UTF-8 bytes.

`scope.include` and `scope.exclude` accept case-sensitive patterns with
`*` and `?` within a segment and `**` for recursive matching. An empty
include list admits all paths in scope. Exclusions take precedence. List concrete
`scope.mediaTypes` for the bytes Matrix can ingest. For native exports, list the
export media type. Set `maxBytes` from 1 through 67,108,864. The worker
sets a 30-second connector operation budget and derives the page item limit
by dividing 64 MiB by `maxBytes`, clamped to 1–64. It caps the content staged
for a page at 64 MiB. See [document sync errors](../errors.md#document-sync-and-asset-errors).

Use `connection.settings` for non-secret string values. Put connector
credential references in `connection.credentialRefs` and Server ingest
references in `serverTargets.<class>.credentialRef`. The connector pages
identify supported reference formats. Give the connector the narrowest
vendor read scopes, and set `egress.allowHosts` to the exact API, token and any
download hosts it needs. The shared REST transport checks each request, uses
HTTPS outside numeric loopback, binds its bearer to the configured origin, and
leaves redirects for the connector to validate. Probe reports the identity and
granted scopes and warns when read-only posture is unproven.

Use `HttpClient::send_with_status` or `send_without_token_with_status` to
inspect `HttpError::status` for vendor responses such as 404 or 410.
`HttpError::reason` is the same redacted `DocError` returned by `send` and
`send_without_token`. Token-provider failures have no source HTTP status.
A 503 with a missing or malformed `Retry-After` reports `Unavailable`.
For a 429, a usable `Retry-After` takes precedence. The
shared client otherwise uses the longest available `RateLimit` `t` interval
or `X-RateLimit-Reset` timestamp. `RateLimit` intervals are seconds, and
`X-RateLimit-Reset` timestamps can be ISO 8601 or UTC epoch seconds. Connectors
can supply a further fallback through `HttpClient::with_throttle_delay`, which
receives response headers and returns `Option<Duration>`.

Matrix reports a throttle delay of at most `MAX_RETRY_AFTER` (15 minutes).
The client returns a throttle refusal if the vendor wait exceeds the retry
budget, without resending the request early. Retries within the budget add
jitter after the server's requested minimum. Local exponential backoff adds
jitter between half of the capped interval and the cap.

## Record derived content provenance

Connectors that export or transform documents can override
`DocumentSource::list_page_with_provenance` to return a
`DocumentListingWithProvenance`. The default wraps `list_page` with an empty
provenance map. Key the map by the zero-based position of the `Upsert`, `Moved`
or `AccessChanged` event in `listing.page.changes`.

`DocumentProvenance` records `sourceItemId`, `sourceVersion`,
`sourceMediaType`, `exportMediaType` and `exporterVersion`. The worker matches
the first four against the listed item and its fetch media type. Optional
`attributes` can hold up to 16 exporter-specific string pairs. Each core field,
attribute key and attribute value can occupy at most 256 UTF-8 bytes, and
the serialized JSON must fit in 8 KiB. Matrix refuses URLs with query
strings, fragments or userinfo, sensitive attribute keys, secret-shaped
values such as bearer tokens or PEM blocks, and control characters. Use
opaque source IDs and plain exporter details. Validation runs before any
upload or cursor advancement.

Matrix persists provenance with the committed upload status. Server bulk
chunks use `IngestFileRequest`, which has no free-form metadata field.
Use a Matrix management credential to read
`GET /v1/document-sources/{name}/status?itemId=<encoded-id>`. The response has
`assetRef`, `itemId`, `serverPath` and `provenance`. A name resolves the
current version, and `name@version` selects an applied version. The lookup
is restricted to the caller's tenant and the asset's scope. An upload without
recorded provenance has `provenance: null`. Missing and retired uploads
return 404.
[Server v1.4.0 ingest request types](https://github.com/iokaio/munarium/blob/25012c22087fbaa8ce29ddd68d2880d6e9499b1c/server/src/munarium-api-types/src/lib.rs#L1373-L1389)

The worker commits supplied provenance even when the bytes already match
the last upload. A new publication without provenance clears the previous
record. Supply provenance on every derived publication, including a move that
creates a new Server path.

## Map source access to Server classes

Set `unmapped: skip`. Connectors that support per-item or inherited ACLs
require a non-empty `aclMapping` and reject `sourceClass`. Map stable
`user:<id>` and `group:<id>` principals to a class named in `serverTargets`.
Matrix uploads a document only when the connector proves grants and every
grant maps to one class. Empty ACLs, link or anyone grants, unknown principals
and mixed-class ACLs cause a skip. Connector coverage determines which ACLs
Matrix can observe.

For a connector that declares no item ACL support, set `sourceClass` to a key
in `serverTargets` and omit `aclMapping`. Azure Blob, S3 and Google Cloud
Storage require this binding. Every eligible document in that asset's
configured scope uses the same class. To bind different prefixes to different
classes, use separate assets with separately scoped targets. The worker
refuses to sync an ACL-free connector without a valid `sourceClass`.

To change `sourceClass`, apply a higher asset version and sync it. The first
committed sync page queues `acl_removed` denials for older uploads of that
source under a different class in the same tenant. Apply waits for an
in-flight page to finish, and a superseded worker cannot start another page.
The new version syncs into its own namespace. The operator still applies the
queued denials in Server.

Provision a dedicated Server principal and an ingest-scoped capability
credential for each class. Give it clearance for only its intended
destination. Configure a distinct `serverTargets.<class>.pathPrefix` of at
most 900 bytes and bind that prefix to the
intended collection using a Server runbook matcher. Check that other
collections have no overlapping matcher reachable by that principal.
`serverTargets.<class>.label` names the bulk session. Collection matching
uses the upload path and credential clearance. The bulk request has no
per-document authorization-class field. This operates as class separation
and cannot reproduce a source's per-document ACL.

A Server path includes the class prefix, a stable item-derived segment, an
upload generation and the source path. If the combined path exceeds Server's
1,024-byte limit, Matrix uses a short suffix and retains the original path
in item state. New content for the same path and
class replaces the previous bytes. A move creates a new Server path and
queues the old path for denial. If a grant is restored after a removal,
Matrix uses a new generation because Server path denial is permanent.
Each applied asset version has a separate cursor and upload namespace.
Outside the `sourceClass` transition above, completing a new version's first
pass leaves earlier versions' uploads in place, including items absent from
the new scope. Comparing those versions
requires a cutover that fences in-flight older workers and accounts for changes
to vendor scope, Server paths and authorization mappings. Inventory and deny
superseded Server paths separately when rolling out a new asset version.

## Sync and apply pending denials

Apply the asset with `mxctl apply -f <file>`, then enqueue it with
`mxctl sync-documents <name>` using a Matrix write credential. Matrix
stages each page before publishing, verifies successful completion for
every class batch, and then commits the page's cursor, item state and
denial events in one PostgreSQL transaction. Replaying the page uses the
same paths and hashes. Job journals record observed items, bytes fetched,
unchanged items, and skips by reason. The `lagSeconds` field is the age of the
newest source modification observed during that run and can be absent when no
modification was observed. Measure cursor freshness and denial lag separately.

Cancellation before publication discards the staged page. Once
publication starts, cooperative cancellation waits for page completion.
Server bulk ingest stores items individually, so a crash or upload error
during publication can leave Server effects ahead of the Matrix cursor.
A retry checks them by path and hash. Atomic publication across all Server
writes on a page would require a Server staging and commit operation.

For a deletion or class removal, use a Matrix management credential to run
`mxctl document-denials list`. Pass its `next` value back as `--after` to
continue. For each event with a `serverPath`, inspect the affected Server
collection and apply the following request with your own Server management
credential.

```http
POST /v1/source-retention
Content-Type: application/json

{"path":"<serverPath from the denial event>","action":"deny"}
```

Confirm the Server denial before running `mxctl document-denials acknowledge
<id>` with the Matrix management credential. If a legacy event lacks a Server
path, verify it had no upload before acknowledging it. Server denial can make
a collection unavailable until it is rebuilt without the denied source. Consult the
[Server source-retention runbook](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/ops/source-retention.md).

Denial lag includes the connector's detection interval, Matrix sync, operator
action and any Server cutover needed for the affected collection. Matrix never
performs a Server denial or erasure. For a connector that lacks deletion or
ACL-removal detection, that lag is unbounded and source operators must
reconcile retirement or grant changes independently.

## Documentation basis

Checked 3 December 2026.

- Bulk session manifest, chunks, completion status and ingestion authorization
  [Server REST reference](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/api/rest.md).
- `Complete` checks each declared path and hash and returns the session status
  and cumulative `stored` and `skipped_existing` counts.
  [Server v1.4.0 implementation](https://github.com/iokaio/munarium/blob/25012c22087fbaa8ce29ddd68d2880d6e9499b1c/server/src/munarium-server/src/ingest_api.rs#L816-L894).
- Path-and-hash replay, runbook matchers and clearance
  [Server file ingest guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/clients/docs/guides/ingest-v2.md).
- Source denial, path rules and application with a management credential
  [Server source-retention runbook](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/ops/source-retention.md).
- Conditional requests and Retry-After
  [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html#name-retry-after),
  [RFC 6585](https://www.rfc-editor.org/rfc/rfc6585.html#section-4).
- Quota reset intervals and timestamps, checked 4 December 2026.
  [Confluence Cloud rate limiting](https://developer.atlassian.com/cloud/confluence/rate-limiting/),
  [RateLimit header draft](https://datatracker.ietf.org/doc/draft-ietf-httpapi-ratelimit-headers/),
  [GitHub REST rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api).
- Expired OAuth bearer credentials
  [RFC 6750](https://www.rfc-editor.org/rfc/rfc6750.html#section-3.1).
