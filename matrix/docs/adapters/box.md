# Box document source

The Box connector reads versioned files from configured folder trees in one Box
enterprise. It reports visible read grants and changes in folder coverage. The
current integration entry point is `BoxSource::new` in
`munarium-matrix-docsource-box`.

## Configure access

1. Create a Box Platform App with **Server Authentication (Client Credentials
   Grant)**. Start with **Read all files and folders stored in Box**
   (`root_readonly`) under Application Scopes. Have the Box administrator
   authorize the app and reauthorize it after any settings change.
2. For a service account, use **App Access Only** where sufficient and supply the
   enterprise ID as the CCG subject. For a managed user, use **App + Enterprise
   Access**, enable **Generate User Access Tokens** and supply the managed user
   ID as the subject. In both cases configure the expected enterprise and user
   IDs. The connector verifies both through `/users/me` on every new bearer.
3. Grant the identity access only to the intended folders. The identity must
   be able to list their children and see the relevant file and folder
   collaborators. Supply the app client ID and a Matrix credential reference
   for the client secret, such as `env:BOX_CLIENT_SECRET`. The caller passes
   Matrix's credential resolver to the constructor. The connector resolves the
   reference on a blocking worker when it obtains a new token.
4. Configure distinct, non-overlapping Box folder IDs. With one root, paths
   are relative to that folder. With multiple roots, the connector prefixes
   each path with its root ID. Include `api.box.com` and Box's documented
   download host `dl.boxcloud.com` in `allowHosts`. The connector follows one download redirect
   over the configured egress policy and sends the redirected request without
   the bearer.

CCG may omit app scopes from the token response. `probe` verifies the
principal, returns scopes Box reports and warns about `root_readwrite` when
present. Verify the effective configuration in the Box Developer Console.
The connector uses GET for source reads and POST for CCG token issuance.
Authentication supports CCG. JWT app authentication is unavailable.

### Example library configuration

Supply these fields to `BoxSource::new` with a resolver for `box-client`.
With Matrix's resolver that name selects `MUNARIUM_MATRIX_SECRET_BOX_CLIENT`.
Set `scope.id` to `box:<enterprise-id>:<user-id>:<scope-hash>`. The hash is
lowercase SHA-256 of the compact JSON array containing `box@0.1.0`,
`https://api.box.com/2.0/`, the client ID, the `ServiceAccount` or `ManagedUser`
subject string and the sorted array of folder IDs. Supply an explicit
[ACL mapping](document-sources.md#map-source-access-to-server-classes).
The 1.5 service has no Box factory to interpret connector-specific YAML.

```rust
let config = BoxConfig {
    client_id: "example-app".into(),
    client_secret_ref: "box-client".into(),
    enterprise_id: "12345".into(),
    user_id: "67890".into(),
    subject: BoxSubject::ServiceAccount,
    folder_ids: vec!["24680".into()],
    allow_hosts: vec!["api.box.com".into(), "dl.boxcloud.com".into()],
};
```

**Download qualification is open.** Box's current scope guide lists
`root_readwrite` as necessary for file downloads. Qualify `root_readonly`
first. If Box requires `root_readwrite`, grant a dedicated service account
only the **Viewer** collaborator role on the target folders. Check direct
and inherited access for any higher role. Box enforces the account's item
permissions alongside the app scope. Viewer prevents editing and uploading
the source files, and Matrix's request path issues content reads only. Live download and Viewer
qualification remain open. [Box API scopes](https://developer.box.com/guides/api-calls/permissions-and-errors/scopes) · [Box collaborator roles](https://support.box.com/hc/en-us/articles/360044196413-Understanding-Collaborator-Permission-Levels)

## Coverage and lag

Full enumeration is authoritative for the configured folder trees. Box's
user `changes` stream is an advisory trigger. Matrix captures the stream tip
before the first enumeration or when a signal starts a new pass, then reads
current metadata and ACLs. User events may be duplicated or reordered. Box
retains them for between two weeks and two months. For a file already known in
the configured scope, an `ITEM_TRASH` event can produce a `Delete` on a feed
page if Box confirms the file is still trashed. The following scan resolves
unconfirmed events, trashed folders and any older activity beyond the sampled
event page. Matrix passes Box markers and stream positions back intact. A Box
error identifying a rejected stream position triggers a fresh baseline.

The connector also reconciles at the first poll at least 15 minutes after a
completed scan, even when the event stream is idle. Matrix records omissions
as pending deletion denials after a complete pass over the configured roots.
A verified file that Matrix cannot ingest, for example under a root-level
`evidence/` path, is reported as seen through a skip. That file's presence
still counts toward a complete pass. An unverified record or an unvisited
folder prevents the pass from establishing deletions by omission. A denied or
failed request leaves the page uncommitted. A root that becomes unreadable
requires operator attention. Box exposes no atomic tree snapshot.
After an incomplete pass, Matrix waits the reconciliation interval of 15
minutes before retrying. The terminal page closes the pass without inferring
deletions. During the back-off the connector returns idle pages and defers event
polling, including trash confirmation. The next eligible poll captures the
stream tip and starts a fresh pass.
Concurrent changes can affect observations across API pages and are revisited
on a later scan. The `changes` stream excludes shared-link revocations.
When no scan is in progress, the next scheduled reconciliation detects a
revocation within 15 minutes plus one worker poll interval and the time to
complete a successful pass. If a pass already read the affected item, add
the remainder of that pass. Failed or incomplete passes extend the lag.

Persist the cursor after applying its whole page. Continue while `more` is
true, including pages that contain no changes. A cursor binds the events
position, reconciliation time and active pass to the configured source. The
pass keeps a depth-first stack of up to 100 folder frames and resumes at the
saved position. The running connector caches up to 8 MiB of raw listing
responses and parses each cached response when it resumes that page. On
reopen or a cache miss it rereads the page. Matrix keeps prior paths, versions
and grant digests in its worker inventory. Renames within scope retain the
Box file ID and surface as `Moved`.

Each folder can restart once per pass in response to a rejected marker, a
changed item order on replay, or a marker over 8 KiB after JSON escaping. A second
restart condition leaves that folder's remaining entries for the next pass.
If the whole checkpoint exceeds 64 KiB, the connector drops the deepest
folder frames until it fits and keeps the earlier paging positions. These
recoveries leave the pass incomplete, so it cannot establish deletions by
omission. An advisory event position that exceeds its budget is discarded,
and the next scheduled pass starts from the stream tip.
[How Matrix commits enumeration passes](document-sources.md#full-enumeration-and-cursor-state)

The connector pins `GET /files/{id}/content` to the listed
`file_version.id` and verifies Box's SHA-1 checksum and the listed length
against the complete response. SHA-1 serves as Box's content checksum.
The Box version ID is the source pin. Before and after downloading, Matrix
checks the file's current ancestry and active status. It preserves original
bytes and labels known document extensions on the reference. Other binary
files use `application/octet-stream`. Web links, Box Notes and other
recognized Box-native markers are reported as unsupported coverage. The
connector has no native Office or PDF export path.

## Access grants

Matrix records the file owner and visible accepted, unexpired collaborations
that permit downloads. It uses Box login addresses for users and Box IDs for
groups. Inactive users, pending invitations, upload-only and preview-only
roles do not contribute grants. The scan reuses ancestor metadata and
collaborations within a pass. Group membership and ancestor grants above
the configured root are outside coverage. A collaboration listed against a
different item contributes only if its originating folder is read separately
within scope.

Box `open`, `company` and `collaborators` links are distinct `Link`
principals under the prefixes `box:open:`, `box:company:` and
`box:collaborators:`. They represent the effective Box link audience and
must be matched to link possession and the applicable audience. The
company audience is defined by Box for that link. The
connector hashes the link URL for its identifier and excludes the URL itself,
password-protected, expired or one-time-passcode links, and links without
effective download permission. Box's `is_accessible_via_shared_link` is a
single flag for a direct file link or an ancestor folder link. Matrix uses
it to decide whether to carry in-scope folder links. The flag cannot identify
which ancestor link gives access. A changed grant set, including removal,
produces `AccessChanged`. When the same observation changes the path, `Moved`
carries the new version and grants together.

Coverage is limited to the grants the service account or managed user can see.
Box policies such as hidden collaborators, group membership, external sharing
restrictions and Box Shield can further limit effective access. A connector
change reports an observation to Matrix. Retention and retrieval enforcement
for earlier copies depend on the receiving integration.

When the connector verifies that a Box file is active and in scope but rejects
it as `Invalid`, it asks the worker to retire the prior upload. The worker
records the file as seen, clears the upload binding and grant digest, and
queues an `acl_removed` denial if the file had a prior upload. Unverified
records produce ordinary skips. An operator applies pending denials in Server.
[Apply pending denials](document-sources.md#sync-and-apply-pending-denials)

## Throttling

The Box probe has a 30-second deadline. Listing and content reads use the
caller's `DocLimits`. See [document sync refusals](../errors.md#document-sync-and-asset-errors)
for errors surfaced by the worker.

Box's general API limit is 1,000 requests per minute per user. HTTP 429,
server errors and unready downloads honor `Retry-After` in seconds or
HTTP-date form. A missing or unusable header falls back to bounded
exponential backoff with jitter. An HTTP 202 rechecks scope before retrying
the original version-pinned request. The connector returns a retry delay
when it cannot wait on a throttled request. Each download
enforces the caller's byte limit and verifies the Box version and checksum
even when the response omits `Content-Length` or `Content-Type`.

## Live validation and registration

**To be validated.** Foundation conformance ran against a local Box HTTP
fake. Box ships as a reviewed library in 1.5. Built-in registration waits for
live validation.

Use a dedicated Box enterprise test tenant or developer sandbox and an
administrator-authorized Platform App with Client Credentials Grant. Start
with `root_readonly` and confirm the download requirements described above.
Run a first sync, incremental changes, rename and move, permission changes,
deletion and throttling. [Box developer sandboxes](https://developer.box.com/guides/getting-started/sandbox)

## Documentation basis

Box references checked **2026-12-03**.

| Call or behavior | Box documentation |
| --- | --- |
| `POST /oauth2/token` with CCG subject and secret | [CCG setup and grant examples](https://developer.box.com/guides/authentication/client-credentials/client-credentials-setup), [request access token](https://developer.box.com/reference/post-oauth2-token), [token lifetime](https://developer.box.com/guides/security) |
| `GET /2.0/users/me` with `fields=id,enterprise` | [Get current user](https://developer.box.com/reference/get-users-me) |
| `GET /2.0/events` with `stream_type=changes` and `stream_position` | [List events](https://developer.box.com/reference/get-events), [get user events](https://developer.box.com/guides/events/user-events/for-user) |
| `GET /2.0/files/{id}/trash` to confirm `ITEM_TRASH` for a known file ID | [Get trashed file](https://developer.box.com/reference/get-files-id-trash) |
| `GET /2.0/folders/{id}`, `GET /2.0/folders/{id}/items` | [Get folder information](https://developer.box.com/reference/get-folders-id), [list folder items](https://developer.box.com/reference/get-folders-id-items), [marker pagination](https://developer.box.com/guides/api-calls/pagination/marker-based) |
| `GET /2.0/files/{id}` and file fields used in list responses | [Get file information](https://developer.box.com/reference/get-files-id), [file resources](https://developer.box.com/reference/files-resources), [web link resources](https://developer.box.com/reference/web-links-resources) |
| `GET /2.0/files/{id}/collaborations`, `GET /2.0/folders/{id}/collaborations` | [File collaborations](https://developer.box.com/reference/get-files-id-collaborations), [folder collaborations](https://developer.box.com/reference/get-folders-id-collaborations), [collaboration resources](https://developer.box.com/reference/user-collaborations-resources), [collaborator roles](https://support.box.com/hc/en-us/articles/360044196413-Understanding-Collaborator-Permission-Levels) |
| Inheritance and shared-link audiences | [Item permissions](https://support.box.com/hc/en-us/articles/360043697254-Understanding-Item-Permissions), [shared-link access and roles](https://support.box.com/hc/en-us/articles/360043697094-Creating-Shared-Links) |
| Box formats excluded by Matrix | [Box Notes format](https://support.box.com/hc/en-us/articles/360043694074-Box-Notes-Frequently-Asked-Questions), [Box Extract input extension spellings](https://support.box.com/hc/en-us/articles/53715954102163-Expanded-file-support-for-Custom-Extract-Agents-in-Box-Extract) |
| `GET /2.0/files/{id}/content?version={version}`, redirect and retry | [Download API](https://developer.box.com/reference/get-files-id-content), [download a version](https://developer.box.com/guides/downloads/file-version), [download guide](https://developer.box.com/guides/downloads/file), [Box SDK retry configuration](https://github.com/box/box-node-sdk/blob/main/docs/configuration.md), [common errors](https://developer.box.com/guides/api-calls/permissions-and-errors/common-errors), [rate limits](https://developer.box.com/guides/api-calls/permissions-and-errors/rate-limits) |

The collaboration references list `marker` and describe `usemarker` in
its field text, but omit `usemarker` from the supported query parameters for
these endpoints. The connector and fake use the documented query parameters
and the marker-shaped response. Confirm that choice during live qualification.
