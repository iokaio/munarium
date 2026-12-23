# SPDX-License-Identifier: Apache-2.0
"""Munarium Matrix — the Python client for the structured-evidence plane.

The client for Matrix. It speaks Matrix's REST API and nothing
else: there is no gRPC transport in this package.

What it deliberately does NOT do, mirroring the Rust client:

* **No sealing.** A manifest is a statement about work the *sealer* did. An
  SDK offering `seal_evidence` would invite an application to assert
  provenance it cannot vouch for. Evidence is read through the *server's*
  client, not this one.
* **No local validation.** `validate()` posts the YAML and returns Matrix's
  own findings. A client that carried its own copy of the rules would drift
  from the service that enforces them, and the drift would show up as an
  asset that validates here and is refused there.
* **No SQL.** Nothing in this surface takes a statement.

    from munarium_matrix import MatrixClient

    mx = MatrixClient("https://matrix.example", token="...")
    mx.apply(open("datasource.crm.yaml").read())
    outcome = mx.verify("open-pipeline-by-region")
    if outcome.failed:
        raise SystemExit(3)   # the same exit discipline as mxctl
"""

from ._client import (
    ApplyOutcome,
    AsyncMatrixClient,
    JobAccepted,
    MatrixClient,
    MatrixError,
    PromotionGates,
    PromotionStatus,
    Validation,
    ValidationFinding,
    VerifiedQuestion,
    VerifyOutcome,
    Version,
)
from ._folder import FOLDER_MEDIA_TYPES, FolderSource, FolderTarget, folder_scope_id
from ._query_documents import (
    LiteralBinding,
    QueryDocument,
    QueryDocumentRefusal,
    QueryDocumentSection,
    QueryDocumentSlice,
    SliceBinding,
)

__all__ = [
    "FOLDER_MEDIA_TYPES",
    "ApplyOutcome",
    "AsyncMatrixClient",
    "FolderSource",
    "FolderTarget",
    "JobAccepted",
    "LiteralBinding",
    "MatrixClient",
    "MatrixError",
    "PromotionGates",
    "PromotionStatus",
    "QueryDocument",
    "QueryDocumentRefusal",
    "QueryDocumentSection",
    "QueryDocumentSlice",
    "SliceBinding",
    "Validation",
    "ValidationFinding",
    "VerifiedQuestion",
    "VerifyOutcome",
    "Version",
    "folder_scope_id",
]

__version__ = "1.6.0"
