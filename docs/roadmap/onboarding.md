<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: First-value onboarding

Buyers judge a product in its first hour. Today a new team must:
- deploy Server, and Matrix and Lens if it needs them;
- provide TLS certificates;
- issue tokens;
- write runbook and shape YAML;
- create collections through the API or `mmctl`.

Only then do they see a first cited answer. This page proposes a path
from nothing to a first cited answer in under an hour, with no YAML and no
command line beyond one install command.

Nothing on this page is decided.

## 1.6 today

- **Trial.** The [root README](../../README.md#run-with-docker) has a
  one-command in-memory trial and a Compose file with PostgreSQL. The trial
  starts Server only, with no sample content, no Matrix and no Lens.
- **Getting started.** The [getting started
  guide](../../server/docs/guides/getting-started.md) walks through writes,
  a shape, a runbook, ingestion, index approval and retrieval, all through
  the API.
- **Console.** The [console](../../server/docs/guides/console.md) shows
  collections and runbooks, and approves runbook gates. It cannot create a
  collection, upload documents or author a runbook: "Use the API or
  `mmctl` to create collections, ingest documents, or apply Server
  definitions."
- **Certificates.** TLS is required by default since 1.6.0.
  `munarium-server tls-init` can generate local certificates, or a trial
  must supply certificates or set the explicit plaintext opt-out.

## Proposals

### O1 Trial bundle

**What.** One command that starts the whole suite with sample content,
ready to ask questions.

**Design.**
- **What starts.** A Compose profile with:
  - Server, Matrix, Lens (CPU) and PostgreSQL;
  - a local certificate authority that issues certificates for the trial
    only, so TLS stays on without manual steps;
  - a fictional sample corpus: policies, a product manual and a small
    sales database, with a ready collection, runbook and Matrix data view.
- **After start-up.** The console opens with a "Try a question" page that
  suggests questions whose answers cite documents and a verified number.
- **Limits.** Data is disposable, and the trial refuses to start on a
  non-loopback address unless a flag acknowledges it is not a production
  setup.

**Size.** M.

### O2 Setup wizard

**What.** A first-run wizard in the console that takes an administrator
from an empty deployment to a working collection.

**Design.** The wizard has five steps:
1. **Connect a source.** Upload files, a folder, SharePoint, OneDrive,
   Google Drive, Confluence or an object store. It uses Matrix document
   connectors where configured, or direct upload to Server.
2. **Choose who can see it.** Map source groups to access classes, or
   accept "only administrators" while testing.
3. **Pick a template.** Choose a shape and runbook template from the
   [template library](#o4-template-library), such as "policy handbook",
   "product support" or "contract register".
4. **Build.** Start ingestion and the index build, and show progress.
5. **Ask.** Approve the index and ask a first question, with citations.

Every step writes the same objects the API writes, so nothing created by
the wizard is special. The wizard can also export what it created as a
[configuration bundle](administration.md#configuration-as-code).

**Size.** M.

**Depends on.** O3 (collection creation and upload, OB3) and O4 (template
library, OB2).

### O3 Authoring in the console

**What.** Create and change collections, uploads, shapes, runbooks and
Matrix sources in the console, not only through the API.

**Design.**
- **Collections.** Create a collection, upload documents with drag and
  drop, see extraction results, and re-ingest.
- **Shapes and runbooks.**
  - Form-based editors that generate the same YAML the API accepts, with a
    YAML view for experts.
  - Validation runs as the operator types.
  - Saving creates a new version. Existing approval gates and version
    rules still apply.
- **Matrix sources.** Matrix source and asset editors already exist for
  some kinds in 1.6. They would be extended to the document connectors the
  wizard offers.
- **Reviewed writes.** Every save is a reviewed console write with a
  decision ID, like existing console writes.

**Size.** L.

**Depends on.** The console's move to templates in
[architecture Server item 9](architecture.md#9-the-console-is-html-strings-inside-the-server-binary)
makes this easier, but does not block it.

### O4 Template library

**What.** Ready-made shape and runbook templates for common use cases and
industries, which administrators preview, customize and save as their own
versioned definitions.

**Design.**
- **Contents.** Templates ship with Server as data files, versioned with
  each release. Each one contains:
  - a description and an intended use;
  - a recommended shape;
  - a runbook with retrieval settings;
  - example questions;
  - an evaluation set.
- **Coverage.** Use cases such as policy handbooks, product support,
  contract registers, IT runbooks, clinical procedures, research
  libraries and regulatory change. They connect to the
  [industry solution packs](solutions.md).
- **Using a template.** Saving a customized template creates an ordinary
  versioned definition. It still goes through validation and approval.

**Size.** M.

### O5 Hosted sandbox

**What.** A hosted sandbox where an evaluator can try the suite with sample
data, without installing anything. See [hosted trial](lifecycle.md#hosted-trial-and-sandbox).

**Size.** Business decision.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| OB1 | Trial bundle with sample corpus and trial certificates (O1) | Server (uses published Matrix and Lens images) | M | None |
| OB2 | Template library format and first ten templates (O4) | Server | M | None |
| OB3 | Console collection creation and upload (O3) | Server | M | None |
| OB4 | Console shape and runbook editors (O3) | Server | L | OB2 |
| OB5 | Setup wizard (O2) | Server, Matrix | M | OB2, OB3 |

## Decisions needed

1. **Sample corpus.** **Recommendation:** fictional, generated content
   with a published license, shipped as a separate image so production
   images stay lean.
2. **Trial certificates.** **Recommendation:** a trial-only certificate
   authority generated at first start, never reused, and refused outside
   loopback without an explicit flag.
3. **Template ownership.** **Recommendation:** generic templates are part
   of the open suite. Industry packs with deeper content can be offered
   separately; see the [edition boundary](lifecycle.md#edition-and-licensing-boundary).
