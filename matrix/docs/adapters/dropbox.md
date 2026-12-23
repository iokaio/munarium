# Dropbox document source

The Dropbox API v2 source reads files, revision metadata and visible sharing
grants from one configured folder or namespace. The built-in `dropbox`
connector supports personal Dropbox, Business team folders and Business
team spaces. Configure and sync a [DocumentSource](document-sources.md)
asset to use it.

## Setup

1. Create a scoped **Full Dropbox** app. Authorize the app with the OAuth 2
   authorization-code flow and `token_access_type=offline`. Exchange the
   authorization code for a refresh token at setup time. [Dropbox authorization reference](https://docs.dropboxapi.com/dropbox-api/docs/get-started/authorization)
2. Set `appKey`, `appSecret` and `refreshToken` under
   `connection.credentialRefs`. Use `env:VARIABLE`,
   `file:/path/to/credential`, or a Matrix secret name. A name such as
   `dropbox-refresh` reads `MUNARIUM_MATRIX_SECRET_DROPBOX_REFRESH` in the
   Matrix process environment. The connector
   resolves them on refresh. It refreshes the cached access token up to 30
   seconds before expiry, with the margin capped at half of the token's
   lifetime. A 401 triggers one refresh and retry.
   [Dropbox OAuth guide](https://docs.dropboxapi.com/dropbox-api/docs/oauth)
3. Set `accountId` and, for a Business account, `teamId` under
   `connection.settings`. For a team-linked app, set `selectUser` or
   `selectAdmin` to the Dropbox team member ID. Use the member with the
   access needed to read the intended folder. Choose admin selection only
   when the scope needs team-admin visibility. User-linked credentials
   leave both settings unset.
   [Dropbox authentication types](https://docs.dropboxapi.com/dropbox-api/docs/auth-types)
4. Set `namespaceId` and choose `rootMode` under `connection.settings`.
   Choose `home` to pin the account's verified home namespace using the
   `namespace_id` header mode, `root` to verify the account's root including
   a team space, or `namespace_id` for an accessible namespace such as a
   team folder. Set `folderPath` to a folder within
   that root, for example `/Projects`, or leave it empty to enumerate the root.
   [Path-Root modes](https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/path-root-header-modes)
5. Add `api.dropboxapi.com` and `content.dropboxapi.com` to
   `egress.allowHosts`. The constructor checks both HTTPS origins.
   The clients use fixed endpoints and refuse redirects.

The connector rejects unknown keys in `connection.settings` and
`connection.credentialRefs`. A successful probe verifies the identity
and namespace and checks that the folder can be listed. Asset path
filters are relative to the configured Dropbox folder.

### Compute the scope ID

Set `scope.id` to `dropbox:` followed by the lowercase SHA-256 hex digest
of the following JSON array. Encode it as UTF-8 without extra whitespace
or a trailing newline. Keep this order.

1. `accountId`.
2. `teamId`, or JSON `null`.
3. `["user","<member-id>"]` for `selectUser`,
   `["admin","<member-id>"]` for `selectAdmin`, or JSON `null`.
4. `rootMode`.
5. `namespaceId`.
6. Lowercase `folderPath`. Use the empty string for an omitted path or `/`.
7. `https://api.dropboxapi.com`.
8. `https://content.dropboxapi.com`.

This Python example computes the scope for a fictional team folder.

```python
import hashlib
import json

binding = [
    "dbid:operator", "dbtid:fixture", ["admin", "dbmid:operator"],
    "namespace_id", "12345", "/projects",
    "https://api.dropboxapi.com", "https://content.dropboxapi.com",
]
canonical = json.dumps(binding, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
print("dropbox:" + hashlib.sha256(canonical).hexdigest())
```

Authorize only the scopes in this table. The connector requests this exact
subset at refresh and verifies the scopes Dropbox returns.

| Scope | Used for |
| --- | --- |
| `account_info.read` | Verify the account, team and expected home or root ID using `users/get_current_account`. |
| `files.metadata.read` | Enumerate the scope, follow its change cursor and verify current file location. |
| `files.content.read` | Download a pinned revision or fetch a documented native export. |
| `sharing.read` | Read file and folder members and sharing links. |
| `team_data.member` | Required only for a team-linked app using Select-User or Select-Admin with the above read scopes. |

### Example asset

Replace the scope placeholder with the hash for the example account, namespace
and folder, and supply a Server target for the mapped reader group.

```yaml
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: dropbox-projects, version: 1}
spec:
  connector: dropbox
  connection:
    settings: {accountId: 'dbid:reader', rootMode: home, namespaceId: '12345', folderPath: /Projects}
    credentialRefs: {appKey: dropbox-app, appSecret: dropbox-client, refreshToken: dropbox-refresh}
  egress: {allowHosts: [api.dropboxapi.com, content.dropboxapi.com]}
  scope: {id: 'dropbox:<scope-hash>', mediaTypes: [application/pdf]}
  maxBytes: 8388608
  aclMapping: {'group:example-readers': readers}
  serverTargets:
    readers: {label: projects, pathPrefix: ingest/projects, principal: docs-loader, credentialRef: projects-ingest}
  unmapped: skip
```

## Coverage and lag

- **Inventory and deletions.** One recursive `files/list_folder` scan includes
  mounted folders and non-downloadable entries visible to the selected
  identity. Logical paths use Dropbox's `path_lower`, relative to the configured
  folder. Case-only renames have no move event. After a full pass, the next
  poll reads the change feed with `files/list_folder/continue`. Dropbox reports
  tombstones by path. Matrix resolves a known file path to its stable ID.
  The connector checks that ID with `files/get_metadata` before emitting
  `Delete`. If the ID still resolves inside the scope, the tombstone is
  suppressed and feed metadata at a new path produces `Moved`, including
  when the metadata arrives on a later page. A path with no known file or
  descendants is ignored. A path with known descendants, an unresolved
  tombstone, or a 409 `reset` in the feed starts a fresh pass. After that
  pass completes, the worker compares its observations with the inventory
  and retires missing IDs. During enumeration, an in-scope tombstone or an
  entry without a stable ID leaves the pass incomplete. The connector
  continues that traversal and publishes usable observations. Only a
  completed pass supplies deletion evidence. Malformed entries with a
  stable ID are recorded as skips.
  A terminal incomplete page closes the pass without inferring deletions.
  The next sync starts a fresh pass. If Dropbox invalidates the cursor
  during an active enumeration, or a split-page replay no longer matches
  its recorded prefix, the connector names the old pass when opening its
  replacement. Matrix uses a fresh set of observations for deletion
  reconciliation. Each sync run can replace at most one pass carried over
  from an earlier run. If Dropbox invalidates a pass opened in the current
  run, Matrix returns `source_unavailable` before re-listing. Intermediate
  pages leave that rule in effect. The next scheduled sync resumes from
  the saved checkpoint and can replace the pass if it is still invalid.
  [Enumeration and recovery](document-sources.md#full-enumeration-and-cursor-state)
  A feed tombstone at the configured folder re-lists that folder. If
  Dropbox reports the folder missing, Matrix returns a source unavailable
  refusal and retains its checkpoint. File deletion lag depends on polling
  and feed paging. Re-baselines add a full traversal.
  Dropbox warns that recursive listing can be slow on very large trees.
  [Dropbox List Folder](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/list-folder), [List Folder Continue](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/list-folder-continue)
- **Read grants.** The connector reads file memberships, checks inherited
  grants against the containing shared folder's visible membership, and
  reads visible direct and parent-folder links. Map Dropbox users in
  `aclMapping` as `user:dbid:<account-id-suffix>` and groups as
  `group:g:<group-id-suffix>`. The mapping follows the stable Dropbox
  account ID across email and login changes. An identity directory that
  starts with email needs an operator-verified mapping to that ID.
  Public-with-link, signed-in and team-only links are `Link` principals
  with distinct audience prefixes. Access depends on possession of the
  bearer URL, so Matrix retains a digest of that URL. View-only links
  count even when Dropbox disables downloads.
  Expired, password-protected, and member-only links confer no grant in
  Matrix. Pending invitations and traverse-only memberships confer no
  grant. An unrecognized sharing record, principal ID, or link audience
  causes Matrix to withhold all grants for the item.
  Group expansion and implicit rights that Dropbox does not report are outside
  coverage.
  [Dropbox Sharing guide](https://docs.dropboxapi.com/dropbox-api/docs/sharing)
- **ACL lag and team folders.** Dropbox reports a different view of sharing
  for each selected identity. Links created by other users, unmounted
  namespaces and grants hidden by team-folder policy can be absent. The
  connector does not enumerate every team member as another identity.
  When Dropbox refuses a file's link listing, reports the file missing, or
  leaves a path-scoped link result incomplete, Matrix receives no grants for
  that item and continues processing the page. A link reset retries the same
  path once. Matrix withholds all grants when the named parent folder's
  membership is unavailable or the folder listing fails to corroborate
  an inherited file grant. The connector allows up to 64 ACL requests per
  item across folder and file member pages and link
  lookups. If that budget is exhausted, Matrix withholds the item's grants.
  Dropbox's file feed omits sharing-only changes. Budget a full traversal
  and per-file ACL requests for each completed feed cycle. An idle feed
  starts that pass immediately. A feed with changes schedules it for the
  next sync. The pass rechecks grants on otherwise unchanged files. A
  change in the worker's stored ACL digest produces
  `AccessChanged` with the observed grants. Lag depends on polling, ACL page
  counts and throttling. There is no fixed propagation bound.
  [Dropbox detecting changes guide](https://docs.dropboxapi.com/dropbox-api/docs/detecting-changes),
  [Dropbox team files guide](https://docs.dropboxapi.com/dropbox-api/docs/team-files),
  [Dropbox sharing visibility](https://docs.dropboxapi.com/dropbox-api/docs/sharing#detecting-shared-links)
- **Bytes and exports.** Downloads request `rev:<revision>` and check the
  file ID, revision, byte count, byte ceiling, and any path returned in
  Dropbox's documented `Dropbox-API-Result` header. The connector
  verifies the file's current location in the configured folder before
  and after downloading a revision. Old revisions remain subject to Dropbox
  retention. It verifies any `content_hash` or `export_hash` supplied with
  the bytes. A download can also use the scoped metadata hash for the same
  revision. The connector uses Dropbox's Preview export endpoint when a
  file advertises DOCX, XLSX, PPTX or PDF. The exported media type is
  recorded on the document. Dropbox exports the current file at the path.
  The connector compares the returned revision with the listed version and
  refuses mismatches before releasing the bytes. A file that disappears
  or is replaced at its listed path during fetch produces a stale-source
  refusal and leaves the page available for replay.
  For Paper files with an eligible advertised export, the connector also
  checks the live `paper_revision`. Dropbox documents getting that revision
  through `files/export`. During listing the connector reads the revision
  from the response header and closes the body stream, adding an export
  request for each eligible Paper file. Paper files offering only Markdown,
  HTML or plain text, legacy Paper outside the file tree, and other files
  with no eligible export fall outside coverage. Enumerated files with no
  eligible export and symlinks are skipped as `unsupported_media`.
  [Dropbox file access guide](https://docs.dropboxapi.com/dropbox-api/docs/file-access), [Paper migration](https://docs.dropboxapi.com/dropbox-api/docs/paper-migration), [Paper revision behavior](https://dropbox.tech/developers/new-paper-endpoints-released-in-preview)

Persist the complete checkpoint only after applying its entire change page.
The checkpoint contains Dropbox's cursor, the current pass position, and the
position within a provider page if Matrix splits the page. It binds the
account, team selection, namespace, folder and provider origins. The cursor
limit is 64 KiB. The connector passes provider cursors back unchanged.
An oversized cursor produces `too_large` and leaves the checkpoint in
place. Replaying a response that still supplies an oversized cursor fails
again. If an enumeration is active, use the
[Matrix pass reset](document-sources.md#full-enumeration-and-cursor-state)
to restart it. Escalate a persistent oversized cursor to the operator.
Inventory size does not increase the cursor size.

The connector retries 429, 500, 502, 503, and 504 responses up to twice
within the operation deadline. It accepts a `Retry-After` delay in seconds
or as an HTTP date. On a 429 without a usable header it reads the structured
body's `error.retry_after`.
A zero delay, including Dropbox's `too_many_write_operations` response, or
an absent delay uses exponential backoff with jitter. If the operation
cannot retry, a rate limit or explicit delay returns a throttled result
with a retry hint from one second to one hour. A vendor delay above one
hour returns that capped hint immediately and causes no in-operation retry.
Unrecovered transient request or ACL failures leave the checkpoint available
for replay. Probe has a 30-second deadline. The sync worker also allows 30
seconds per connector operation. The [refusal registry](../errors.md#document-sync-and-asset-errors)
describes the Matrix codes and its cap on retry hints.
[Dropbox performance guide](https://docs.dropboxapi.com/dropbox-api/docs/performance), [Dropbox error handling](https://docs.dropboxapi.com/dropbox-api/docs/error-handling), [HTTP Retry-After](https://www.rfc-editor.org/rfc/rfc9110.html#section-10.2.3)

## Documentation basis

Checked 4 December 2026 against the Dropbox API v2 reference and published
specifications. The tests use an axum loopback fake with the documented RPC,
binary download, cursor, permission, rate-limit and error shapes. Dropbox's
developer documentation describes account-backed API testing. No official
local Dropbox API emulator was identified.

| API calls | Official reference |
| --- | --- |
| `POST /oauth2/token` | [OAuth token endpoint](https://docs.dropboxapi.com/dropbox-api/docs/get-started/authorization#oauth2token) |
| `POST /2/users/get_current_account` | [Get Current Account](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/users/get-current-account) |
| `POST /2/files/list_folder`, `POST /2/files/list_folder/continue` | [List Folder](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/list-folder), [List Folder Continue](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/list-folder-continue) |
| `POST /2/files/get_metadata` | [Get Metadata](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/get-metadata) |
| `POST /2/files/download`, `POST /2/files/export` | [Download](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/download), [Export](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/files/export), [Files API specification](https://github.com/dropbox/dropbox-api-spec/blob/main/files.stone) |
| `POST /2/sharing/list_file_members`, `POST /2/sharing/list_file_members/continue` | [List File Members](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/sharing/list-file-members), [List File Members Continue](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/sharing/list-file-members-continue) |
| `POST /2/sharing/list_folder_members`, `POST /2/sharing/list_folder_members/continue` | [List Folder Members](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/sharing/list-folder-members), [List Folder Members Continue](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/sharing/list-folder-members-continue) |
| `POST /2/sharing/list_shared_links` | [List Shared Links](https://docs.dropboxapi.com/dropbox-api/api-reference/user-endpoints/sharing/list-shared-links), [Sharing API specification](https://github.com/dropbox/dropbox-api-spec/blob/main/sharing.stone) |

The transport follows Dropbox's [request and response formats](https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/request-response-formats)
and [JSON header encoding](https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/json-encoding).
Download and export integrity checks use Dropbox's
[content-hash algorithm](https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/content-hash).
Dropbox confirms that `include_deleted` controls already-deleted entries at
the start of a listing. New deletions still appear in continuation results.
[Dropbox developer support](https://community.dropbox.com/en/discussion/457381/help-understanding-how-files-list-folder-continue)

## Live validation and registration

**To be validated.** Dropbox is registered in 1.5. Foundation conformance ran
against a local Dropbox HTTP fake.

Use dedicated Dropbox test accounts and a scoped Full Dropbox app configured
as described in [Setup](#setup). Check first sync, incremental changes, rename
and move, permission changes, deletion and throttling.

Verify account and namespace selection in personal Dropbox and Business team
spaces, inherited sharing visibility under real team policies, and recursive
listing at representative scale. Verify which Office or PDF exports Dropbox
advertises for Paper and the cost of the extra export request. The Paper PDF
fixture exercises the condition where Dropbox advertises PDF. Dropbox's Paper
guide documents text-based exports.
