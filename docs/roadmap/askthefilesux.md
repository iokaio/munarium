<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: User-facing experience

Munarium has no end-user experience of its own. The console is for
operators. End users reach Munarium through the API, the SDKs or an MCP
client. This page proposes:
- an end-user experience that meets people where they work;
- the Server capabilities that any user-facing application needs.

**Where the ideas come from.** The proposals draw on AskTheFiles, a
separate commercial document-intelligence application built on Munarium
Server. The page describes only its product-level patterns and the gaps
it had to work around in Server. It contains none of its code or
commercial details.

Nothing on this page is decided.

## 1.6 today

- **Operators.** The Server console is for operators: health, traffic,
  collections, runbooks, Matrix, inference, access and audit
  ([console guide](../../server/docs/guides/console.md)).
- **End users.** Users ask questions through the REST and gRPC API, the
  Rust, Python, .NET and Java SDKs, or MCP clients
  ([integrations](../ai/integrations.md)).
- **Missing surfaces.** There is no web app for end users, no Teams or
  Slack app, no Office add-in, and no embeddable components.

## What an application built on Munarium needs

AskTheFiles is a full user-facing application on Server. Building it
showed which parts of a good experience Munarium supports and which parts
the application had to build itself. The patterns below are worth keeping
in any Munarium user experience.

### Patterns to carry forward

| Pattern | What the user sees |
|---|---|
| Answer beside evidence | The answer and its supporting files side by side, with citations grouped by file version and a way to open the original at the cited place |
| Plain status labels | Supported, no answer found in the files, review needed, conflicting sources, access unavailable, and a dependency unavailable. The last is shown separately from "no answer" |
| As of a date | Ask as of a past date and see which document version applied then |
| Honest progress | Progress shows the real stages: access check, finding the governing document, retrieval, model and citation check. A question can be cancelled and kept for a retry |
| Fresh follow-ups | Follow-up questions run retrieval again rather than reusing the earlier answer |
| Suggested questions | Drawn only from approved examples |
| Feedback and review | Mark an answer useful or wrong, request a human review with a reference number, and confirm "I checked the sources" |
| Personal history | My questions, my review requests and notifications, kept for a configurable time |
| Role-aware help | Help on every page that matches the user's role, and never reveals hidden content |
| Not measured is not zero | Reports label missing values instead of showing zero, and hide small groups |
| Templates with review | A template library with preview, customize, validate, approve and switch over, and drafting a definition from sample files for a person to approve |
| No hints about restricted content | The interface never shows whether a restricted item exists |

### Gaps applications had to fill

Each gap is a candidate Server capability. Filling them in Server would
make every Munarium application simpler, AskTheFiles included.

| Gap | What applications do today | Proposed Server capability |
|---|---|---|
| Showing originals | Store originals themselves and map citations back to pages | [U1 original documents and page locators](#u1-original-documents-and-page-locators) |
| Document intake review | Build quarantine, OCR, page review and approval themselves | [U2 intake review](#u2-intake-review) |
| Questions across collections | Require a fixed runbook, or pre-filter unreadable collections and require identical provider settings on `POST /v1.2/query`, or query collections separately | [U3 multi-collection answers](#u3-multi-collection-answers) |
| Answer details | Cannot show the expanded query terms or separate retrieval and model time | [U4 answer details](#u4-answer-details-and-progress) |
| Streaming progress | Stream their own stage names, not Server's | U4 |
| Changing a collection's shape | Create a new collection for each shape version | [U5 shape changes without new collections](#u5-shape-changes-without-new-collections) |
| Model routing | Copy their own model routing rules into Server provider settings | Covered by [Model access](models.md) and the console provider editor |
| Template depth | Only a few settings are editable from a template | [Template library](onboarding.md#o4-template-library) and [console authoring](onboarding.md#o3-authoring-in-the-console) |
| Disposal | Carry out retention disposal by hand | [Legal hold and erasure](data-protection.md#data-residency-legal-hold-and-erasure) |
| SDK versions | Use an older SDK than the Server they call | [Support and version policy](lifecycle.md#support-and-version-policy) |

## Server capabilities for user-facing applications

### U1 Original documents and page locators

**What.** Server serves the original file of each cited document version,
and citations carry page coordinates an application can highlight.

**1.6 today.** `GET /v1.2/collections/{id}/publications/{publication_id}`
checks whether a caller may open a retained original and
`GET /v1/sources/{source_id}` returns source metadata, while the application
stores and serves the original file bytes itself.

**Design.**
- **Retrieval.** `GET` the original bytes of a document version, checked
  against the caller's access like any evidence read, and audited.
- **Locators.** For PDFs and Office files, a citation carries a page
  number and a region, as well as the existing paragraph or cell locator
  ([citation locators](../../server/docs/reference/citation-locators.md)).
- **Retention.** When retention removes the bytes, the original is no
  longer served, matching evidence purge behavior.

**Size.** M.

### U2 Intake review

**What.** An optional review step between upload and use, built into
Server.

**Design.**
- **States.** A document version can be held as "awaiting review" after
  extraction.
- **Review.** A reviewer sees the extracted text page by page beside the
  original, corrects fields, and approves or rejects.
- **Approval.** A setting can require that approval comes from a different
  person than the uploader. Only approved versions are indexed.
- **Where it applies.** Collections choose whether review is required.
  Matrix connectors can feed the same queue.

**Size.** M to L.

### U3 Multi-collection answers

**What.** One question answered across several collections, with each
statement's citations showing which collection it came from.

**1.6 today.** Runbook sessions search permitted collections and skip
unreadable ones, while `POST /v1.2/query` queries up to 32 collections that
share a provider and tier and refuses the call if any named collection is
unreadable. Neither attributes statements by collection or reports conflicts
between collections.

**Design.**
- **Permissions.** Each collection is searched under the caller's own
  access. A collection the caller cannot read is reported as skipped.
- **Answer.** The answer keeps the evidence of each collection separate.
  Conflicts between collections are reported, never merged silently.
- **Evaluation.** Answers across collections need their own frozen
  evaluation cases before this is enabled.

**Size.** M.

### U4 Answer details and progress

**What.** Server returns what an application needs to explain an answer
and show honest progress.

**Design.**
- **Progress events.** Streamed answers send stage events: access check,
  retrieval, rerank, model and citation check. Applications show real
  progress.
- **Details.** An answer can include:
  - the expanded query terms and vocabulary used;
  - the per-stage timings from [usage U4](usage.md#u4-where-the-time-goes);
  - the plain status of the answer: supported, no answer found, review
    needed, conflicting sources, access unavailable or dependency
    unavailable.

**Size.** S to M.

### U5 Shape changes without new collections

**What.** A collection can move to a new shape version without being
recreated.

**Design.** A new shape version triggers a rebuild of the collection's
index under the new shape. The rebuild is compared in shadow and switched
over with the existing cutover approval. Earlier versions remain
available for point-in-time reads.

**Size.** M to L.

## End-user surfaces

### E1 Munarium Ask: an open reference web application

**What.** A small, open web application for asking questions and reading
cited answers, built only on public Server APIs.

**Design.**
- **Features:**
  - the patterns above;
  - sign-in through OpenID Connect (OIDC);
  - a collection picker;
  - an as-of date;
  - answer beside evidence, with the original document view from U1;
  - feedback and review requests;
  - personal history;
  - role-aware help.
- **Access and design.** It is accessible to Web Content Accessibility
  Guidelines (WCAG) 2.2 level AA and works on laptops and phones.
- **Purpose.** It is a reference and a starting point. It is not intended
  to match a full commercial application.

**Size.** L.

### E2 Embeddable components

**What.** Web components that any organization can place in its intranet
or application:
- an ask box;
- an answer-with-citations view;
- a document viewer with highlights.

**Design.** They call Server with the signed-in user's token, and are
styled with the host page's theme.

**Size.** M.

### E3 Microsoft Teams and Slack apps

**What.** Ask questions in Teams and Slack and get cited answers in the
conversation.

**Design.**
- **Who can see the answer.** It is posted only to the person who asked,
  unless they choose to share it. When shared, it is checked against the
  access of everyone in the channel.
- **Citations.** They link to the evidence in Munarium Ask or the source
  system.
- **Sign-in.** Entra ID for Teams, and OIDC for Slack.

**Size.** M each.

### E4 Office add-ins

**What.** Ask from Word and Outlook, and insert a cited answer into a
document or reply.

**Design.** Citations are inserted as footnotes or links. Inserted text is
marked as coming from Munarium with its `as_of` date. After that it is the
author's text, outside Munarium's record.

**Size.** M.

### E5 Microsoft 365 Copilot and Copilot Studio

Covered in [Integrations](integrations.md#i2-microsoft-365-copilot-copilot-studio-and-foundry-agent-service).

## Relationship with AskTheFiles

AskTheFiles is a commercial application with its own scope, editions and
license. This roadmap proposes:
- **Open Server capabilities (U1 to U5).** Every application on Munarium
  benefits, including AskTheFiles.
- **An open reference application and components (E1 to E4).** These show
  the patterns and let teams start quickly.

Features specific to a commercial product stay in that product. Examples
are licensing, editions, deep industry content and delivery tooling.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| UX1 | Original documents and page locators (U1) | Server, clients | M | None |
| UX2 | Answer details and progress events (U4) | Server, clients | S to M | Usage UR5 (U4) for timings |
| UX3 | Multi-collection answers (U3) | Server | M | Core C11 |
| UX4 | Intake review (U2) | Server | M to L | None |
| UX5 | Shape changes without new collections (U5) | Server | M to L | None |
| UX6 | Munarium Ask reference application (E1) | New `munarium-ask` repository | L | UX1, UX2, direct sign-in |
| UX7 | Embeddable components (E2) | `munarium-ask` | M | UX6 |
| UX8 | Teams and Slack apps (E3) | `munarium-ask` | M each | Integrations IN3 (OAuth gateway) |
| UX9 | Word and Outlook add-ins (E4) | `munarium-integrations` | M | Integrations IN3 (OAuth gateway) |

## Decisions needed

1. **Open reference application.** Should Munarium ship its own end-user
   web application? **Recommendation:** yes, as a small open reference
   (E1) with embeddable components. Full-featured commercial applications
   remain separate products.
2. **Server gaps first.** Should U1 to U5 come before the reference
   application? **Recommendation:** yes. They benefit every application on
   Munarium, and E1 depends on U1 and U4.
3. **Where user-facing code lives.** **Recommendation:** a new
   `munarium-ask` repository, so web front-end tooling stays out of the
   Rust repositories.
