<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Deployment and distribution

## Several Matrix deployments per Server

Support for managing several separate Matrix deployments from one Server
and console is planned for 1.7.

In 1.6, `MUNARIUM_MATRIX_BASE_URL` selects one Matrix deployment. For a
role-split deployment, `MUNARIUM_MATRIX_CONTROL_URL` selects the control
address of that same Matrix.

For 1.6, configure database data sources and document sources such as
Confluence together in one Matrix deployment.

## Cloud marketplace listings

Listing Munarium on the AWS Marketplace, the Microsoft commercial marketplace
and Google Cloud Marketplace is under analysis for 1.7. Only free
listings of the open suite are in scope. Each would install Server
with Matrix and Lens CPU as optional components. The options are an Azure
Kubernetes application, an AWS container product with Helm delivery and a
Google Terraform Kubernetes app.
The charts need an external database mode, install-time TLS and secrets, a
Lens chart and an umbrella bundle first. Seller onboarding and cloud
qualification need separate maintainer decisions and approval of paid
resources. See [Cloud marketplace listings](../marketplaces.md).

**1.6 today.** No listing exists. Install from the Docker Hub images and the
[Server chart](../../server/deploy/helm/munarium/README.md) and
[Matrix chart](../../matrix/deploy/helm/munarium-matrix/README.md).

## Lens Helm chart and a suite chart

**1.6 today.** Server and Matrix each have a Helm chart under `deploy/helm/`
in their component directory. The Matrix chart has Deployment and Service templates (one pair
per enabled Matrix role). Lens has no chart. Installing the suite means three
separate installs with values copied between them.

**Proposal.**
- A Lens chart with CPU and GPU variants, model delivery, TLS and
  readiness probes (M).
- An umbrella chart that installs Server with Matrix and Lens as optional
  components and wires their addresses, certificates and credentials
  together (M). The [marketplace analysis](../marketplaces.md) lists both
  as prerequisites for the listings.

## Tested deployment designs

Each supported target would have a reference design that has actually
been deployed and tested.

**1.6 today.** The [example AKS
Terraform](../../server/deploy/terraform/example-aks/README.md) passes
`terraform validate` but has never been applied end to end. No design
exists for EKS, GKE, Kubernetes on-premises or a single virtual machine.

**Proposal (L; cloud runs need approval of paid resources).** Reference
designs, each with an install guide, a validated values file and a
recorded test run:

| Target | Design |
|---|---|
| AKS, EKS, GKE | Terraform or equivalent, managed PostgreSQL, the cloud's object store, workload identity |
| Kubernetes on-premises | The umbrella chart, CloudNativePG (a PostgreSQL operator for Kubernetes), an S3-compatible store such as MinIO, cert-manager |
| Single virtual machine | Docker Compose with PostgreSQL and a local file store, for small or evaluation deployments |

### Dedicated suite per tenant

**Proposed deployment profile for review.** Allow an operator to reserve
one installation for one tenant, with its own Server, Matrix and Lens
workloads. A full three-component deployment includes all three. Record
omitted optional components explicitly and qualify that configuration
separately. One Server managing several Matrix deployments is a different
arrangement.

Provide repeatable installation instructions for two independent copies
on a supported target. Keep service discovery, identities, credentials,
databases, object storage, indexes, inference endpoints, caches and
backup destinations scoped to their installation. Require independent
access and restore controls. List any shared infrastructure, source
systems or external providers and their common failure modes. Document
when separate hosts, clusters or accounts are needed.

- Bind the reservation to the installation identity and tenant. Enforce it
  across provisioning, configuration import, credential changes and restore.
  Reject conflicting assignments. Make release of a reservation an explicit
  operator action after retirement and retention checks.
- Publish the observed assignment, component coverage, revision, observation
  time and verification limits through the
  [scoped capability report](operations.md#read-only-capability-report).
  Separate operator declarations from facts the service can verify. Omit
  infrastructure details and information about other tenants.
- Record per-installation capacity, minimum footprint, costs, upgrade
  order and recovery targets. Test independent scaling, upgrade and
  [restore](operations.md#coordinated-recovery-checks) under load while a
  second installation continues serving. Verify permitted and denied
  requests, including identical local names in the two installations.
- Repeat installation and verification offline for disconnected targets.
  Test for accidental reuse of endpoints, storage, model caches or backup
  credentials. A distinct release name or namespace alone proves no
  isolation.

## Installation without internet access

Many on-premises and regulated sites have no outbound internet access.

**1.6 today.** Images are pulled from Docker Hub and charts are read from
GitHub. Lens needs its model files. No guide describes installing into a
network that cannot reach the internet, and no test checks that the
products make no unconfigured outbound calls.

**Proposal (M).**
- A release bundle listing every image digest and chart version, for
  mirroring into a private registry.
- Lens model bundles that can be copied in and verified against their
  pinned manifests.
- An install guide for air-gapped networks.
- A CI test that runs the suite with outbound network access blocked and
  fails on any connection attempt that was not configured.

## OpenShift support

**1.6 today.** The three reviewed 1.6 source trees did not mention OpenShift.
OpenShift's default security policy runs containers under arbitrary user
IDs, without root and with a read-only root filesystem.

**Proposal (M).** Make the images and charts work under OpenShift's
restricted security policy. Add values for OpenShift Routes, and test on
an OpenShift cluster (needs a test environment).

## Production settings in the charts

**1.6 today.** The Server chart's templates are the deployment, builder,
CloudNativePG cell, gateway and MCP policy. Neither the Server nor the
Matrix chart creates network policies, pod disruption budgets or
autoscalers.

**Proposal (S to M).** Add these to every chart, each enabled by a value:
- network policies that allow only the cross-product calls the suite
  makes;
- pod disruption budgets;
- autoscalers on CPU or request rate, respecting the replica rules in the
  [clustering guide](../../server/docs/ops/clustering.md);
- topology spread across zones;
- documented resource requests and limits for each [reference
  size](operations.md#sizing-guide-and-performance-baselines).

## External database mode in the charts

**1.6 today.** Server can use any PostgreSQL through `MUNARIUM_DATABASE_URL`,
and the Matrix chart already reads its database URL from an existing Kubernetes
Secret without creating a database. However, the Server chart always creates an
in-cluster CloudNativePG cell. The [marketplace analysis](../marketplaces.md)
lists an external database mode in the Server chart as a prerequisite for the
listings.

**Proposal (S to M).**
- An external database mode in the Server chart (matching the Matrix chart) for
  Azure Database for PostgreSQL, Amazon RDS or Aurora, Cloud SQL, or the
  customer's own PostgreSQL.
- Optional sign-in with [cloud identity](identity.md#cloud-identity-for-server-deployments).
- A documented list of the database settings and extensions each product
  needs.
