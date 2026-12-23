# Confluence Cloud document source

The connector reads published pages, blog posts and their attachments from one
Confluence Cloud space. It implements `DocumentSource` in
[`munarium-matrix-docsource-confluence`](../../src/munarium-matrix-docsource-confluence/Cargo.toml).
Matrix registers the connector as `confluence` for `DocumentSource` assets.
The worker uses its committed document lookup to identify unchanged items,
moves and ACL changes.

## Setup

1. Set `spec.connector` to `confluence`. In `spec.connection.settings`, set
   either `spaceKey` or numeric `spaceId` and a nonsecret `identity` label.
   Change the label when the Atlassian account or app grant changes. Matrix
   binds checkpoints to the site, space and identity.
2. Choose an authentication option below and grant the account access to the
   intended space. Set `scope.id` to `confluence:<site-hash>:<numeric-space-id>`.
   The site hash is the lowercase hexadecimal SHA-256 of the UTF-8 API base
   URL, including the trailing slash. For Cloud ID access, hash
   `https://api.atlassian.com/ex/confluence/<cloud-id>/wiki/` using the
   canonical lowercase Cloud ID. For classic access, hash
   `https://<hostname>/wiki/` using the lowercase hostname. Matrix verifies
   the space ID even when the asset selects it by key.
3. Set `spec.egress.allowHosts` to the API hostname, the OAuth token hostname when using 3LO,
   and the exact Atlassian download hostnames used by the tenant. Each hop is
   checked separately and follows a vendor download redirect without the API
   credential. API and search pagination stays on the configured tenant route.
4. Set `fullScanIntervalSeconds` in the connection settings to control how
   often a sync runs full reconciliation. The default is 86,400 seconds.
   Set it to `"0"` to run a full scan on every sync. Allow time for both the scan
   and any retries when planning for deletion and ACL withdrawal lag.
5. Map visible `user:<account-id>` and `group:<group-id>` principals to
   `serverTargets` classes in `spec.aclMapping` and set `unmapped: skip`.
   Follow the upload and scope configuration in [Document sources](document-sources.md).

### Authentication

**API token.** Set `authMode: apiToken` and supply `email` and `token` in
`spec.connection.credentialRefs`. Use `cloudId` and allow `api.atlassian.com`
for a scoped token. Use the read-only scopes below where available. For a
classic token, set `hostname` to the tenant's `*.atlassian.net` host and use a
read-only account because the token inherits its permissions. The API-token
probe verifies tenant and space access and reports granted scopes as
unverified. This mode can open without the OAuth token store.

**OAuth 2.0 (3LO).** Set `authMode: oauth`, `cloudId` and `clientId`. Use a
dedicated Atlassian grant for each asset with the read scopes below and
`offline_access`. Allow `auth.atlassian.com` and `api.atlassian.com`. Supply
`clientSecret`, `encryptionKey` and `initialRefreshToken` in
`spec.connection.credentialRefs`. Matrix checks the access token's scopes and the configured site's entry
in Atlassian's accessible-resource response before calling the space API. A 401
on an authenticated read permits one refresh and replay. Atlassian may return
additional implied read scopes. Matrix accepts read, read-only and search
scopes and refuses write or administrative grants. The OAuth probe reports the
scopes verified in both the token grant and the configured site's entry.

| Read scope | Used for |
| --- | --- |
| `read:space:confluence` | Resolve the space and list its permission assignments. |
| `read:page:confluence` | List and fetch pages and blog posts, and read their direct restrictions. |
| `read:attachment:confluence` | List attachments, read versioned metadata and request original bytes. The v1 download schema marks this granular scope Beta. |
| `read:content-details:confluence` | Search `lastmodified` by CQL. The v1 search schema marks this granular scope Beta. |
| `read:content.metadata:confluence` | Walk the page ancestor chain. |
| `read:folder:confluence`, `read:whiteboard:confluence`, `read:database:confluence` | Optional for OAuth startup. Include the scopes for any of these ancestor types used in the space. A denied ancestor read leaves the affected items with no proved grants. |

### OAuth bootstrap and recovery

Configure the same encryption key on every sync replica. Use a bare Matrix
secret name for `encryptionKey` and set its
`MUNARIUM_MATRIX_SECRET_<NAME>` variable to a randomly generated 32-byte key
encoded as 64 hexadecimal characters. The database keeps only the key name.
The other credential references accept bare Matrix secret names, `env:`
references and mounted `file:` references.

Set `initialRefreshToken` to a reference containing the refresh token from
the initial Atlassian grant. On the first successful exchange, Matrix commits
the rotated refresh token to `matrix.confluence_oauth_tokens`. PostgreSQL is
then authoritative for that tenant and asset. The bootstrap secret can be
retired once the row exists. Matrix uses AES-256-GCM with a fresh nonce per
rotation and authenticates the tenant, asset and grant identity with the
ciphertext. A missing or incorrect key prevents refresh.

Each replica acquires a bounded PostgreSQL row lock before exchanging the
refresh token. It advances the generation and commits the encrypted refresh
token and short-lived access result before returning the access token.
Set `MUNARIUM_MATRIX_DB_MAX_CONNS` to at least two for the `sync` role and
three for the `all` role. The sync page and OAuth refresh each hold a
connection, and the `all` role needs one more for concurrent API work. Budget
two connections per concurrent document sync and allow additional capacity
for other work on the replica. Once started, a refresh
can continue after the caller leaves for up to 20 seconds, including up to
15 seconds for the exchange and up to five seconds for database work.
Another replica can reuse the committed access result. If Atlassian rejects
a reused token at the accessible-resources endpoint with a 401, Matrix
rejects that generation and retries the check once with a new session.
An HTTP exchange failure rolls back the transaction. If the provider
rotates the token and Matrix cannot persist the replacement, the job reports
that the grant needs re-bootstrapping and stops the exchange.

To re-seed, pause sync for the affected asset and revoke the old grant in
Atlassian. Authorize a fresh grant, provision its bootstrap secret on the
replicas and apply a higher asset version with a new `identity` and the
corresponding `initialRefreshToken` reference. Applying the version deletes
the old grant's row, and the next sync bootstraps the new grant. Asset versions
that retain the OAuth client, site and identity retain the row and generation.
To replace the encryption key for a stored grant, use the same re-seeding
procedure and set `encryptionKey` to the new secret name. Matrix rejects an
in-place key name change for a retained grant.
Changing to API-token mode removes the OAuth row. Physical asset removal
cascades to the row under the registry's retention policy.

An external secret manager may be added as a refresh-token store on request.

### Example asset

This classic API-token asset exports Markdown. Substitute the computed site
hash and the numeric ID of the chosen space in `scope.id`. Add the exact
download hosts to `allowHosts` if you also admit attachment media types.

```yaml
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: handbook, version: 1}
spec:
  connector: confluence
  connection:
    settings: {authMode: apiToken, hostname: example.atlassian.net, spaceKey: DOCS, identity: docs-reader}
    credentialRefs: {email: confluence-email, token: confluence-token}
  egress: {allowHosts: [example.atlassian.net]}
  scope: {id: 'confluence:<site-hash>:42', mediaTypes: [text/markdown]}
  maxBytes: 8388608
  aclMapping: {'group:example-readers': readers}
  serverTargets:
    readers: {label: handbook, pathPrefix: ingest/handbook, principal: docs-loader, credentialRef: handbook-ingest}
  unmapped: skip
```

## Content and change coverage

- Pages and blogs export as `text/markdown` from the versioned `atlas_doc_format`
  body. Matrix records the source item and version, source and export media
  types, and the `confluence-adf-markdown@1` exporter version. The export
  preserves headings, paragraph boundaries, fenced code and
  table row and column order. Legacy-editor items that return only `storage`
  are refused as unsupported media. A merged cell contributes its text at its first coordinate,
  with blank placeholders in the remaining coordinates. ADF formatting marks,
  macros, embedded media and comment content are outside the export. Attachments
  keep their source bytes and media type. Their paths include the parent kind
  and ID, the attachment ID, and the parent and file names. Previously listed
  attachments keep their document ID and appear as moves on reconciliation.
- `version.number` identifies the listed version. The connector checks the exact
  body response version and requests the pinned attachment version through the
  download endpoint. It verifies the attachment's parent, media and byte count
  against metadata while enforcing the fetch limit. If a download omits
  `Content-Type`, Matrix requires the versioned metadata to provide the media
  type and byte count. If a historical version is inaccessible, fetch refuses it.
- Full scans page through current pages, blogs and attachments in modification
  order. Initial listing requests use the worker's item limit, capped at 100.
  Matrix prefers the response body's next link and uses the `Link` header when
  the body omits it. The continued request stays on the verified tenant route.
  Between scans, CQL reads recent changes with a 24-hour cushion for the
  searching account's time zone and another 15 minutes for minute precision
  and search-index delay. The CQL context requests current and archived
  records. Incremental pages emit `Delete` for verified tombstones. Archived,
  trashed or purged items may disappear from CQL altogether. Attachment detail
  has no status filter, and a 404 cannot establish deletion. These cases wait
  for full reconciliation. A full scan excludes tombstones and reports a pass
  to the worker. The worker compares sets after both collections and all their
  attachment listings finish and withdraws missing items, including attachments
  under archived or trashed parents. Items with unusable metadata and a known
  ID count as observed skips. A missing ID or a skipped parent whose attachments
  were not listed makes the pass incomplete for deletion comparison. A parent
  that keeps getting skipped blocks deletion reconciliation for the entire
  space until its attachments can be listed or its removal is verified. Matrix
  can still apply other readable records. For an item verified in scope, an
  invalid path or unsupported media type can retire a prior upload and queue an
  ACL denial. Ambiguous skips keep the prior upload binding. Attachments on
  custom content are skipped.
  A disappearance can mean a move outside the configured space, reduced account
  visibility, or a purge. When the order or membership changes on a page Matrix
  resumes partway through, it ends the pass without comparing sets. A later
  sync starts a fresh pass. Confluence's live listing can still change across
  vendor page boundaries. Deletion lag depends on account visibility, scan
  cadence, duration and successful retries.
- The 64 KiB cursor carries the listing position, source binding and incremental
  watermark. Inventory size is independent of the page and cursor limits.
  A listing failure leaves the caller's previous checkpoint unchanged. If the
  upstream cursor has expired, the worker must restart the pass. A search hit
  that no longer resolves is skipped and reconsidered during full reconciliation.

## ACL coverage and lag

The connector reads space permission assignments, direct viewing restrictions,
and restrictions inherited from page ancestors. Attachments inherit their
parent's known grants. User principals use Atlassian account IDs and group
principals use Atlassian group IDs. Matrix intersects grants across the space,
each restricted ancestor and the item. Accounts that qualify through different group memberships
at different levels may be underrepresented. The connector emits `AccessChanged`
when the known read set changes, including when the set becomes empty.

Without admin visibility, space-level permission information can be incomplete.
Denied permission reads and an unverifiable ancestor chain leave the affected
item with no proved grants. Confluence can return a 404 to conceal an ACL denial.
Matrix uses the HTTP status to recognize masked denials on ACL routes. Other
client errors are reported as request failures. Matrix
requires an explicit space `read` assignment on `space`. The API example shows
legacy `use` on `page`, whose effect on space-wide access remains open for live
qualification. A space that provides only those assignments yields no proved
grants.
Role-derived permissions, anonymous site-wide access,
public links and organisation-wide sharing links are outside current ACL coverage.
The documented content permission API exposes only users and groups. The public
link setting is separate from those grants, and Matrix cannot infer access from
it or translate it to `Anyone`. A full scan checks ACL-only changes even when no
content has changed, so ACL withdrawal can lag by a full reconciliation cycle.
Fetch checks the source's live content visibility and pins the version. ACLs
come from the listing, so a restriction tightened between listing and fetch
may still allow ingestion if the connector credential retains access. The next
successful ACL observation gives the worker and Server the new read set.
[Confluence permission model](https://support.atlassian.com/confluence-cloud/docs/what-are-confluence-cloud-permissions-and-restrictions/) · [Public links](https://support.atlassian.com/confluence-cloud/docs/share-content-externally-with-public-links/)

## Throttling

The shared HTTP transport gives `Retry-After` precedence on 429 and 503
responses. On 429 it falls back to the longest usable reset hint from `RateLimit`
or `X-RateLimit-Reset`. It adds jitter within its retry budget and reports a
maximum delay of 15 minutes. The connector also defers requests when a
successful response reports zero remaining quota and a future reset, with the
same 15-minute cap. `RateLimit-Policy` describes the quota and window. The OAuth
refresh exchange may rotate the credential and is sent once per refresh attempt.
The connector uses a 30-second timeout for its probe and the worker's operation
deadline for sync. Inspect [document sync refusals](../errors.md#document-sync-and-asset-errors)
for transport, validation and access failures.

## Live validation and registration

Foundation conformance and protocol tests use a local Confluence HTTP fake
to check pagination, request methods and scopes, retries and auth failures,
version and tenant checks, Markdown, attachment downloads, ACL withdrawals,
and deletion reconciliation. The PostgreSQL OAuth store tests cover concurrent
bootstrap and rotation, cached-token rejection and expiry, rollback and commit
failure, ciphertext isolation, and asset and grant changes.

**Live validation** — To be validated.

Use a dedicated Confluence Cloud test site and the read grants in
[Authentication](#authentication). Check first sync, incremental changes,
rename and move, permission changes, deletion and throttling.

Validate OAuth scope expansion and resource grants,
gateway and tenant continuation headers, masked ACL denials for non-admins,
the legacy space View assignment, CQL time-zone and archived visibility,
legacy-editor body availability, signed downloads, and points-based throttling.

## Documentation basis

Atlassian documentation and the published API schemas were checked on
2026-12-04. The v2 API provides metadata and ACLs. The v1 endpoints provide
timestamp-filtered content search and version-specific original attachment
downloads.

| Implemented request or representation | Official reference |
| --- | --- |
| `GET /wiki/api/v2/spaces`, `GET /wiki/api/v2/spaces/{id}` | [Spaces](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-space/) |
| `GET /wiki/api/v2/pages`, `GET /wiki/api/v2/pages/{id}` with `version` and `body-format` | [Pages](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-page/) |
| `GET /wiki/api/v2/blogposts`, `GET /wiki/api/v2/blogposts/{id}` | [Blog posts](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-blog-post/) |
| `GET /wiki/api/v2/pages/{id}/attachments`, `GET /wiki/api/v2/blogposts/{id}/attachments`, `GET /wiki/api/v2/attachments/{id}` | [Attachments](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-attachment/) |
| `GET /wiki/rest/api/content/{id}/child/attachment/{attachmentId}/download?version=…` and the documented 302. Matrix follows 301, 302, 303, 307 and 308 with an egress check on every hop. | [Original attachment download](https://developer.atlassian.com/cloud/confluence/rest/v1/api-group-content---attachments/#api-wiki-rest-api-content-id-child-attachment-attachmentid-download-get) |
| `GET /wiki/api/v2/spaces/{id}/permissions` | [Space permissions](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-space-permissions/) |
| `GET …/{id}/restriction-state` and `GET …/{id}/permissions` for pages, blogs, folders, databases and whiteboards | [Content permissions](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-content-permissions/) |
| `GET …/{id}/ancestors` and continuation through the highest returned ancestor | [Ancestors](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-ancestors/) |
| `GET /wiki/rest/api/search` with CQL, status context, sort and cursor | [Search](https://developer.atlassian.com/cloud/confluence/rest/v1/api-group-search/) · [CQL fields](https://developer.atlassian.com/cloud/confluence/cql-fields/) · [v1 OpenAPI schema](https://dac-static.atlassian.com/cloud/confluence/swagger.v3.json) |
| `Link` and `_links.next` pagination, status and sort values | [v2 pagination](https://developer.atlassian.com/cloud/confluence/rest/v2/intro/) · [v2 OpenAPI schema](https://dac-static.atlassian.com/cloud/confluence/openapi-v2.v3.json) |
| JSON body nodes and table cell spans | [Atlassian Document Format](https://developer.atlassian.com/cloud/jira/platform/apis/document/structure/) |
| Basic authorization with scoped or classic API token | [Basic auth](https://developer.atlassian.com/cloud/confluence/basic-auth-for-rest-apis/) · [Scoped API tokens](https://support.atlassian.com/confluence/kb/scoped-api-tokens-in-confluence-cloud/) |
| `POST https://auth.atlassian.com/oauth/token`, `GET https://api.atlassian.com/oauth/token/accessible-resources` and OAuth scopes | [Confluence OAuth 2.0](https://developer.atlassian.com/cloud/confluence/oauth-2-3lo-apps/) · [Scopes catalog](https://developer.atlassian.com/cloud/confluence/scopes-for-oauth-2-3LO-and-forge-apps/) |
| `Retry-After`, quota and reset headers, and jitter guidance | [Rate limiting](https://developer.atlassian.com/cloud/confluence/rate-limiting/) |
