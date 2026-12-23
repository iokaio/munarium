# Object-store document sources

The `munarium-matrix-docsource-objstore` crate reads documents from one Azure
Blob container (`azblob`), Amazon S3 bucket (`s3`) or Google Cloud Storage
bucket (`gcs`). Each built-in connector reads one configured prefix and sends
documents through the Server target selected by `spec.sourceClass`.

## Set up access

Give the connector a dedicated cloud identity and grant access to the smallest
container or bucket scope that lets it enumerate and read the configured
prefix. A prefix such as `exports/` covers descendants of that directory.
An empty prefix covers the whole container or bucket. Preserve the namespace
and persisted cursor between syncs.

### Configure the Matrix asset

Set `spec.connection.settings` to `account` and `container` for Azure,
`bucket` and `region` for S3, or `bucket` for GCS. GCS direct federation also
uses `audience`. The connector rejects unrecognized setting keys. Set
`spec.scope.pathPrefix` to the container- or bucket-relative directory,
such as `exports`. Paths emitted by the built-in connectors retain this
prefix. Use those paths in `scope.include` and `scope.exclude`. Azure
supplies the object's media type. Include `application/octet-stream` for
complete S3 and GCS listing entries.

Set `spec.sourceClass` to one key in `spec.serverTargets` and omit
`aclMapping`. Give that target a dedicated Server credential and upload
path prefix. To change classes, apply a higher asset version with the
recomputed scope ID. See [document source class mapping](document-sources.md#map-source-access-to-server-classes).

The asset's `scope.id` is the connector name, a colon, and the lowercase
SHA-256 of a compact UTF-8 JSON array containing the connector name, data
endpoint URL, `asset:<metadata.name>`, directory prefix with its trailing
slash (or the empty string), and `sourceClass`. Use the actual data
endpoint URL, including the container or bucket path for Azure, GCS, and
dotted S3 bucket names. A virtual-hosted S3 endpoint ends with `/`.
The connector derives this value independently and checks it before any
source request. To compute the ID for an S3 asset named `reports` with
`scope.pathPrefix: exports` and `sourceClass: readers`, for example:

```python
import hashlib, json

parts = ["s3", "https://reports-bucket.s3.us-east-1.amazonaws.com/",
         "asset:reports", "exports/", "readers"]
encoded = json.dumps(parts, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
print("s3:" + hashlib.sha256(encoded).hexdigest())
```

For example, an EC2 role with access to this S3 prefix can use the following
asset. Replace `s3:<scope-hash>` with the computed value above.

```yaml
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: reports, version: 1}
spec:
  connector: s3
  connection:
    settings: {bucket: reports-bucket, region: us-east-1}
  egress: {allowHosts: [reports-bucket.s3.us-east-1.amazonaws.com, 169.254.169.254]}
  scope: {id: 's3:<scope-hash>', pathPrefix: exports, mediaTypes: [application/octet-stream]}
  maxBytes: 8388608
  sourceClass: readers
  serverTargets:
    readers: {label: reports, pathPrefix: ingest/reports, principal: docs-loader, credentialRef: reports-ingest}
  unmapped: skip
```

For `azblob`, use `settings: {account: exampleaccount, container: reports}`
and the endpoint `https://exampleaccount.blob.core.windows.net/reports`.
For GCS metadata identity, use `settings: {bucket: reports-bucket}` and
`https://storage.googleapis.com/reports-bucket`. Recompute `scope.id` for
the chosen endpoint, set the hosts below and select the expected media type.

| Source | Identity and grant | Data host for `allowHosts` |
|---|---|---|
| Azure Blob | Grant **Storage Blob Data Reader** on the container. Container Apps and App Service managed identity use `IDENTITY_ENDPOINT` and `IDENTITY_HEADER` with API version `2019-08-01`. Azure VM IMDS is the fallback. Set `AZURE_CLIENT_ID` for a user-assigned identity. Workload identity uses `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and `AZURE_FEDERATED_TOKEN_FILE`. | `<account>.blob.core.windows.net` |
| Amazon S3 | Grant `s3:ListBucket` on the bucket, with an `s3:prefix` condition when possible, and `s3:GetObject` on the covered keys. Supply a region. The connector checks web identity (`AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`, optional `AWS_ROLE_SESSION_NAME`), ECS task credentials (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`), EKS Pod Identity (`AWS_CONTAINER_CREDENTIALS_FULL_URI` and `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`), then EC2 IMDSv2. A full URI also accepts `AWS_CONTAINER_AUTHORIZATION_TOKEN` when the file variable is absent. | `<bucket>.s3.<region>.amazonaws.com`, or `s3.<region>.amazonaws.com` for names with dots |
| Google Cloud Storage | Grant `roles/storage.objectViewer` on the bucket. Use the metadata server for Compute Engine or GKE Workload Identity Federation, or exchange a projected OIDC token for a federated principal with a direct bucket grant. An optional service-account key uses an `env:NAME` or `file:PATH` reference. All three routes request `devstorage.read_only`. For Compute Engine, give the instance the Cloud Storage read-only access scope. | `storage.googleapis.com` |

Include the selected credential host in `allowHosts` as well. Azure uses
`login.microsoftonline.com` by default for workload identity, or the host in
`AZURE_AUTHORITY_HOST`, and the platform identity endpoint for managed
identity. S3 uses `sts.<region>.amazonaws.com`, the configured container
credential endpoint, `169.254.170.2` for ECS relative URIs or
`169.254.169.254` for EC2. For EKS Pod Identity, use `169.254.170.23`
or `[fd00:ec2::23]` for the corresponding address family. A full container
URI is limited to those container addresses and loopback. For a loopback
URI in a Matrix asset, use a numeric address such as `127.0.0.1` or `::1`
(`[::1]` in the URI). Each identity host requires an exact `allowHosts`
entry. Set
`AWS_EC2_METADATA_DISABLED=true` to disable the IMDS fallback or
`AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE=IPv6` to use `[fd00:ec2::254]`.
GCS uses `metadata.google.internal`,
`sts.googleapis.com` or `oauth2.googleapis.com`. The connector uses HTTPS
for cloud data, permits HTTP on selected local identity routes, and blocks
redirects and requests to other hosts. GCE and GKE metadata requests carry
`scopes=https://www.googleapis.com/auth/devstorage.read_only` and
`enforce_scopes=true`. Provision read-only IAM even when the metadata server
enforces the OAuth scope.

The probe confirms that a listing succeeds. Effective cloud permissions are
verified by the operator through the grants above. The connector issues
only GET and HEAD requests to data endpoints. Identity token requests can
also use POST, or PUT for the IMDSv2 session token.

GCS uses metadata identity by default. For a service-account key, set
`connection.credentialRefs.serviceAccount` to an `env:` or `file:`
reference. For direct federation, set `connection.settings.audience` and
point `connection.credentialRefs.subjectToken` to the projected token with a
`file:` reference.

## Coverage, deletion and access

Each pass enumerates the configured prefix in full. The connector emits new
and changed documents as upserts. It consults Matrix's known-item state for
the current version and read grants, and reports unchanged IDs as seen.
The listing is paged across independent requests, so concurrent changes can
appear on a later scan. A denied, interrupted or malformed page leaves the
cursor at its previous position.

After a successful pass, the document-source worker compares the observed
keys with its durable item state and queues omitted keys for deletion
denials. The deletion detection lag is bounded by the interval between
successful full passes. A key change creates a fresh document identity.
The connector upserts the new key, and a completed pass that omits the
old key establishes its removal.

Azure and S3 pin downloads with `If-Match`. The connector compares any
returned ETag and verifies the byte count. If a successful read omits an
ETag, the SDK receives the requested ETag as a compatibility fallback.
This relies on the store honoring `If-Match`. A store that ignores the
condition and omits the ETag cannot supply independent version evidence.

GCS uses the XML API exposed by `object_store` so all three providers share
the bounded transport and pagination path. The listed `Generation` is the
version. If it is missing from an entry, the connector reads
`x-goog-generation` with HEAD. Downloads send
`x-goog-if-generation-match` and must return the requested generation.

The connector uses the listing's size, timestamp and version. It issues a
HEAD only to recover missing metadata. Azure normally supplies the media
type in its listing. S3 and GCS listings lack a media type, so complete
listing records use `application/octet-stream`. The original bytes are
preserved. Unsupported encodings or media types are refused when known.
Entries with a known key that cannot be represented as a document path
carry the key as the skip ID. If the connector cannot identify an entry,
the worker page refuses the listing to prevent a false deletion. The
scope-bound cursor stores the pass ID and opaque vendor paging token.
The terminal cursor starts a fresh pass from the beginning of the prefix.
Serialized cursors over 64 KiB are refused.

ACL support is **none**. Assign every object under a prefix to the same
configured Matrix class. The connector reads neither IAM nor bucket,
container or per-object access policies and emits no source principals.
There is no ACL lag bound. A source-side permission change can deny a
connector read, but it produces no per-object ACL event.

The connector retries transient HTTP failures up to twice within the
operation deadline. GCS adds up to one second of jitter to its exponential
delay. The connector honors `Retry-After` or Azure's
`x-ms-retry-after-ms` up to five minutes. If the delay would exceed the
deadline, it returns the delay to the caller. A final throttling response
without a delay returns one second. Retry from the current page cursor.
A 401 or recognized S3 expired-credential error triggers one credential
refresh. An empty S3 HEAD 400 also triggers one refresh and becomes an
invalid request if repeated. An S3 HEAD 503 uses the throttling backoff.

Azure VM IMDS uses a separate budget of five retries, starting at two
seconds with a 32-second backoff ceiling. It retries 404 and 410 along with
transient failures. Microsoft documents a recovery window of up to 70
seconds for a 410. The built-in sync worker allows 30 seconds per
`list_page` or `fetch` call. If the 410 window outlasts that deadline, the
operation returns `Unavailable` and the next sync cycle retries from the
saved cursor. The connector's probe uses a 70-second deadline.

The connector uses Azure public Blob endpoints and general-purpose S3
buckets in the standard AWS partition. S3 uses the regional endpoint even
for `us-east-1`. Bucket names with dots use path-style requests because the
AWS wildcard TLS certificate covers only one bucket label. The pinned
`object_store` listing sends no `encoding-type` parameter, so a key that
makes the response invalid XML can prevent the page from completing.
Scope binds the configured endpoint, namespace, prefix and class. Use
narrowly scoped credentials when a bucket name could be reassigned.
Historical versions, provider-side ACL reconciliation, S3 directory buckets
and GCS service-account impersonation are outside the connector's coverage.
Missing identity, blocked egress and scope mismatch fail closed. For the
Matrix codes for permission failures, oversized listings, version changes
and throttling, see [document sync refusals](../errors.md#document-sync-and-asset-errors).

## Local verification

Run the provider-shaped Axum tests with
`cargo test -p munarium-matrix-docsource-objstore`. Run the optional emulator
tiers with `cargo test -p munarium-matrix-docsource-objstore tests::emulator -- --ignored --nocapture --test-threads=1`.
The Docker tests seed disposable loopback-only stores and remove their
containers on exit. Azurite and MinIO exercise listing, downloads, and a
fresh snapshot after an object is removed. The pinned fake-gcs-server omits
the required XML `IsTruncated` field. Its tier checks that the connector refuses the listing and
exercises fetch and disappearance separately. The Axum fixtures exercise
GCS snapshot pagination and generation checks with the documented XML.
MinIO Community Edition distributes source builds. The disposable MinIO
tier uses the pinned legacy image while the official repositories deny
anonymous manifest access.

The PostgreSQL tier verifies the configured class for all three connectors
using their local HTTP fixtures and two fake Server targets. Point
`MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL` at a disposable Matrix-owned
database and run
`cargo test -p munarium-matrix-docsource-objstore all_object_stores_upload_only_to_the_configured_source_class -- --ignored`.

## Live validation and registration

**To be validated.** Azure Blob Storage, S3 and GCS are registered in 1.5.
Local coverage uses HTTP fakes, foundation conformance and the emulators above.
Use dedicated cloud test accounts with the read grants in
[Set up access](#set-up-access). Verify IAM, initial and repeat listings,
version-pinned downloads, key removal and throttling against each service.

## Documentation basis

The following sources were checked on **2026-12-03**.

| Calls or behavior | Published references |
|---|---|
| Azure container listing, blob metadata and bytes, conditional headers | [List Blobs](https://learn.microsoft.com/en-us/rest/api/storageservices/list-blobs), [Get Blob Properties](https://learn.microsoft.com/en-us/rest/api/storageservices/get-blob-properties), [Get Blob](https://learn.microsoft.com/en-us/rest/api/storageservices/get-blob), [conditional headers](https://learn.microsoft.com/en-us/rest/api/storageservices/specifying-conditional-headers-for-blob-service-operations) |
| Azure managed identity and workload token exchange | [Container Apps managed identity](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity), [App Service managed identity](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity#rest-endpoint-reference), [VM managed identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token), [AKS Workload ID](https://learn.microsoft.com/en-us/azure/aks/workload-identity-overview), [client credentials with a federated assertion](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow) |
| Azure throttling and local emulator | [Storage REST error codes](https://learn.microsoft.com/en-us/rest/api/storageservices/common-rest-api-error-codes), [Blob Storage retry policy](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-retry-policy), [Blob service error codes](https://learn.microsoft.com/en-us/rest/api/storageservices/blob-service-error-codes), [Azurite](https://learn.microsoft.com/en-us/azure/storage/common/storage-use-azurite) |
| S3 bucket listing, object metadata and bytes, throttling | [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html), [HeadObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html), [GetObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html), [S3 error codes](https://docs.aws.amazon.com/AmazonS3/latest/API/ErrorResponses.html), [AWS retry behavior](https://docs.aws.amazon.com/sdkref/latest/guide/feature-retry-behavior.html), [virtual hosting](https://docs.aws.amazon.com/AmazonS3/latest/userguide/VirtualHosting.html) |
| AWS credential exchanges | [AssumeRoleWithWebIdentity](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html), [container credential endpoint](https://docs.aws.amazon.com/sdkref/latest/guide/feature-container-credentials.html), [EKS Pod Identity Agent](https://docs.aws.amazon.com/eks/latest/userguide/pod-id-agent-setup.html), [IMDSv2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-service.html), [instance role credentials](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-metadata-security-credentials.html), [IMDS provider settings](https://docs.aws.amazon.com/sdkref/latest/guide/feature-imds-credentials.html) |
| GCS XML listing, metadata and download | [List objects](https://cloud.google.com/storage/docs/xml-api/get-bucket-list), [HEAD object](https://cloud.google.com/storage/docs/xml-api/head-object), [Download an object](https://cloud.google.com/storage/docs/xml-api/get-object-download), [XML request and response headers](https://cloud.google.com/storage/docs/xml-api/reference-headers), [transcoding](https://cloud.google.com/storage/docs/transcoding), [retry strategy](https://cloud.google.com/storage/docs/retry-strategy) |
| GCS credentials and authorization | [Compute Engine metadata tokens](https://cloud.google.com/compute/docs/access/authenticate-workloads), [restrict metadata scopes](https://cloud.google.com/compute/docs/metadata/querying-metadata#obtain-specific-oauth2-access-tokens), [GKE Workload Identity Federation](https://cloud.google.com/kubernetes-engine/docs/how-to/workload-identity), [STS token exchange](https://cloud.google.com/iam/docs/reference/sts/rest/v1/TopLevel/token), [service-account OAuth](https://developers.google.com/identity/protocols/oauth2/service-account), [Cloud Storage IAM roles](https://cloud.google.com/storage/docs/access-control/iam-roles) |
| Container and bucket names | [Azure names](https://learn.microsoft.com/en-us/rest/api/storageservices/naming-and-referencing-containers--blobs--and-metadata), [S3 bucket names](https://docs.aws.amazon.com/AmazonS3/latest/userguide/bucketnamingrules.html), [GCS bucket names](https://cloud.google.com/storage/docs/buckets#naming) |
| Local S3 and GCS emulation | [MinIO distribution](https://github.com/minio/minio#source-only-distribution), [MinIO cluster write probe](https://github.com/minio/minio/blob/master/docs/metrics/healthcheck/README.md), [fake-gcs-server](https://github.com/fsouza/fake-gcs-server) |
