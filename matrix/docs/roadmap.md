# Matrix roadmap

This page lists work planned for Matrix after 1.6.0. A roadmap item is a
direction, not a capability: nothing here is available until it ships in a
release and appears in the [adapter support matrix](adapters/build-matrix.md).
The Munarium Server roadmap states the same SAP scope from the Server side
([Server roadmap, SAP connectors](https://github.com/iokaio/munarium/blob/integration/console-1.6.0/docs/roadmap.md#sap-connectors)).

## 1.7

### SAP connectors

SAP OData is the only SAP connector planned for Matrix in 1.7. SAP HANA and
legacy SAP ECC are follow-on options.

| Connector | Stage | Scope |
|---|---|---|
| SAP OData | First proof-of-concept deliverable (1.7) | One approved endpoint and entity-set allowlist; read-only extraction, bounded paging, schema checks and controlled evidence publication. Interactive query support only when explicitly implemented and tested. |
| SAP HANA | Follow-on option | A separate connector for approved reporting or calculation views where the customer permits database access. Qualify database privileges and business authorization separately. |
| Legacy SAP ECC | Follow-on option | Approved Gateway/OData services where available. An RFC/BAPI connector only for a demonstrated requirement and operations verified as read-only. |

**1.6 today.** Matrix 1.6.0 has no SAP connector. Where an existing adapter
applies, use the [landing adapter](adapters/build-matrix.md#landing) for
extracts, or a supported database adapter to read from a replica.

The [SAP connector design note](design/sap-connectors.md) explains how the
OData proof of concept fits Matrix's adapter interface, authentication,
evidence and refusals, what the follow-on connectors would need, and the
proposed work breakdown with open questions for the maintainer.

### Token validation library update

Matrix validates operator ID tokens with `jsonwebtoken` 10.4.0. `exp` is
required and must be a number. `nbf` is optional, because several identity
providers omit it, and must be a number when present.

Still to do: update the `rsa` crate used by the MySQL adapter and in the
tests of the document-source connectors once a stable patched release exists.

Server and Matrix are intended to run on private networks without public
internet exposure. [Server roadmap](https://github.com/iokaio/munarium/blob/5584c225bb15542d3983c1dd720d2d67d6fb54c6/docs/roadmap/README.md)
