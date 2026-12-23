# Google Drive document source

The Google Drive connector reads a My Drive folder tree or an entire shared
drive using Drive API v3. It verifies binary downloads against Drive's
checksums and reports file moves, deletions and changes to readable principals.
This crate exposes a `GoogleDrive::new(DriveConfig)` constructor for Matrix
integration.

## Set up the reader

1. Enable Drive API v3. Give a dedicated reader access to the My Drive folder
   or shared drive and verify that it can list the permissions and download the
   files you expect Matrix to read. Listing detailed permissions requires a
   Drive `writer`, `fileOrganizer`, `organizer`, or `owner` role. Pair that
   role with the connector's read-only OAuth scope. A shared-drive feed requires
   membership in that drive. For coverage of limited-access folders across a
   shared drive, use an `organizer` identity.
2. Configure `DriveRoot::MyDriveFolder` with the concrete folder ID or
   `DriveRoot::SharedDrive` with the shared drive ID. Set
   `expected_permission_id` to the reader's `user.permissionId` from Drive
   `about.get`. Matrix verifies it whenever it obtains a Drive token. A
   mismatch stops the page before it can enumerate files.
3. Choose an authentication mode and include `www.googleapis.com` and the
   applicable credential hosts below in `allowHosts`. The connector checks
   every request, disables proxies and refuses redirects.

| Authentication | Configuration | Additional allowed hosts |
| --- | --- | --- |
| Service account | Provide the service account email and a PKCS#8 PEM key through `env:NAME`, `file:PATH` or a named `MUNARIUM_MATRIX_SECRET_<NAME>` reference. The connector signs an RS256 bearer assertion. An optional delegated subject requires a Google Workspace administrator to authorize domain-wide delegation for that account and scope. | `oauth2.googleapis.com` |
| Compute Engine metadata | Attach a service account with the chosen Drive scope available to the VM. The connector requests a downscoped token with `enforce_scopes=true`. | `metadata.google.internal`, optionally `169.254.169.254` |
| GKE metadata | Run with Workload Identity Federation and an IAM service account identity. Grant that identity `iam.serviceAccounts.getAccessToken` on the named Drive reader and enable the IAM Service Account Credentials API. The metadata token goes to the IAM Credentials API, which issues a token with the chosen Drive scope. | `metadata.google.internal`, optionally `169.254.169.254`, and `iamcredentials.googleapis.com` |
| Cloud Run metadata | Assign a Cloud Run service identity and grant it `iam.serviceAccounts.getAccessToken` on the named Drive reader. Enable the IAM Service Account Credentials API. The connector exchanges the metadata token for a token scoped to Drive. | `metadata.google.internal`, `iamcredentials.googleapis.com` |
| Workload Identity Federation | Configure an OIDC workload identity pool provider and grant its principal `roles/iam.workloadIdentityUser` on the Drive reader. Enable the Security Token Service and IAM Service Account Credentials APIs. Provide the full provider resource name and a secret reference to a projected JWT. The connector reads the current token on refresh, exchanges it for an IAM-scoped token, and uses that token to obtain the chosen Drive scope. | `sts.googleapis.com`, `iamcredentials.googleapis.com` |

Use `https://www.googleapis.com/auth/drive.readonly` (`DriveAccess::Content`)
for metadata, permissions and content. Use
`https://www.googleapis.com/auth/drive.metadata.readonly` (`MetadataOnly`)
to list changes and permissions without content fetches. Google classifies both
as restricted scopes. Metadata authentication uses fixed token routes with
`Metadata-Flavor: Google`. Compute Engine and GKE can fall back to the IPv4
address when the hostname is unreachable and the address is allowed.
Metadata and federated credentials used to impersonate a reader go only to
the IAM Credentials API. The connector refreshes cached Drive tokens with
60 seconds or less remaining.

### Example library configuration

The 1.5 service has no Google Drive factory to interpret connector-specific
YAML. Pass these fields to `GoogleDrive::new` and pair the connector with the
common document asset fields, including the matching `scope.id` and an
explicit [ACL mapping](document-sources.md#map-source-access-to-server-classes).
The example scope ID is `gdrive:my:1234567890:exampleFolder`. Use `shared`
and the drive ID for a shared drive. In each ID component, encode `%` as
`%25` and `:` as `%3A`.

```rust
let config = DriveConfig {
    root: DriveRoot::MyDriveFolder { folder_id: "exampleFolder".into() },
    expected_permission_id: "1234567890".into(),
    access: DriveAccess::Content,
    auth: DriveAuth::ServiceAccount {
        client_email: "matrix-reader@example-project.iam.gserviceaccount.com".into(),
        private_key_ref: "file:/run/secrets/drive-key.pem".into(),
        delegated_subject: None,
    },
    allow_hosts: vec!["www.googleapis.com".into(), "oauth2.googleapis.com".into()],
};
```

## Coverage and lag

- **Scope and checkpoints.** The connector obtains a start page token before
  listing the folder tree. It then polls the user or shared-drive change log
  from the checkpoint. The 64 KiB cursor stores the source binding, Drive page
  tokens, the enumeration pass ID and a depth-first stack of folder paging
  positions. Drive page tokens are passed back intact as parameter values.
  Matrix commits the cursor with each applied page and supplies the prior
  path, version and grant digest through its known-document lookup. A pass
  resumes with the same ID after interruption. The connector requests folder
  listings by name and checks the ordered page before resuming an offset.
  A changed listing page or rejected folder page token can restart a pass
  at most twice. Matrix replaces the active pass with a fresh visit epoch
  and infers no deletions from the old pass. A sync run can replace one pass
  carried over from an earlier run. If Drive needs to restart a pass opened
  during the current run, Matrix returns `invalid_asset` and keeps the last
  committed checkpoint. The next sync can replace that pass.
  The cursor records which folder pages caused those restarts. If the same
  page causes another failure or the pass exhausts the restart budget,
  the connector returns `unavailable` and retains the preceding checkpoint.
  Matrix can retry it when the listing stabilizes. A persistent refusal can
  require operator reconciliation.
  If Drive rejects a change token with HTTP 404 or 410, the connector
  gets a new start token before starting a new pass. Polling resumes from
  the saved feed position on the next sync after a pass completes.
  Format-4 checkpoints preserve their feed token. An unfinished format-4
  scan also replaces its active pass before using the page checks in
  format 5.
- **Deletion and moves.** Removed, trashed and out-of-scope items previously
  applied to the inventory produce deletions. A removal can mean loss of access
  for the reader. Scoped folder changes trigger a fresh enumeration,
  including populated folder removals from the configured shared-drive
  feed.
  During a pass the connector reports changed items, skips with stable IDs
  and the IDs of unchanged items. Matrix queues deletion denials for omitted
  items only after completing the pass. A rename retains the Drive file ID.
  Folder listings reflect the live tree, and the feed starts at the token
  captured before the baseline. Polling, vendor delay and page
  backlog determine when changes arrive. If the reader loses feed access,
  restoring access or operator reconciliation is needed to confirm removals.
  See [full enumeration and cursor state](document-sources.md#full-enumeration-and-cursor-state).
- **Periodic reconciliation.** The next full pass catches descendants of a
  folder moved outside the configured My Drive tree or removed from a shared
  drive when the feed supplies only its ID. The default connector
  configuration uses a fixed 24-hour interval for both scope types. An
  embedding Rust application can override the interval through
  `GoogleDrive::with_reconciliation_interval`.
  Matrix measures the interval from the start of the last full
  pass and starts a due pass after reading a feed page. Existing feed
  checkpoints without a schedule start the timer on their first poll after
  upgrade. The interval bounds the scheduled detection delay. Actual deletion
  denials also depend on when sync runs and how long a successful pass takes.
- **Permissions.** The connector reads `permissions.list` per item and uses
  the shared-drive details supplied by Drive for direct and inherited
  grants. It distinguishes users, groups, discoverable `anyone` grants,
  public links and domain links. User and group IDs use the email address
  when Drive supplies it and the opaque permission ID otherwise. Domain
  links use the domain name and include grants where Drive omits
  `allowFileDiscovery`. Link IDs carry no sharing URL. A discoverable domain
  grant or an unusable permission row leaves the item's ACL unproved. The
  connector counts each such row by reason and supplies an empty grant set
  so Matrix can retire any previous mapped class. Group membership and changes
  in external identity directories are outside this feed. Expired, deleted
  and view-only grants are omitted on observation. A changed grant digest
  produces an access change on the feed. When the path also changes, the
  move carries the current grants. During enumeration a fresh observation
  carries the current grants for worker reconciliation. ACL
  observations depend on the reader's visibility, Drive's propagation, and the
  same polling and backlog as deletions. There is no measured bound for
  denial or ACL lag. A pending owner contributes only a confirmed read-capable
  non-owner grant. A denied permission request records a `denied` coverage
  gap and supplies no document to authorize. Denied coverage retains the
  preceding checkpoint on both listing APIs, during scans and feed reads.
  Transient permission failures fail the page for replay.
- **Sparse records.** A sparse feed record or an unusable document with
  a verified ID can be skipped. During a pass, an in-corpus document with
  several parents including the listed folder is a named skip. A row that
  cannot identify the observed item or establish whether there is a subtree
  prevents the worker's enumeration from completing.
- **Folders and shortcuts.** Folders establish the relative path. Shortcut
  targets are never traversed. Other unsupported native media and invalid
  document path components are reported as coverage gaps. The scan supports
  32 folder levels including the root. A deeper tree returns `too_large`
  before Matrix can infer any deletion. A folder the reader cannot list,
  including a limited-access folder, reports `denied` and prevents completion.
  Probing a visible root with denied listing returns `denied`.
  Drive allows siblings with the same name, so the file ID is the stable key
  when display paths collide.
- **Content and version.** For binary files, `files.get?alt=media` returns
  bytes that must match Drive's SHA-256 checksum or MD5 fallback. Binary
  versions use that checksum and the head revision when Drive supplies one.
  The connector checks ancestry and version before and after the read.
  `files.export` serves Docs as DOCX, Sheets as XLSX and Slides as PPTX.
  The connector checks the native file version before and after exporting
  and refuses a changed version. This is a check around the export because
  Drive supplies no revision selector in `files.export`.
  Matrix records the source file ID, pinned version, Google MIME type,
  Office export MIME type and connector version with each committed export,
  including after a move or access change. Operators can read these fields
  through the [Matrix management status API](document-sources.md#record-derived-content-provenance).
  Drive validates export provenance before listing or fetching native
  content. A native item with an oversized or credential-shaped provenance
  field is skipped while the pass continues.
  The connector skips native files whose reported source size exceeds 10 MiB
  before making an export request. The final export length can differ from
  the source size. The response remains subject to the 10 MiB connector
  ceiling and caller's byte limit.
- **Retries.** The connector retries HTTP 429, Drive's HTTP 403
  `rateLimitExceeded` and `userRateLimitExceeded`, and HTTP 500, 502, 503
  and 504. It uses bounded exponential backoff with jitter, respects longer
  `Retry-After` values within the operation's budget, and reports a typed
  throttle when it cannot wait. A Drive HTTP 401 permits one token refresh
  and identity check.

Probe has a 15-second deadline. Listing and content reads use the operation
budget supplied by the caller. See [document sync refusals](../errors.md#document-sync-and-asset-errors)
for the worker's error codes.

## Live validation and registration

**To be validated.** Foundation conformance ran against a local Drive HTTP
fake. Google Drive ships as a reviewed library in 1.5. Built-in registration
waits for live validation.

Use a dedicated Google Workspace test tenant with a My Drive folder and a
shared drive. Enable Drive API v3 in a Google Cloud project and register a
service account with `https://www.googleapis.com/auth/drive.readonly`. If using
delegation, authorize that scope in Workspace for the test reader. Run a first
sync, incremental changes, rename and move, permission changes, deletion and
throttling for both scope types.

Qualify folder moves within My Drive and across shared drives, especially
whether a move produces entries for descendants and whether a removal
includes the current file resource. The periodic pass checks the configured
tree for descendants omitted by either feed.

Qualify listing and recovery while folders are renamed, added, or removed
across Drive page boundaries. Drive's pagination describes a live listing.
A replayed page is checked before resuming, and the feed provides subsequent
changes from its checkpoint.

## Documentation basis

Google's official sources were checked on 3 December 2026. The file-list,
file, permissions and changes references were rechecked on 4 December 2026.

| API or behavior | Official source |
| --- | --- |
| Drive reader identity and the fields mask | [about.get](https://developers.google.com/workspace/drive/api/reference/rest/v3/about/get), [About resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/about) |
| Folder listing, filtering, paging and shared-drive flags | [files.list](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/list), [Search files](https://developers.google.com/workspace/drive/api/guides/search-files), [Query terms](https://developers.google.com/workspace/drive/api/guides/ref-search-terms), [Shared drive support](https://developers.google.com/workspace/drive/api/guides/enable-shareddrives) |
| File metadata, version, digests and blob content | [files.get](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/get), [File resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/files), [Download and export](https://developers.google.com/workspace/drive/api/guides/manage-downloads) |
| Native Office formats, bytes and export ceiling | [files.export](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/export), [Export formats](https://developers.google.com/workspace/drive/api/guides/ref-export-formats) |
| Start token, incremental pages and removals | [changes.getStartPageToken](https://developers.google.com/workspace/drive/api/reference/rest/v3/changes/getStartPageToken), [changes.list](https://developers.google.com/workspace/drive/api/reference/rest/v3/changes/list), [Change resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/changes), [Track changes](https://developers.google.com/workspace/drive/api/guides/about-changes) |
| Per-item permissions, inherited details and read roles | [permissions.list](https://developers.google.com/workspace/drive/api/reference/rest/v3/permissions/list), [Permission resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/permissions), [Roles and permissions](https://developers.google.com/workspace/drive/api/guides/ref-roles), [Shared drives](https://developers.google.com/workspace/drive/api/guides/about-shareddrives), [Limited-access folders](https://developers.google.com/workspace/drive/api/guides/limited-expansive-access) |
| Service account JWT exchange and Drive scopes | [OAuth service accounts](https://developers.google.com/identity/protocols/oauth2/service-account), [Drive scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth) |
| Compute Engine, GKE and Cloud Run token paths | [VM metadata](https://docs.cloud.google.com/compute/docs/metadata/querying-metadata), [GKE Workload Identity Federation](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/workload-identity), [Cloud Run runtime contract](https://docs.cloud.google.com/run/docs/container-contract), [Cloud Run service identity](https://docs.cloud.google.com/run/docs/securing/service-identity) |
| OIDC token exchange and the IAM scope exchange | [Workload Identity Federation](https://docs.cloud.google.com/iam/docs/workload-identity-federation-with-other-providers), [Security Token Service token](https://docs.cloud.google.com/iam/docs/reference/sts/rest/v1/TopLevel/token), [generateAccessToken](https://docs.cloud.google.com/iam/docs/reference/credentials/rest/v1/projects.serviceAccounts/generateAccessToken) |
| Drive error bodies, transient statuses and backoff | [Resolve errors](https://developers.google.com/workspace/drive/api/guides/handle-errors), [Drive API quotas](https://developers.google.com/workspace/drive/api/guides/quotas) |

Google documents the export size limit and the connector also recognizes the
legacy `exportSizeLimitExceeded` reason in a Drive error envelope. The
current error reference did not verify that specific reason. The independent
response byte limit applies regardless of the reason.
