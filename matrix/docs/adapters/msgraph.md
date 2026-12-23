# SharePoint Online and OneDrive

The `munarium-matrix-docsource-msgraph` crate reads files from Microsoft Graph
v1.0 in the public cloud. Its `GraphSource` constructor accepts `sharepoint` or
`onedrive`. It emits document references and reads original file bytes,
including Office formats. The crate implements the Matrix document-source
worker interface.

## Set up the source

1. Supply your Entra tenant ID and one scope. For SharePoint, use the canonical
   Graph site ID to cover its visible document libraries, or supply a drive ID.
   For OneDrive for Business, supply the user's drive ID. Add a folder item ID
   to a drive scope to cover that folder's descendants. The connector scans the
   containing drive's delta feed so it can detect moves into and out of scope.
   It reads drive metadata outside that folder to resolve ancestry. Permission
   and content calls for files require in-scope membership. Set the Matrix
   asset's `scope.id` to the value returned by `GraphSource::scope_id()`.
2. Grant the application read access. Prefer the Microsoft Graph application
   permission `Sites.Selected` with a `read` assignment on the selected site
   collection. The administrator makes that assignment outside Matrix. The
   endpoint reference tables document `Files.Read.All` for drive reads and
   `Sites.Read.All` as a broader alternative. Those permissions extend beyond
   the configured Matrix scope. The compatibility of `Sites.Selected` with
   each endpoint in this connector and with a given user's OneDrive site
   requires tenant qualification. The whole-drive scan requires read coverage
   across the drive even when Matrix publishes a single folder.
3. Choose an application credential. Prefer `Auth::Certificate` with a DER
   X.509 certificate registered in Entra and a mounted RSA PKCS#8 DER key.
   `Auth::ClientSecret` reads the secret from a named environment variable or
   mounted file. `Auth::WorkloadIdentity` reads a federated assertion from a
   rotating file or an environment reference, using the issuer, subject and
   audience configured in Entra. `Auth::ManagedIdentity` uses the platform's
   `IDENTITY_ENDPOINT` and rotating `IDENTITY_HEADER` on Azure Container Apps
   and App Service. When both variables are absent it uses Azure VM IMDS.
   Supply a client ID to select a user-assigned identity and configure the
   site or drive that identity should read. Microsoft Graph authenticates the
   access token, which can be opaque. Matrix accepts opaque and claimless tokens.
   A readable JWT `tid` mismatch causes refusal as a best-effort consistency
   check. Microsoft does not guarantee that claim for Graph tokens. The configured
   site or drive remains the source binding. Use `.default` for the Graph
   resource through Entra and assign only read-only roles.
4. Set `allowHosts` to the exact required hosts. Include `graph.microsoft.com`,
   `login.microsoftonline.com` for Entra token exchange, and the tenant's actual
   content download hosts. For hosted managed identity include the local host
   from `IDENTITY_ENDPOINT`. For VM managed identity include `169.254.169.254`.
   Client secrets and assertions go only to Entra. Matrix checks Graph paging
   links against the Graph origin and configured resource before following the
   vendor's path and query intact. Site listings stay at the site's drives
   collection, permission and children pages stay with the same item and
   collection, and delta links stay within the drive. Matrix accepts
   parenthesized OData item keys on permission and children continuations
   for that same item. Matrix refuses paging links with userinfo or dot segments.
   It follows the Graph content redirect without a bearer token and refuses
   other redirects.

### Example library configuration

The 1.5 service has no Graph factory to interpret connector-specific YAML.
Pass these fields to `GraphSource::new`. Supply the Entra tenant and app IDs
as `Uuid`s and add the actual tenant download hosts to the list. Use the
connector's `scope_id()` and an explicit [ACL mapping](document-sources.md#map-source-access-to-server-classes)
in the document asset.

```rust
let config = Config {
    kind: Kind::OneDrive,
    tenant_id,
    scope: Scope::Drive { drive_id: "exampleDrive".into(), folder_id: None },
    auth: Auth::ClientSecret {
        client_id,
        secret: SecretRef::Environment("MUNARIUM_MATRIX_SECRET_GRAPH_CLIENT".into()),
    },
    allow_hosts: vec!["graph.microsoft.com".into(), "login.microsoftonline.com".into()],
};
```

## Security notes

Read-only posture rests on the operator's Entra role and site-grant configuration.
Probe verifies that the configured identity can read the scope. It cannot prove
its effective Graph roles or whether its site grants also permit writes.

Hosted managed identity has a cleartext HTTP exception for the platform-provided
`IDENTITY_ENDPOINT` on private, link-local or loopback hosts explicitly listed in
`allowHosts`. Matrix sends `X-IDENTITY-HEADER` only to that token endpoint and
refuses redirects. The VM IMDS exception is limited to its fixed endpoint.

## Change, content and access coverage

Graph delta returns the latest state it reports for an item. Matrix checkpoints
site library discovery and processes Graph pages in bounded batches. The
cursor stores each drive's vendor position, a pass ID during enumeration,
and a depth-bounded traversal position during a folder refresh. A partially
processed vendor page is retrieved again and checked before resuming at its
saved offset. Matrix stores document paths, versions and ACL digests in its
database. Cursor size stays independent of document count. If an incremental
folder refresh would exceed 128 levels or the 64 KiB cursor budget, Matrix
restarts with a flat drive delta enumeration. The cursor limit still applies
to the combined vendor positions for the configured drives. An older connector
cursor for the same scope starts a new baseline.

The first sync and recovery from a Graph `410 Gone` enumerate the entire
configured scope. A change to the visible library set or a folder tombstone
whose descendants Graph may have omitted also starts a replacement pass.
Graph may repeat an item on later pages. If a later tombstone confirms that
an item already counted in the pass may have disappeared, Matrix abandons
that pass and starts a fresh one from the drive roots. Replacement passes
ignore repeated tombstones that already triggered recovery unless Graph
subsequently confirms the item is live. After three consecutive restarts
without a completed pass, the next restart returns `unavailable` and logs
the fixed reason `msgraph_enumeration_restart_limit`.
During folder-scoped enumeration, a verified move out can also invalidate
earlier observations. A confirmed move out restarts the pass when it
invalidates a visit committed in the current pass or observed while building
the current page. Earlier passes' visit marks do not count, so a rescan can
finish while omitting items that were already outside the selected folder.
Checking descendants can add paged Graph reads for folders outside the
selected folder. A replacement pass skips recursive inspection of an
outside tree already recorded during recovery, including descendants Graph
lists separately. If visit tracking is unavailable, Matrix can continue when
the item lookup confirms there is no present item that could carry a visit
mark. An unresolved visit returns `unavailable` at the saved checkpoint
without consuming the restart budget. A later run can retry that page
once visit tracking is available.
When a restart replaces an active pass, the connector names that pass as
superseded on the replacement's opening page. Matrix drops the old pass and
starts a fresh visit epoch automatically. Each sync run can replace one pass
carried over from an earlier run. If Graph requests a replacement after
the current run opened a pass, Matrix keeps the saved cursor so the next
sync run can replace it.
Matrix can infer deletions only after every drive in that pass has supplied a
terminal delta link. Changed items and skips count as observations. Unchanged
items contribute only their IDs. On incremental feed pages, the connector
emits explicit deletions for confirmed file tombstones and known files that
move out of the configured folder. For a folder scope, a file tombstone needs
a matching item already known to Matrix. An unknown tombstone without a
file or folder facet starts a replacement pass. Graph gives no prior parent
to establish whether a moved folder had descendants in scope.
A removal from coverage can reflect lost
visibility. Detection lag depends on Graph publication, the poll schedule
and, for omission-based deletions, successful completion of a pass. Applying
the denial to Server is an operator action.

Files use drive and item IDs for stable identity within a drive. A transfer to
another drive appears as a removal and a new file. Matrix resolves parent IDs
into relative paths and emits moves with the same ID when those paths change.
A move carries the current version and full observed grant set. Site-wide paths
start with the drive ID to distinguish libraries with identical paths. Shortcuts
to other drives, packages such as OneNote, and items with unusable paths or
media types are outside byte coverage. The connector emits coverage skips
for unusable paths and media types. A missing version tag produces a
`version_changed` refusal in the worker. Neither condition establishes
deletion. The connector provides no format exports.

Each `DocumentRef` records the Graph eTag, with cTag as a fallback. Microsoft
documents a `302` and `If-None-Match` for `/content`. Matrix checks both tags
before and after downloading the bytes and refuses a change as `version_changed`.
It verifies Graph's `file.hashes.quickXorHash` when returned. It also checks a
supplied `sha256Hash`, which Microsoft lists as unsupported. A strong download
ETag adds a check when Matrix recognizes it as the same Graph tag or as a
revision of that file's eTag or cTag. Matrix accepts missing or unfamiliar
download ETags when the metadata and available checksums agree. With no
checksum, verification rests on metadata reads around the download. Those reads
cannot establish an atomic snapshot. The precise download headers still need
live-tenant qualification. Matrix checks the byte limit over the entire
response and rechecks folder membership after a folder-scoped download.

For changed files, Matrix reads every page of visible sharing permissions and
emits `AccessChanged` when that visible grant set changes. Returned user and
group grants retain their principal kinds. Anonymous, organization and named
recipient links remain link principals, distinguished by scope and permission
ID. Named-recipient link identities include a fingerprint of the sorted
recipients, so revoking a recipient changes the reported ACL while retaining
the link requirement. A missing scope or type produces an `unclassified` link
principal. The foundation worker treats items with Link principals as unmapped
for materialization, including items with an unclassified link. A permission
without a readable role produces no grant. A missing or null `preventsDownload`
supplies no explicit restriction. Link principals require proof of their access conditions. Existing-access
links grant nothing new, and Matrix excludes links marked download-blocked.
Matrix discards share URLs and tokens. It does not expand groups.

ACL coverage is best effort with unbounded lag. Graph may include inherited
sharing permissions. SharePoint and OneDrive for Business do not reliably
identify their origin, and nonowners can see only permissions that apply to
the caller. Matrix does not reconstruct effective
site, library or group entitlements from that partial view. Microsoft documents
sharing-change delta headers with permission processing that requires
`Sites.FullControl.All`. Matrix omits those headers and re-reads permissions
for changed items and descendants of a changed folder. ACL-only changes,
expiries and directory membership changes can remain invisible until a later
item refresh or full enumeration. A partial ACL page fails the whole Matrix
page. The downstream worker needs an authorized retention and retrieval policy
to apply denial events to historical copies.

Each changed file costs one Graph metadata request, one or more permission
requests for an in-scope file, and a metadata request per ancestor absent
from the current batch's cache. A folder rename or move pages through the
folder's children and re-reads its descendant files. These calls set sync
throughput and count against Graph throttling
limits. Fetching bytes adds a metadata request, the content request and its
redirect, and a post-download metadata check.

Probe has a 30-second deadline. Sync operations use the caller's `DocLimits`.
Graph and content requests honor `Retry-After` on 429, 503 and 509. Matrix returns a
typed throttling refusal with the requested delay when the retry budget cannot
accommodate it. Graph 401 triggers one credential refresh. VM IMDS retries 404,
410, 429, 5xx and request timeouts. The library allows three retries by default.
Each IMDS attempt is capped at two seconds and exponential backoff starts at
one second, within the overall deadline and retry budget. Microsoft documents
an IMDS update window of up to 70 seconds after a 410, which can outlast that
budget. Exhausted IMDS 404 and 410 retries return `source_unavailable` through
the worker. See [document sync refusals](../errors.md#document-sync-and-asset-errors).
Requests use the `NONISV|Munarium|Matrix/<version>` user agent.

## Live validation and registration

**To be validated.** Foundation conformance and Graph protocol tests ran
against a local Graph HTTP fake. SharePoint and OneDrive ship as reviewed
libraries in 1.5. Built-in registration waits for live validation.

Use a dedicated Microsoft 365 tenant with SharePoint Online and a OneDrive for
Business work account. Register an Entra app for Microsoft Graph with admin
consent. Test `Sites.Selected` with a `read` grant on the test site and confirm
coverage on both workloads. The documented broader application permissions
are `Files.Read.All` and `Sites.Read.All`. Run a first sync, incremental
changes, rename and move, permission changes, deletion and throttling on both.
Confirm what Graph returns for continuation and tombstones during concurrent
changes. [Microsoft Graph selected permissions](https://learn.microsoft.com/en-us/graph/permissions-selected-overview)

## Documentation basis

Checked against Microsoft Learn on 3 December 2026. Delta and OData paging
behavior checked again on 4 December 2026.

| Calls and behavior | Reference |
|---|---|
| `GET /sites/{site-id}/drives`, paging, and OData key forms | [List available drives](https://learn.microsoft.com/en-us/graph/api/drive-list?view=graph-rest-1.0), [Site IDs](https://learn.microsoft.com/en-us/graph/api/resources/site?view=graph-rest-1.0), [Microsoft Graph paging](https://learn.microsoft.com/en-us/graph/paging), [OData entity routing](https://learn.microsoft.com/en-us/odata/webapi-8/fundamentals/entity-routing) |
| `GET /drives/{drive-id}/root/delta`, opaque next and delta links, `deleted`, 410 recovery, and permission delta headers | [Drive item delta](https://learn.microsoft.com/en-us/graph/api/driveitem-delta?view=graph-rest-1.0), [Delta query](https://learn.microsoft.com/en-us/graph/delta-query-overview), [Deleted facet](https://learn.microsoft.com/en-us/graph/api/resources/deleted?view=graph-rest-1.0), [OneDrive and SharePoint errors](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/errors?view=odsp-graph-online) |
| `GET /drives/{drive-id}/items/{item-id}` and `/root`, metadata, file and folder facets and ancestry | [Get driveItem](https://learn.microsoft.com/en-us/graph/api/driveitem-get?view=graph-rest-1.0), [Drive item resource](https://learn.microsoft.com/en-us/graph/api/resources/driveitem?view=graph-rest-1.0), [Item reference](https://learn.microsoft.com/en-us/graph/api/resources/itemreference?view=graph-rest-1.0) |
| `GET /drives/{drive-id}/items/{item-id}/children` and children paging for folders reported by delta | [List children of a driveItem](https://learn.microsoft.com/en-us/graph/api/driveitem-list-children?view=graph-rest-1.0) |
| `GET /drives/{drive-id}/items/{item-id}/content`, unauthenticated GET of its redirect, and file checksums | [Download drive item content](https://learn.microsoft.com/en-us/graph/api/driveitem-get-content?view=graph-rest-1.0), [File hashes](https://learn.microsoft.com/en-us/graph/api/resources/hashes?view=graph-rest-1.0), [QuickXorHash](https://learn.microsoft.com/en-us/onedrive/developer/code-snippets/quickxorhash?view=odsp-graph-online) |
| `GET /drives/{drive-id}/items/{item-id}/permissions`, roles, identities and link conditions | [List sharing permissions](https://learn.microsoft.com/en-us/graph/api/driveitem-list-permissions?view=graph-rest-1.0), [Permission](https://learn.microsoft.com/en-us/graph/api/resources/permission?view=graph-rest-1.0), [SharePoint identity set](https://learn.microsoft.com/en-us/graph/api/resources/sharepointidentityset?view=graph-rest-1.0), [Sharing link](https://learn.microsoft.com/en-us/graph/api/resources/sharinglink?view=graph-rest-1.0) |
| Entra `POST /{tenant}/oauth2/v2.0/token`, certificate assertion and federation | [Client credentials grant](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow), [Certificate credentials](https://learn.microsoft.com/en-us/entra/identity-platform/certificate-credentials), [Workload identity federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation) |
| Hosted managed identity `GET IDENTITY_ENDPOINT` with API version `2019-08-01` | [Container Apps REST endpoint](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity#rest-endpoint-reference), [App Service REST endpoint](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity#rest-endpoint-reference) |
| IMDS `GET /metadata/identity/oauth2/token`, resource and retries | [Acquire a VM managed identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token) |
| Access token opacity and client behavior | [Microsoft identity platform access tokens](https://learn.microsoft.com/en-us/entra/identity-platform/access-tokens) |
| Application consent and selected resource assignments | [Selected permissions](https://learn.microsoft.com/en-us/graph/permissions-selected-overview), [Graph permission reference](https://learn.microsoft.com/en-us/graph/permissions-reference) |
| 429, 503 and 509 throttling, retry delays, and traffic decoration | [Graph throttling](https://learn.microsoft.com/en-us/graph/throttling), [SharePoint Online throttling](https://learn.microsoft.com/en-us/sharepoint/dev/general-development/how-to-avoid-getting-throttled-or-blocked-in-sharepoint-online), [Scan guidance](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/scan-guidance?view=odsp-graph-online), [OneDrive and SharePoint errors](https://learn.microsoft.com/en-us/onedrive/developer/rest-api/concepts/errors?view=odsp-graph-online) |
| Qualification environment | [Microsoft 365 developer sandbox](https://learn.microsoft.com/en-us/office/developer-program/microsoft-365-developer-program-get-started) |
