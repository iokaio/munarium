<!-- SPDX-License-Identifier: Apache-2.0 -->
# Cloud marketplace listings: 1.7 analysis

This page analyzes listing Munarium Server, Matrix and Lens on the AWS
Marketplace, the Microsoft commercial marketplace (Azure Marketplace) and
Google Cloud Marketplace. It is a proposal for the 1.7 roadmap, not a
commitment. No account, listing or cloud resource exists. Every qualification
run it describes needs paid cloud resources, and each needs its own maintainer
approval.

Marketplace facts were checked against official AWS, Microsoft and Google
documentation on 8 December 2026; [Sources](#sources) lists every page.
**UNVERIFIED** marks a point that no official page settled. Product facts come
from this repository at the 1.6.0 release candidate, Matrix at
`iokaio/munarium-matrix` revision `41b9aa9` and Lens at
`iokaio/munarium-lens` revision `5f6bca8`.

## Recommendations

| Decision | Recommendation | Main reason |
|---|---|---|
| Azure listing type | **Kubernetes application offer** (AKS, CNAB bundle), free plan | Docker container offers were retired in January 2024, so this is the only container route. The project already has an AKS Terraform example and documents Entra sign-on |
| AWS listing type | **Container product with a Helm chart delivery option** on EKS, free pricing | It installs the charts the project already maintains. AMI and SaaS products need a VM image or a hosted service that Munarium does not have |
| Google Cloud listing type | **Terraform Kubernetes app** on GKE, free pricing | It deploys a Helm chart from Artifact Registry through Infrastructure Manager. The deployer-based type needs a deployer image and the Application resource on top of the chart |
| Pricing | **Free for the Apache-2.0 open edition**, with no metering in 1.7 | All three marketplaces require a repackaged open-source product to add value beyond the open source before charging. Metering would add cloud SDKs and failure modes to every product |
| Packaging | **One listing per cloud named Munarium:** Server always installed; Matrix and Lens CPU as optional components, off by default | Matrix and Lens are useless without Server and are versioned in lockstep with it. One listing means one review, one scan and one support statement |
| Lens on GPUs | **Not in the 1.7 listings.** Ship Lens CPU only and revisit the CUDA image after a licence review | The CUDA image is built on NVIDIA's base image, whose redistribution terms were not verified, and no CUDA production qualification exists |
| Order | **Azure, then AWS, then Google Cloud** | Azure has the closest existing assets. Google adds partner-program approval steps and requires x86 nodes on GKE Standard clusters |

The work splits into chart and packaging changes the project can make and test
without a cloud account, followed by seller onboarding and qualification runs
that need maintainer decisions and paid resources. See
[Work breakdown](#work-breakdown).

## What the products ship today

Each marketplace consumes container images and a deployment package. This is
what exists today and what each marketplace would have to start from.

### Images

| Product | Image | Platforms | Base | Signing |
|---|---|---|---|---|
| Server | `docker.io/iokaio/munarium` | linux/amd64, linux/arm64 | `gcr.io/distroless/static-debian12:nonroot` | cosign keyless, GitHub Actions release identity ([CONTAINER.md](../server/CONTAINER.md#versions-and-verification)) |
| Matrix | `docker.io/iokaio/munarium-matrix` | linux/amd64, linux/arm64 | distroless `nonroot` | cosign keyless ([Matrix CONTAINER.md](https://github.com/iokaio/munarium-matrix/blob/41b9aa9359cb270cfdfd8e86dd29ff7cb3b963ba/CONTAINER.md)) |
| Lens CPU | `docker.io/iokaio/munarium-lens` | linux/amd64, linux/arm64 | Debian 12 slim runtime libraries on `scratch`, INT8 models baked in | cosign signature plus CycloneDX SBOM and release-evidence attestations ([Lens DOCKERHUB.md](https://github.com/iokaio/munarium-lens/blob/5f6bca8d4dda0e29eac05e18777171854ea5aa07/DOCKERHUB.md)) |
| Lens CUDA | `docker.io/iokaio/munarium-lens:<version>-cuda` | linux/amd64 only | `nvidia/cuda` 13.1.1 cuDNN runtime on Ubuntu 24.04, FP16 and INT8 models ([Dockerfile.cuda](https://github.com/iokaio/munarium-lens/blob/5f6bca8d4dda0e29eac05e18777171854ea5aa07/Dockerfile.cuda)) | As Lens CPU |

All images run as user 65532 and carry the OCI `source`, `revision`,
`licenses` and `title` labels. Docker Hub is the only public registry. Every
release workflow scans with Trivy and fails on HIGH or CRITICAL findings.

The Server and Matrix release builds use `docker buildx build --provenance=mode=max --sbom=...`
([server-release.yml](../.github/workflows/server-release.yml),
[matrix-release.yml](https://github.com/iokaio/munarium-matrix/blob/41b9aa9359cb270cfdfd8e86dd29ff7cb3b963ba/.github/workflows/matrix-release.yml)).
Buildx stores those attestations as extra manifests in the image index. AWS
rejects images containing in-toto attestation layers, so a marketplace copy
must keep only the platform manifests. Whether the published Server and
Matrix indexes still carry the attestation manifests after assembly was not
checked.

### Deployment packages

| Product | Package | State |
|---|---|---|
| Server | Helm chart [`server/deploy/helm/munarium`](../server/deploy/helm/munarium/README.md), version 1.6.0 | First install validated on kind. Declares a CloudNativePG (CNPG) `Cluster` for its database and requires the CNPG operator to be installed first. Envoy Gateway resources are on by default. `image.repository` is empty and must be supplied; there is no digest value. Static demo tokens are the default. The chart does not wire `MUNARIUM_TOKEN_SECRET` |
| Matrix | Helm chart [`deploy/helm/munarium-matrix`](https://github.com/iokaio/munarium-matrix/blob/41b9aa9359cb270cfdfd8e86dd29ff7cb3b963ba/deploy/helm/munarium-matrix/README.md), chart 0.4.0, app 1.6.0 | Smoke-tested on kind in August 2026. Reads its database URL from an existing Secret and never creates the database. `image.repository` is empty by default, although the image is public on Docker Hub. Demo static tokens are the default |
| Lens | None | No Helm chart or Kubernetes manifest exists. Lens documents Docker and Compose only |
| Server on Azure | Terraform [`server/deploy/terraform/example-aks`](../server/deploy/terraform/example-aks/README.md) | Authored and checked with `terraform validate`; never applied end to end. Installs CNPG, Envoy Gateway and the Server chart with workload identity and Blob storage |

Neither chart is published to a Helm repository or an OCI registry; operators
install from a source checkout.

### Behavior that shapes a listing

- **HTTPS by default from 1.6.0.** Server, Matrix and Lens refuse to start
  without a certificate and key unless TLS is explicitly disabled. The charts
  expect existing `kubernetes.io/tls` Secrets created before installation.
  `munarium-server tls-init` generates a matching set with a CA
  ([CONTAINER.md](../server/CONTAINER.md#https-by-default-from-160)).
- **PostgreSQL.** Server needs PostgreSQL 16 with pgvector; the chart can
  only create it in-cluster through CNPG, and takes the connection URI from
  the CNPG secret. Matrix needs its own database with a `matrix` schema owned
  by a `matrix_owner` role that the operator creates.
- **Console sign-on.** In proxy mode the console trusts an OpenID Connect ID
  token passed by an authenticating proxy, verified against the issuer's
  discovery document and keys, with an exact `iss` and `aud`. Operator rules
  match one of `roles`, `groups`, `sub` or `oid`
  ([proxy sign-on guide](../server/docs/guides/console-proxy-sign-on.md)). The
  documented proxy is oauth2-proxy; Entra is the worked example.
- **Upgrades.** Migrations are additive; rollback is restoring a pre-upgrade
  backup ([Server 1.6 guide](../server/docs/guides/server-1.6.md)).
- **Support.** The open edition comes with no support commitment.
  Munarium Enterprise is a separate proprietary subscription
  ([SUPPORT.md](../SUPPORT.md)).

## Listing types per marketplace

### AWS Marketplace

| Type | What it is | Fit |
|---|---|---|
| Container product, Helm chart delivery | Chart and images in AWS Marketplace-owned Amazon ECR repositories, installed on EKS or on EKS Anywhere and self-managed Kubernetes | **Recommended.** Uses the existing charts |
| Container product, container image delivery | Images plus up to four deployment templates for ECS, EKS, ECS Anywhere or self-managed Kubernetes | Possible for a single-image trial, but Munarium needs a database and several services |
| Amazon EKS console add-on | At most one per version; images must be amd64 and arm64; no hooks or `lookup`; no secrets in the configuration schema; BYOL not allowed; limited to listed categories such as monitoring and security | Poor fit. Munarium is not in an add-on category and needs secrets |
| AMI, or AMI with CloudFormation | A machine image, optionally with up to three CloudFormation templates | Needs a VM image build the project does not have |
| SaaS | A service Ioka hosts and bills | No hosted service exists |
| Containers Anywhere | Helm delivery to EKS Anywhere must use contract pricing through AWS License Manager | Only relevant with paid contracts |
| Premium container images on Amazon ECR Public | Images served from the seller's ECR Public repository, contract pricing only | Only relevant with paid contracts |

### Microsoft commercial marketplace (Azure)

| Type | What it is | Fit |
|---|---|---|
| Kubernetes application (Azure Container offer) | A CNAB bundle holding a Helm chart, `manifest.yaml`, `createUiDefinition.json` and an ARM `mainTemplate.json`, installed as an AKS cluster extension | **Recommended.** The only container route since container image offers were retired on 18 January 2024 |
| Azure Application, managed application plan | ARM template and UI definition, may reference a Kubernetes app offer, can create other Azure resources | A later option to provision Azure Database for PostgreSQL beside the app. It can only reference a Kubernetes app on a newly created AKS cluster, and its price may cover only a management fee |
| Azure Application, solution template | Free ARM deployment | Containers and AKS resources are not supported |
| Virtual machine | VM image, usage-based or BYOL | Needs a VM image |
| SaaS | Hosted service integrated with the SaaS fulfillment API v2 and Entra sign-on on the landing page | No hosted service exists |

### Google Cloud Marketplace

| Type | What it is | Fit |
|---|---|---|
| Terraform Kubernetes app | Helm chart and images in one Artifact Registry repository in `us-docker.pkg.dev`, plus a Terraform module using the Helm provider, deployed through Infrastructure Manager. Free or usage-based pricing | **Recommended.** Closest to the existing charts. Whether Google prefers this type to the deployer-based one is **UNVERIFIED** |
| Kubernetes app with a deployer image | A deployer image (`deployer_helm` or `deployer_envsubst`) with `/data/schema.yaml`, an Application custom resource, one namespace, a tester Pod and full uninstall | Workable, but adds a deployer image, a schema and a tester per release |
| VM product | Compute Engine image deployed by Terraform (Deployment Manager is being retired after 30 June 2027) | Needs a VM image |
| SaaS | Hosted service using the Partner Procurement API, Pub/Sub and a sign-up page | No hosted service exists |

## Pricing and licensing

### Free and BYOL

All three marketplaces support free listings of Kubernetes software. AWS
container products offer free and BYOL pricing, and AWS states that a seller
of only free products completes just the public profile step of registration.
Azure Kubernetes apps offer free and BYOL plans, and Microsoft charges no
fees on BYOL. Google Kubernetes apps offer free, BYOL and usage-based pricing;
the Terraform type offers free and usage-based only.

**AWS policy risk.** AWS container policy allows a developer, community or
BYOL edition of commercial software only if an equivalent paid version is
listed within 90 days. Munarium Enterprise exists, so AWS could treat the open
edition as such an edition. Whether the clause applies to a fully Apache-2.0
product is **UNVERIFIED**; confirm it with AWS Marketplace Seller Operations
before committing to the AWS listing.

### Paid options and their metering APIs

| Marketplace | Paid models for the recommended type | What the product must do | Fee on public offers |
|---|---|---|---|
| AWS | Hourly per pod or task, monthly, custom metering, contracts, contracts with consumption | Hourly and monthly: call AWS Marketplace Metering Service `RegisterUsage` once at container start, signed through IAM roles for service accounts (IRSA) on EKS, and stop the container on any error other than throttling. Custom metering: `MeterUsage` at most once an hour. Contracts: AWS License Manager `CheckoutLicense`, recommended every 15 minutes. Paid Helm options need a service account override set to `${AWSMP_SERVICE_ACCOUNT}` | 20% for server products, including containers; 3% for SaaS. Private offers 1.5 to 3% |
| Azure | Per core, per every core in cluster, per node, per every node in cluster, per pod, per cluster, all billed hourly; custom meters | Predefined models need only a billing pod label (`azure-extensions-usage-release-identifier`) and, per core, CPU requests. Custom meters need the marketplace metering service and values for the identity client ID, plan ID and extension resource ID. Microsoft's transaction page lists Azure Container offers as having no metered billing, which contradicts the Kubernetes page; **UNVERIFIED** which is current | 3% standard store service fee |
| Google | Usage-based (metric, single-rate or tiered); free trials only with usage pricing | Report usage to Service Control through the usage-based billing agent (UBB agent) sidecar or SDK, using the reporting Secret Marketplace creates; the app must accept that Secret's name as a parameter. The Terraform type also needs a `marketplace` section in `values.yaml` and a product metadata annotation | 3% on standard offers; 1.5 to 3% on private offers |

### What metering would require in the products

Paid open-edition listings are not recommended for 1.7, but this is the
work they would need:

- **AWS.** A metering client in Server, behind a build feature, that calls
  `RegisterUsage` at start and refuses to run on failure; an IRSA service
  account in the chart; and tests that a metering outage stops the pod as
  AWS requires. This conflicts with Munarium's air-gapped and on-premises use,
  so it belongs in a marketplace-only build or image.
- **Azure.** Predefined per-core or per-pod billing needs only chart labels
  and CPU requests, so it is the cheapest paid option of the three. Custom
  meters need a managed identity and calls to the metering service.
- **Google.** A UBB agent sidecar in the chart, the reporting Secret
  parameter, and a usage metric definition.
- **All.** A decision on what is billed (Server pods, cores or a flat
  cluster fee) and a test environment per cloud that can exercise billing,
  which means paid runs.

Paid listings fit Munarium Enterprise better than the open edition. AWS
requires a paid repackaged open-source product to add tangible intellectual
property and to begin its short description with "This is a repackaged open
source software product wherein additional charges apply for…". Microsoft
certification policy 100.1.1 requires repackaged open source to demonstrate
added value. Private offers on all three marketplaces could carry Enterprise
contracts without metering in the product.

### Trademarks and the Apache-2.0 licence

The Apache-2.0 licence lets anyone list Munarium software on a marketplace.
Section 6 of the licence grants no trademark rights, and
[TRADEMARK.md](../TRADEMARK.md) reserves the Munarium name for Ioka's own
releases: another seller may redistribute unmodified software with its notices,
but may not name its product "Munarium" or imply endorsement. Lens carries the
same policy ([Lens TRADEMARK.md](https://github.com/iokaio/munarium-lens/blob/5f6bca8d4dda0e29eac05e18777171854ea5aa07/TRADEMARK.md)).
An official listing is therefore the one place customers can buy the named
product, and the listing should say how to verify the signed images.

Each listing must also carry legal terms:

- **AWS** offers the Standard Contract for AWS Marketplace or custom legal
  terms of up to five files.
- **Azure** offers the Standard Contract for the Microsoft commercial
  marketplace or custom terms, and an offer published under the Standard
  Contract cannot switch to custom terms.
- **Google** places optional licence agreements in the listing's
  documentation and requires open-source compliance: licence texts and a
  component list for Apache, MIT and BSD components, and public Dockerfiles
  and build instructions for Kubernetes apps.

Whether any marketplace accepts the Apache-2.0 text alone as the offer's terms
is **UNVERIFIED**. Each image already ships `LICENSE`, `NOTICE` and third-party
notices; Microsoft policy 400.2 also requires compliance with third-party
redistribution licences, which matters for the CUDA image.

## Seller onboarding

These are requirements on the selling entity. They are listed so the
maintainer can judge the effort; none has been started.

| Marketplace | Requirements | Eligibility limits |
|---|---|---|
| AWS | An AWS account, seller profile, tax interview, bank account and disbursement preferences, know-your-customer checks for EMEA sales, bank verification. Free-only sellers complete only the public profile, but must still offer production software with a support process and keep it free of vulnerabilities | Paid and BYOL sellers must reside or be incorporated in an eligible jurisdiction (among them the US, UK, EU member states, Japan, Australia, Switzerland and Israel). A US seller supplies a W-9 and a US bank account |
| Azure | A Partner Center account in an Entra work tenant, enrollment in the Microsoft AI Cloud Partner Program (formerly MPN) using a location Partner ID, legal business name, registration number and documents proving the business and the domain, a publisher name and ID, the Microsoft Publisher Agreement. Verification usually takes 3 to 5 business days. Paid offers need a payout account and tax profile | The publisher must legally reside in one of about 190 listed countries. The commercial marketplace is not enabled in China. Any enrollment fee is **UNVERIFIED** |
| Google | Membership in good standing of the Google Cloud Partner Network, the Marketplace Vendor Agreement accepted by a Partner Admin, the Onboarding Validation Form and the Project Info Form for Producer Portal access, a dedicated Google Cloud project, a payments profile whose legal entity matches the agreement, W-9 or W-8BEN-E. Kubernetes apps also need approval as a Google Cloud Build partner | Payouts go to sellers in a listed set of countries, including the US, UK, Canada, Japan, Australia and several EU members. Google also expects listings to be production-ready and enterprise-ready, with customer support and the same features as elsewhere, and to drive "meaningful Google Cloud consumption". The name "Partner Advantage" and any tier requirement are **UNVERIFIED** |

## Technical requirements and the gaps they expose

### Image registries and re-publication

| Marketplace | Where images must live | Consequence for Munarium |
|---|---|---|
| AWS | Marketplace-owned ECR repositories created per product (up to 70), pushed with Docker or Helm 3. Tags are immutable; `latest` is refused. The chart name must match the repository name and the chart version becomes the tag. **Every** image the product needs, open-source dependencies included, must come from these repositories | The CNPG operator and PostgreSQL operand images, and Envoy Gateway if used, would have to be pushed too, or the listing must not depend on them |
| Azure | The seller's own ACR in the tenant linked to Partner Center; Microsoft copies the bundle into a Microsoft-owned **public** registry for public and private plans alike, and retags images | Images become public there; a tag change needs a new bundle version |
| Google | One Artifact Registry repository in `us-docker.pkg.dev` for the Terraform type; `gcr.io/<project>/<app>` paths with track and full-version tags for the deployer type; `latest` refused | Each image manifest must carry the annotation `com.googleapis.cloudmarketplace.product.service.name=services/<service-name>`, which changes the digest |

Copying from Docker Hub therefore cannot preserve the published digests
everywhere: dropping attestation manifests for AWS and annotating for Google
both produce new digests. The current cosign signatures name Docker Hub
digests. A marketplace copy needs its own signatures, or a published mapping
from each marketplace digest to the signed Docker Hub digest, recorded in the
publication record.

### Scanning and certification

- **AWS** scans each layer and flags critical, remotely exploitable
  vulnerabilities. An unresolved finding past its due date restricts the
  product. Policy also requires least privilege, no hard-coded secrets, no
  password-based authentication and no end-of-life packages.
- **Azure** scans with Microsoft Defender for Cloud and blocks publishing on
  any vulnerability with a CVSS v3 score of 7 or higher.
- **Google** scans with Artifact Analysis and requires no known
  vulnerabilities.

Every image, the CUDA one included, passes Trivy at HIGH and CRITICAL when it
is released. The marketplace scanners are different tools and run again on
each copy, so a later finding can block an image that passed at release. The
Ubuntu-based CUDA image has the largest surface and is the likeliest to block. The default demo tokens in both
charts conflict with the AWS rule on hard-coded secrets.

### Architecture

| Marketplace | Requirement | Munarium |
|---|---|---|
| AWS | EKS add-ons need amd64 and arm64. For ordinary container products no statement on multi-architecture indexes was found (**UNVERIFIED**) | Server, Matrix and Lens CPU have both |
| Azure | Linux amd64 images only | Supply amd64 manifests; arm64 cannot be offered |
| Google | Kubernetes apps must run on x86 nodes; whether arm64 images are accepted is **UNVERIFIED** | Supply amd64 manifests |

### Labels, metadata and Helm packaging

| Marketplace | Rules that affect the charts |
|---|---|
| AWS | Image references only in `values.yaml`, used through template variables. The chart must pass `helm lint` and `helm template` with Helm 3.19.0 or later. Usage instructions may not tell users to edit any file but `values.yaml` or to use `--set`. Usage instructions must cover where sensitive data is stored, encryption, backup and recovery, health monitoring, quotas and cost |
| Azure | Every image parameterized under `global.azure.images` in `values.yaml`, by tag or digest. Subcharts unpacked, not `.tgz`. No charts or images downloaded at runtime. The ARM template may contain only AKS clusters and cluster extensions. The description must include the word `KubernetesApps`. Billing labels only for paid plans. Rules on CRDs and Helm hooks are **UNVERIFIED** |
| Google (Terraform type) | Chart and images in one repository; a Terraform module with the Helm provider, zipped in a versioned Cloud Storage bucket; the label `goog-partner-solution=<solution-urn>` and resource requests and limits on every Pod template |
| Google (deployer type) | Application resource, one user-chosen namespace and no hard-coded namespaces, only beta or GA Kubernetes APIs, every image substitutable, Helm usable client-only, a tester Pod that exits 0, full uninstall, a LICENSE file in the Git repository |

The current charts need these changes:

- **Image values for every image.** Server builds `repository:tag` with no
  digest and has a separate `cell.imageName`; Matrix has an empty
  repository.
- **No external downloads at install.** The CNPG operator and Envoy Gateway
  are installed separately today.
- **A Lens chart.** None exists.
- **No demo-token defaults** in a marketplace values profile.

### Database

None of the official pages read gives marketplace-specific guidance on RDS or
Aurora PostgreSQL, Azure Database for PostgreSQL or Cloud SQL (**UNVERIFIED**).
What the rules do settle:

- An AWS listing must disclose external dependencies and must not require
  extra payment for them.
- An Azure Kubernetes app's ARM template cannot create a database. Only a
  managed application can create one beside a new AKS cluster.
- A Google listing must document backup, restore and the deletion of
  orphaned persistent volume claims.

The Server chart today can only use an in-cluster CNPG database. For a
listing, two modes are needed:

1. **External database (recommended for production).** The customer creates
   PostgreSQL 16 with pgvector in RDS or Aurora, Azure Database for
   PostgreSQL flexible server or Cloud SQL, and supplies the URI through an
   existing Secret. Matrix already works this way. Whether each managed
   service offers pgvector at the version Server needs must be checked during
   qualification (**UNVERIFIED** here).
2. **In-cluster CNPG (evaluation).** Bundle the CNPG operator and its images
   in the listing, with the same caveat the AKS example states: no WAL
   archive or point-in-time recovery until a backup target is configured.

### TLS certificates and secrets

The 1.6 charts expect certificate Secrets created before installation, which
a marketplace install flow cannot ask a customer to do on AWS (where
instructions may only name `values.yaml`) and makes awkward on Azure and
Google. Options, for the maintainer to choose in unit M2:

- **Generated at install.** A chart Job running `tls-init --keep-existing`
  creates the set and stores it in Secrets, with RBAC limited to those named
  Secrets. This uses an existing command, but needs a Helm hook or ordering
  that Azure may restrict (**UNVERIFIED**).
- **cert-manager.** Request certificates from a customer-provided issuer.
  This is a further dependency that would have to be bundled or disclosed.
- **Customer-supplied.** Keep existing Secrets as the production path, with
  one of the above as the default.

Secrets for the bearer tokens, `MUNARIUM_TOKEN_SECRET`, the database URI and
the Lens pool credential follow the same pattern. Azure's createUiDefinition
can collect secure parameters for the extension. AWS forbids secrets in an EKS
add-on configuration schema but not in a Helm delivery option.

### Upgrades and uninstall

- **AWS.** A version is updated by adding a new one and restricting the
  old. Restriction cannot be undone, and buyers of a restricted version must
  be supported for 90 days.
- **Azure.** The app runs as an AKS cluster extension. Customers can turn
  off automatic upgrades, and deleting the extension removes the purchased
  plan.
- **Google.** A new version becomes the default for new deployments.
  Existing deployments stay pinned to digests. Uninstall must remove the
  application and all its resources.

Munarium's upgrade path is additive migrations with a pre-upgrade backup as
the rollback, so each listing's instructions must say to take that backup
before accepting an extension upgrade or a new version. Uninstalling must
leave an external database untouched; with in-cluster CNPG, the instructions
must say what happens to its volumes.

### Support and SLA statements

All three marketplaces require a support contact and process, and Google
expects enterprise readiness. The open edition offers GitHub Issues and
Discussions with no response-time commitment ([SUPPORT.md](../SUPPORT.md)).
The listing should say exactly that and name Munarium Enterprise for support
contracts. Whether a no-SLA statement satisfies Google's "customer support"
expectation is **UNVERIFIED**. AWS paid products also need a refund policy;
free products do not charge.

## Identity integration

The console's proxy sign-on works on any cloud through oauth2-proxy and an
OIDC provider that issues ID tokens with a usable claim. The managed front
doors of AWS and Google pass a token signed by the front door rather than the
provider's ID token, and the console cannot verify those today.

| Cloud identity service | Through oauth2-proxy | Through the cloud's own front door | Gap |
|---|---|---|---|
| Microsoft Entra ID | Works today; documented with `roles`, `groups` and `oid` rules and Entra sign-out | Azure App Service and Container Apps authentication pass the ID token in `X-MS-TOKEN-AAD-ID-TOKEN` (documented for App Service; for Container Apps **UNVERIFIED**). Application Gateway and Front Door only validate bearer tokens, in preview, with no interactive sign-in | None for AKS, which uses oauth2-proxy |
| Amazon Cognito | Works for `sub` rules. Group membership arrives as `cognito:groups`, which the `groups` selector does not read | An Application Load Balancer passes `x-amzn-oidc-data`, a JWT the load balancer signs with ES256. It has no `aud`, its issuer is in the JWT header, and its key comes from a regional key endpoint without discovery. AWS states it is not an ID token | A configurable group claim name; an ALB verifier mode that checks the `signer` ARN |
| AWS IAM Identity Center | Not an OIDC ID-token provider for customer applications; AWS documents SAML 2.0 for those, and OAuth 2.0 flows only for AWS-managed applications | None | A SAML-capable proxy, or federation into Cognito |
| Google identity | Works with Google as an OIDC provider for `sub` rules; Google ID tokens carry no group claim by default (**UNVERIFIED**) | Identity-Aware Proxy passes `x-goog-iap-jwt-assertion`, ES256, issuer `https://cloud.google.com/iap`, keys at a fixed URL with no discovery document. Claims are `email`, `sub` and `hd`, with no groups found | An `email` or domain selector, an IAP verifier mode with a fixed key URL and backend-service audience |

The console already verifies ES256 and ES384 signatures
([`console_oidc.rs`](../server/src/munarium-server/src/console_oidc.rs)), so
the IAP and ALB modes are about issuer, audience, key lookup and claim
mapping, not new cryptography. None of these gaps blocks a 1.7 listing:
the listing documents oauth2-proxy, and the gaps become unit M8.

## Lens specifics

**Models and licences.** Lens bakes in two models from Alibaba-NLP:
`gte-modernbert-base` for embeddings and `gte-reranker-modernbert-base` for
reranking, each pinned to a Hugging Face revision. Both model cards declare
Apache-2.0; neither upstream repository contains a LICENSE file, so Lens ships
the Apache-2.0 text beside the attribution. The training-data provenance review
is still pending, and the maintainer accepted shipping before that review
([model attribution](https://github.com/iokaio/munarium-lens/blob/5f6bca8d4dda0e29eac05e18777171854ea5aa07/scripts/model_attribution.txt)).
A marketplace listing is a new form of distribution, and Google and Microsoft
both require licence compliance for what a product contains, so the pending
review is a listing risk.

**CUDA image licence.** The CUDA image derives from `nvidia/cuda`. NVIDIA's
Docker Hub page says the images are governed by NVIDIA licences, linking the
NVIDIA Deep Learning Container License. The CUDA EULA lets only listed runtime
files be redistributed, with an application that adds material functionality.
Whether a derived image may be redistributed through a marketplace was not
verified; get a licence review before listing it.

**GPU instances.** The CUDA image is amd64 only.

| Cloud | Suitable NVIDIA instances (amd64) | arm64 |
|---|---|---|
| AWS | G4dn (T4), G5 (A10G), G6 (L4), G6e (L40S) | G5g (T4G), but there is no arm64 CUDA image |
| Azure | NCasT4_v3 (T4), NVadsA10_v5 (A10, fractional, aimed at graphics), NCads_H100_v5 (H100). NC_A100_v4 gets no new capacity | None found |
| Google Cloud | G2 (L4); N1 with T4, whose support ends on 1 August 2027 | Only A4X, which needs reserved capacity |

On Google, requesting a GPU in a deployer schema turns off assisted cluster
creation.

**Separate or bundled.** Bundle Lens CPU as an optional component. Lens only
serves Server, is enrolled and governed by Server, and has no production
qualification of its own yet. A separate Lens listing makes sense only when a
CUDA image is cleared and qualified, and then as a second plan or delivery
option of the same listing rather than a new product.

## Per-product packaging

| Option | For | Against |
|---|---|---|
| Three separate listings | Each product is independently versioned and reviewed | Three onboarding reviews, three scans and three support statements per cloud; Matrix and Lens cannot run alone; customers must align lockstep versions themselves |
| One bundle | One review and one install; the lockstep versions are fixed by the bundle | Needs an umbrella chart that vendors the Matrix and Lens charts |
| Both | Covers every buyer | Doubles listing maintenance |

**Recommendation: one bundle per cloud.** Name the listing Munarium. Install
Server always, with Matrix and Lens CPU as values-controlled components that
are off by default. The umbrella chart vendors the Matrix and Lens charts at
their release revisions, unpacked, as Azure requires. Revisit separate
listings if Matrix gains customers who run it against an existing Server.

## Work breakdown

Effort is in engineer-weeks and is rough. Units M1 to M7 and M9 need no cloud
account: they can be built and tested with kind, `helm lint`, `helm template`,
Microsoft's `container-package-app` verification and `terraform validate`. M11
is maintainer work, not engineering. M10 plans qualification but schedules no
run.

| Unit | Repository | Work | Acceptance criteria | Effort | Depends on |
|---|---|---|---|---|---|
| M1 Server chart for marketplaces | Server | External database mode from an existing Secret, with CNPG optional. Image digest values and one value per image. Wire `MUNARIUM_TOKEN_SECRET` and token Secrets. A marketplace values profile without demo tokens and with the gateway off | `helm lint` and `helm template` pass with Helm 3.19 or later. A kind install against an external PostgreSQL passes the existing verification. Rendering tests reject demo tokens in the marketplace profile. Existing values render unchanged | 1.5 | — |
| M2 TLS and secrets at install | Server, Matrix | The chosen certificate path (generated Job, cert-manager or customer Secret) and secret generation for tokens, applied across the three charts | A fresh kind install with no pre-created Secrets reaches Ready over HTTPS, and Matrix and Lens trust Server's CA. A re-install keeps existing Secrets | 1.5 | M1, M3 |
| M3 Lens Helm chart | Lens | New chart: CPU default, CUDA option with node selector and tolerations, bearer and TLS Secrets, probes, resources | Installs on kind, `/readyz` passes with the bearer, Server enrolls it in the integration test | 1.5 | — |
| M4 Matrix chart readiness | Matrix | Default image repository, digest values, marketplace values profile, no demo tokens | As M1, for Matrix | 0.5 | — |
| M5 Umbrella bundle chart | Server | `munarium` bundle that vendors the Matrix and Lens charts unpacked at their release revisions, with optional components off by default and lockstep versions set | One install brings up Server alone or all three. An upgrade from the previous bundle version keeps data. Uninstall leaves an external database untouched | 1.5 | M1, M2, M3, M4 |
| M6 Marketplace image tooling | Server, Matrix, Lens | A tool that copies platform manifests without attestation manifests, produces amd64-only indexes for Azure and Google, adds Google's annotation, signs the results and records the digest mapping. Pushing to a marketplace is a release operation that needs its own authorization | Local runs against a local registry produce indexes with no attestation manifests and correct annotations. The digest mapping verifies with cosign | 1 | — |
| M7a Azure package | Server | CNAB manifest, `createUiDefinition.json`, `mainTemplate.json`, `global.azure.images`, listing text | Microsoft's packaging tool verifies the bundle locally | 1.5 | M5, M6 |
| M7b AWS package | Server | Delivery option layout, chart and repository names, usage instructions covering data, encryption, backup, monitoring and cost | Chart passes AWS's lint and template rules locally. Usage instructions need no edit outside `values.yaml` | 1 | M5, M6 |
| M7c Google package | Server | Terraform module with the Helm provider, `goog-partner-solution` labels, resource requests and limits on every Pod, listing text | `terraform validate` passes. A rendering test asserts the label and limits on every Pod template | 1.5 | M5, M6 |
| M8 Console identity for cloud front doors | Server | Configurable group claim name, `email` and domain selectors, ALB and IAP verifier modes | Unit tests with fictional signed tokens for each mode, including wrong signer, issuer and audience refusals. The proxy sign-on guide documents Cognito, Google and both front doors | 2 | — |
| M9 Documentation | Server | Per-cloud install guides, support statement, data-handling and backup statement, verification of marketplace images | Linked from the docs index; link checks pass | 1 | M7a–c |
| M10 Qualification plan | Server | Test plans per cloud: install, upgrade, uninstall, external database, TLS and sign-on, with cost estimates and cleanup | Plans recorded. No run is scheduled until the maintainer approves resources | 0.5 | M7a–c |
| M11 Onboarding and legal | Maintainer | Seller accounts, agreements, offer terms, the AWS 90-day clause, model provenance and CUDA licence reviews | Decisions recorded | — | — |

**Order.** M1, M3, M4, M6 and M8 can run in parallel. M2 follows M1 and M3,
then M5, then M7a, M7b and M7c in the recommended cloud order, then M9 and M10.
Engineering effort is about 15 engineer-weeks, plus M11 and the qualification
runs.

A paid listing would add a metering unit per cloud (see
[What metering would require](#what-metering-would-require-in-the-products))
and billing qualification for each.

## Risks, costs and open questions

**Risks**

- **The AWS 90-day paid-version clause** may block a free open-edition
  listing while Munarium Enterprise exists.
- **Marketplace digests differ from Docker Hub digests.** Without signatures
  for the marketplace copies, customers cannot use the verification the
  project documents today.
- **Vulnerability findings create ongoing obligations.** AWS restricts a
  product with unresolved findings, and Azure blocks any finding of CVSS 7 or
  higher. Each listing commits the maintainer to timely rebuilds.
- **Images become public on Azure** through Microsoft's registry, even for
  private plans.
- **No cloud qualification exists.** The AKS example has never been applied,
  the gateway plane is unexercised and the Matrix chart has run only on kind.
- **Licences inside Lens.** The CUDA base image licence and the pending
  training-data review of the models could block the Lens component.
- **Support expectations.** Google expects enterprise readiness and AWS
  expects a support process, while the open edition promises no SLA.

**Costs**

- **Store fees** on paid public offers: AWS 20% for containers, Azure 3%,
  Google 3%. Free listings charge nothing (for AWS this is inferred from fees
  being calculated on contract value).
- **Qualification runs** need clusters, managed PostgreSQL and, for Lens on
  GPUs, GPU nodes on each cloud. All require separate maintainer approval.
- **Ongoing work per release:** copying and signing images, re-packaging,
  vulnerability remediation, and for AWS, 90 days of support for each
  restricted version.

**Open questions for the maintainer**

1. Should the 1.7 listings be free open edition only, or should Munarium
   Enterprise be listed, possibly through private offers?
2. Should AWS be asked about the 90-day clause before any AWS work starts?
3. Which offer terms should apply: each marketplace's standard contract, or
   custom terms built on Apache-2.0?
4. Which TLS path should a marketplace install use by default: a generated
   set, cert-manager or customer Secrets?
5. Is an external managed database the supported production mode for
   listings, with CNPG for evaluation only?
6. Should the Lens component wait for the training-data provenance review,
   and should the CUDA image be listed at all?
7. Which Ioka entity and which countries will sell, given each
   marketplace's eligibility rules?
8. Is unit M8 (cloud front-door sign-on) needed for 1.7, or is oauth2-proxy
   enough for the first listings?

## Sources

All pages were checked on 8 December 2026.

**AWS**

- [Adding a container product version](https://docs.aws.amazon.com/marketplace/latest/userguide/container-add-version.html)
- [Preparing your product](https://docs.aws.amazon.com/marketplace/latest/userguide/product-preparation.html)
- [Additional product types](https://docs.aws.amazon.com/marketplace/latest/userguide/additional-product-types.html) and [their pricing](https://docs.aws.amazon.com/marketplace/latest/userguide/additional-product-types-pricing.html)
- [Product submission](https://docs.aws.amazon.com/marketplace/latest/userguide/product-submission.html)
- [Containers Anywhere with License Manager](https://docs.aws.amazon.com/marketplace/latest/userguide/container-anywhere-license-manager-integration.html)
- [SaaS pricing models](https://docs.aws.amazon.com/marketplace/latest/userguide/saas-pricing-models.html)
- [Container product pricing](https://docs.aws.amazon.com/marketplace/latest/userguide/pricing-container-products.html)
- [Container billing integration](https://docs.aws.amazon.com/marketplace/latest/userguide/container-products-billing-integration.html)
- [Hourly metering with RegisterUsage](https://docs.aws.amazon.com/marketplace/latest/userguide/container-metering-registerusage.html)
- [Custom metering with MeterUsage](https://docs.aws.amazon.com/marketplace/latest/userguide/container-metering-meterusage.html)
- [Contract pricing with License Manager](https://docs.aws.amazon.com/marketplace/latest/userguide/container-license-manager-integration.html)
- [SaaS metering](https://docs.aws.amazon.com/marketplace/latest/userguide/metering-for-usage.html)
- [Getting started with container products](https://docs.aws.amazon.com/marketplace/latest/userguide/container-product-getting-started.html)
- [Listing fees](https://docs.aws.amazon.com/marketplace/latest/userguide/listing-fees.html)
- [Seller registration](https://docs.aws.amazon.com/marketplace/latest/userguide/registration-process.html)
- [Seller guide and eligibility](https://docs.aws.amazon.com/marketplace/latest/userguide/user-guide-for-sellers.html)
- [Container product policies](https://docs.aws.amazon.com/marketplace/latest/userguide/container-product-policies.html)
- [Container product information](https://docs.aws.amazon.com/marketplace/latest/userguide/update-container-product-info.html)
- [Container EULA](https://docs.aws.amazon.com/marketplace/latest/userguide/container-update-eula.html)
- [Standardized license terms](https://docs.aws.amazon.com/marketplace/latest/userguide/standardized-license-terms.html)
- [Refunds](https://docs.aws.amazon.com/marketplace/latest/userguide/refunds.html)
- [Usage instructions](https://docs.aws.amazon.com/marketplace/latest/userguide/ami-container-product-usage-instructions.html)
- [CloudFormation templates](https://docs.aws.amazon.com/marketplace/latest/userguide/cloudformation.html)
- [ALB user authentication](https://docs.aws.amazon.com/elasticloadbalancing/latest/application/listener-authenticate-users.html)
- [Cognito ID token](https://docs.aws.amazon.com/cognito/latest/developerguide/amazon-cognito-user-pools-using-the-id-token.html)
- [Cognito endpoints](https://docs.aws.amazon.com/cognito/latest/developerguide/federation-endpoints.html)
- [IAM Identity Center customer managed applications](https://docs.aws.amazon.com/singlesignon/latest/userguide/customermanagedapps.html) and [their SAML and OAuth support](https://docs.aws.amazon.com/singlesignon/latest/userguide/customermanagedapps-saml2-oauth2.html)
- [EC2 accelerated instance types](https://docs.aws.amazon.com/ec2/latest/instancetypes/ac.html)

**Microsoft**

- [Azure Container offers](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/marketplace-containers)
- [Kubernetes application technical assets](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/azure-container-technical-assets-kubernetes)
- [Container certification FAQ](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/azure-container-certification-faq)
- [Plan an Azure Application offer](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/plan-azure-application-offer)
- [Referencing Kubernetes apps from an Azure Application](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/referencing-kubernetes-apps-azure-app)
- [Transaction capabilities](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/marketplace-commercial-transaction-capabilities-and-considerations)
- [Metering service APIs](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/marketplace-metering-service-apis)
- [Create a Partner Center account](https://learn.microsoft.com/en-us/partner-center/account-settings/create-account)
- [Supported publisher countries](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/supported-countries-regions)
- [Tax details](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/tax-details-marketplace)
- [Standard Contract](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/standard-contract)
- [Certification policies](https://learn.microsoft.com/en-us/legal/marketplace/certification-policies)
- [Deploy a Kubernetes application from the marketplace](https://learn.microsoft.com/en-us/azure/aks/deploy-marketplace)
- [AKS cluster extensions](https://learn.microsoft.com/en-us/azure/aks/cluster-extensions)
- [SaaS fulfillment APIs](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/pc-saas-fulfillment-apis), [life cycle](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/pc-saas-fulfillment-life-cycle), [webhook](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/pc-saas-fulfillment-webhook) and [Entra ID for SaaS](https://learn.microsoft.com/en-us/partner-center/marketplace-offers/azure-ad-saas)
- [App Service tokens](https://learn.microsoft.com/en-us/azure/app-service/configure-authentication-oauth-tokens)
- [Container Apps authentication](https://learn.microsoft.com/en-us/azure/container-apps/authentication)
- [ID token claims](https://learn.microsoft.com/en-us/entra/identity-platform/id-token-claims-reference)
- [Application Gateway JWT validation](https://learn.microsoft.com/en-us/azure/application-gateway/json-web-token-overview)
- [Front Door authentication policy](https://learn.microsoft.com/en-us/azure/frontdoor/authentication-policy)
- GPU sizes: [NCasT4_v3](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/gpu-accelerated/ncast4v3-series), [NVadsA10_v5](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/gpu-accelerated/nvadsa10v5-series), [NC_A100_v4](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/gpu-accelerated/nca100v4-series), [NCads_H100_v5](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/gpu-accelerated/ncadsh100v5-series)

**Google**

- [Offer products](https://docs.cloud.google.com/marketplace/docs/partners/offer-products)
- [Kubernetes apps overview](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes)
- [Create a Kubernetes app package](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes/create-app-package)
- [Set up the Kubernetes app environment](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes/set-up-environment)
- [Select Kubernetes app pricing](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes/select-pricing)
- [Submit a Kubernetes app](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes/submitting)
- [Maintain a Kubernetes product](https://docs.cloud.google.com/marketplace/docs/partners/kubernetes/maintaining-product)
- [Terraform Kubernetes apps](https://docs.cloud.google.com/marketplace/docs/partners/terraform-kubernetes) and [their environment](https://docs.cloud.google.com/marketplace/docs/partners/terraform-kubernetes/set-up-environment)
- [Partner consumption tracking](https://docs.cloud.google.com/marketplace/docs/partners/terraform-kubernetes/partner-consumption-tracking)
- [Container image annotations](https://docs.cloud.google.com/marketplace/docs/partners/migrations/container-image-annotations)
- [VM products](https://docs.cloud.google.com/marketplace/docs/partners/vm), [their deployment package](https://docs.cloud.google.com/marketplace/docs/partners/vm/create-deployment-package) and [pricing](https://docs.cloud.google.com/marketplace/docs/partners/vm/select-pricing)
- [Deployment Manager deprecation](https://docs.cloud.google.com/deployment-manager/docs/deprecations)
- [SaaS technical integration](https://docs.cloud.google.com/marketplace/docs/partners/integrated-saas/technical-integration-setup) and [pricing](https://docs.cloud.google.com/marketplace/docs/partners/integrated-saas/select-pricing)
- [Private offers](https://docs.cloud.google.com/marketplace/docs/partners/offers)
- [Revenue share schedule](https://cloud.google.com/terms/marketplace-revenue-share-schedule) and [variable revenue share](https://docs.cloud.google.com/marketplace/docs/partners/migrations/variable-revenue-share)
- [Get started as a partner](https://docs.cloud.google.com/marketplace/docs/partners/get-started)
- [Receive payments](https://docs.cloud.google.com/marketplace/docs/partners/receive-payments)
- [Open-source compliance](https://docs.cloud.google.com/marketplace/docs/partners/open-source-compliance)
- [Autopilot and Standard comparison](https://docs.cloud.google.com/kubernetes-engine/docs/resources/autopilot-standard-feature-comparison)
- [IAP signed headers](https://docs.cloud.google.com/iap/docs/signed-headers-howto) and [IAP for GKE](https://docs.cloud.google.com/iap/docs/enabling-kubernetes-howto)
- [Compute Engine GPUs](https://docs.cloud.google.com/compute/docs/gpus)

**NVIDIA**

- [CUDA EULA](https://docs.nvidia.com/cuda/eula/index.html)
- [nvidia/cuda on Docker Hub](https://hub.docker.com/r/nvidia/cuda), which links the [NVIDIA Deep Learning Container License](https://developer.nvidia.com/ngc/nvidia-deep-learning-container-license) (licence text not read)

## Unverified points

- Whether the AWS 90-day paid-version clause applies to a fully Apache-2.0
  product, and whether free AWS listings pay no fee.
- Whether AWS ordinary container products accept multi-architecture indexes.
- Whether any marketplace accepts the Apache-2.0 licence alone as the offer
  terms.
- Azure: whether Kubernetes apps support custom meters (Microsoft's pages
  disagree), the exact `global.azure.images` field layout, Helm hook and CRD
  rules, and any enrollment fee.
- Google: whether the Terraform type is preferred to the deployer type,
  whether arm64 images are accepted, the "Partner Advantage" name and tiers,
  any vulnerability-fix deadline, and whether a no-SLA support statement
  satisfies the listing requirements.
- pgvector availability at PostgreSQL 16 on RDS, Aurora, Azure Database for
  PostgreSQL and Cloud SQL, and any marketplace guidance on managed databases.
- Google ID tokens without a groups claim, and the ID-token header in Azure
  Container Apps authentication.
- The redistribution terms of the NVIDIA Deep Learning Container License for
  derived images.
- Whether the published Server and Matrix image indexes still contain buildx
  attestation manifests after release assembly.
