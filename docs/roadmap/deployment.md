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
(Azure) and Google Cloud Marketplace is under analysis for 1.7. The proposal
is one free listing per cloud: Server always installed, with Matrix and Lens
CPU as optional components. It would use an Azure Kubernetes application, an
AWS container product with Helm delivery and a Google Terraform Kubernetes app.
The charts need an external database mode, install-time TLS and secrets, a
Lens chart and an umbrella bundle first. Seller onboarding and cloud
qualification need separate maintainer decisions and approval of paid
resources. See [Cloud marketplace listings](../marketplaces.md).

**1.6 today.** No listing exists. Install from the Docker Hub images and the
Server and Matrix Helm charts in their repositories.
