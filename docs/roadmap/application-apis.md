<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: APIs for applications

Server and the client SDKs should give any application the same governed
access to originals, review state, query progress and shared evidence.
The operator console manages the service. Application authors own their
interfaces and workflows.

The shared-result requirements in U6 were requested on 10 December 2026.
They describe planned behavior. The proposed API design must preserve them.
Work unit IDs are stable so clients can track individual dependencies.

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
- **Locators.** For a PDF with text, a citation carries a page number and
  the rectangles of the cited lines. An Office file records no position of a
  line, so its citations carry no rectangle: a Word citation adds the page
  of the last save when the file records it consistently, and a workbook
  citation names the cell. Each missing part is named with its reason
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
- **Review.** Authorized reviewers can retrieve each page and its extracted
  fields, submit corrections and record an approval or rejection.
- **Approval.** A setting can require that approval comes from a different
  person than the uploader. Only approved versions are indexed.
- **Where it applies.** Collections choose whether review is required.
  Matrix connectors can feed the same queue.

**Size.** M to L.

### U3 Multi-collection answers

**What.** One question answered across several collections, with each
statement's citations showing which collection it came from.

**1.6 today.** Runbook sessions search permitted collections and omit
unreadable ones, while `POST /v1.2/query` queries up to 32 collections that
share a provider and tier and refuses the call if any named collection is
unreadable. Neither attributes statements by collection or reports conflicts
between collections.

**Design.**
- **Permissions.** Each collection is searched under the caller's own
  access. A hidden collection contributes no name, count or outcome. Only
  visible collections that went unsearched are reported.
- **Answer.** The answer keeps the evidence of each collection separate.
  Conflicts between collections are reported, never merged silently.
- **Evaluation.** [Frozen fictional cases](../benchmark/README.md#multi-collection-answers)
  check the [opt-in report](../../server/docs/guides/multi-collection.md) of
  runbook turns and of [single questions](../../server/docs/guides/multi-collection.md#ask-a-single-question).
  Accuracy with a real model remains unmeasured.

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

#### Bounded evidence reads

**Proposed for review with UX2.** An application checking several related
facts needs to explain which evidence it used and whether anything was
missing. Size this extension separately before scheduling it.

- Advertise supported read modes and limits. Accept a bounded list of
  independent, typed queries with field selection, stable ordering and a
  deadline. Authorize every member and filter rows and fields before
  aggregating. Apply [shared quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application).
- Distinguish current reads, reads pinned to an exact revision, historical
  reads and pages from a stable snapshot. Identify the effective date and
  knowledge cutoff separately where supported. Refuse unsupported semantics
  explicitly. A batch by itself promises no common snapshot.
- Return a correlation ID, status, completeness, safe source references
  and revision or cutoff per member. Distinguish a verified empty result
  from incomplete coverage, stale data and unavailability. Denials must
  reveal no protected identifiers, counts or existence information.
- Bind opaque continuations to the caller, scope, query and source version.
  Recheck access on every page and before delivery. On expiry or drift,
  require a restart. Let a caller revalidate references and access before
  relying on the result. State the time of that check.
- On cancellation or expiry, stop scheduling work, propagate cancellation
  where supported and discard late results. Expose consistent machine-readable
  outcomes across supported transports and client libraries.

Typed queries here may include filters, grouping and counts over one sealed
table. That would answer many simple questions without the agent-written code
proposed in [Code Mode](codemode.md).

**Acceptance.** Exercise a mixed batch, a source change between pages,
access loss during a read, an expired cursor, a legitimate zero and a
missing source. Verify the caller can distinguish safe outcomes without
learning anything about excluded records.

### U5 Shape changes without new collections

**What.** A collection can move to a new shape version without being
recreated.

**Design.** A new shape version triggers a rebuild of the collection's
index under the new shape. The rebuild is compared in shadow and switched
over with the existing cutover approval. Earlier versions remain
available for point-in-time reads.

**Size.** M to L.

### U6 Shared results with evidence and chat updates

**What.** A signed-in user can create a link to a result and its evidence.
Server checks access on every read and records each sharing and review
action. Links expire after 30 days by default, configurable by an
administrator. An authorized recipient can request a fresh answer for
the same query.

**Design.**
- **Saved result.** Share one immutable result: the question, answer,
  query scope and filters, answer status, generation time, as-of date,
  citations and evidence/version references. Return these together
  so the recipient can inspect what supported the answer. Sharing
  does not expose the sender's other questions or full conversation.
- **Link access.** The link requires sign-in and grants no permissions
  itself. Any user in the same tenant with access to the user UI may
  review it if their current privileges equal or exceed the sharer's
  relevant privileges recorded when sharing. This means at least the
  access level, all required compartments and the applicable resource
  and operation permissions; a higher role or access level alone is
  insufficient. The recipient must also currently be authorized to read
  every source and evidence item supporting the saved answer. Check on
  every opening and evidence read, not just when creating the link.
  Deny the whole answer when these checks fail, without revealing
  restricted content or whether it exists.
- **Current authority.** Sharing cannot preserve access after it has been
  withdrawn. Recheck that the sharer remains authorized to share the
  result, and that source retention and denial policies still permit
  access. An unavailable or removed evidence version is labelled as
  such, never silently replaced with current evidence. Retaining a link
  does not override [retention and legal holds](data-protection.md#data-residency-legal-hold-and-erasure).
- **Expiry and revocation.** Store an explicit expiry at creation using
  the tenant's admin-configured lifetime, initially 30 days. Expose it to
  the sender and recipient. Opening or updating a result does not extend
  the link's lifetime. Proposed policy: lifetime changes affect new
  links; existing links retain their expiry unless explicitly changed
  by an administrator. The sender or an administrator may revoke a link
  early. Expired or revoked links serve neither the saved result nor
  its evidence through the sharing route. Audit retention is separate
  from link expiry.
- **Audit.** Durably record link creation, re-sharing/link-copy actions
  in the UI, revocation, expiry and administrator lifetime changes.
  Record every opening, evidence review and explicit review confirmation,
  including repeat visits and denied attempts. An opening records access,
  not a claim that the person checked the sources. Records identify the
  tenant, actor, share and result IDs, action, time and outcome, with
  request correlation. Sharing or serving a review requires a durable
  audit record; sampled telemetry is insufficient. Do not put answer
  text, evidence content or access credentials into logs. Use the shared
  [audit export](compliance.md#audit-export-to-security-monitoring).
- **Update request.** Return the saved query and scope to the authorized
  recipient. Start a separate session for an explicit update.
  Run retrieval again against the latest available approved sources and
  indexes under the recipient's current identity, permissions and
  budgets. Never reuse the sender's credential or overwrite the shared
  snapshot. For a historical as-of query, make the change to the current
  date explicit before submission. Preserve the other query parameters;
  do not silently add collections because the recipient has more access.
  If the original scope is no longer accessible, explain that an update
  cannot cover it without naming restricted resources. Return the new
  answer, evidence and generation time separately, with a fresh session
  for follow-ups. Log the update request and outcome with a link to the shared
  result. Sharing the new answer is a separate audited action with its
  own expiry; it does not alter the original link.

**Validation.** Cover equal and higher privileges, a higher access level
without a required compartment, cross-tenant access, withdrawn grants,
repeated reviews, audit failure, default and configured expiry, revocation,
unavailable evidence, and chat updates after source changes. Confirm that
updates preserve the original snapshot and use the recipient's authority.

**Size.** M to L for Server and clients.

### U7 Evidence row reads

**What.** An application or agent can read a sealed table quickly and
correctly, and can tell when it has not received the whole table.

**1.6 today.**
- **Slow on large tables.** Every page request
  [reads and scans the whole table](../../server/src/munarium-server/src/evidence_api.rs).
  Reading 100,000 rows over MCP takes 500 requests of 200 rows, and 500 full
  scans.
- **Some rows come back wrong.** The row reader splits on every line break,
  including one inside a quoted value. It drops blank lines, which can be the
  only sign of a null in a one-column table. It returns the same empty text
  for a null and for an empty string. Two columns with the same name are
  merged into one.
- **Clients can count short.** The [Python](../../clients/python/src/munarium_client/models.py)
  and .NET models treat a missing `from`, `rows` or `has_more` as zero, empty
  or false. The Java model does the same for `from` and `has_more`. An
  incomplete reply can look like the last page.

**Design.**
- **UX11, paging.** Verify a table once and reuse it for the pages that
  follow, in a cache with a size limit. Check access again on every page.
  Raise the page limits as described in [Server limits](limits.md#evidence-mcp-and-reports).
  Replace the row reader with one that follows the sealed CSV rules exactly
  and refuses duplicate column names.
- **UX12, clients.** Require every page field in the Python, .NET and Java
  models, and check the Rust client. Add a helper that reads or counts a whole
  table. It checks that each page follows the last, that the total does not
  change and that the final page is marked as final. Any bad page fails the
  whole read. A verified empty table counts as zero.
- **UX13, measurement.** Link each evidence access record to the MCP call that
  made it, by adding a column. Count a whole-table read when the pages one
  token read from one table cover every row. Report totals and table sizes
  only, and never row content.

**Compatibility.** Returning null instead of empty text changes a reply that
applications may depend on. Decide whether it needs an opt-in or a new API
version before UX11 ships. **Decided 27 December 2026:** neither. From 1.7.0
the existing route returns null only where the sealed file holds a null, and
empty text for an empty string. The change is announced in the release notes.

**Acceptance.** Read tables with nulls, empty strings, line breaks inside
quotes, blank lines and duplicate column names. Paging, the client helper and
the sealed file must agree on every value and on the row count. Withdraw
access between two pages and confirm that the next page is refused, cached or
not. Remove each page field in turn and confirm that every client fails.

**Size.** M, S and S.

These units stand on their own. They are also the first work for
[Code Mode](codemode.md#what-comes-first) in release 1.7.0.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| UX1 | Original documents and page locators (U1) | Server, clients | M | None |
| UX2 | Answer details and progress events (U4) | Server, clients | S to M | Usage UR5 (U4) for timings |
| UX3 | Multi-collection answers (U3) | Server | M | Core C11 |
| UX4 | Intake review (U2) | Server | M to L | None |
| UX5 | Shape changes without new collections (U5) | Server | M to L | None |
| UX10 | Shared-result snapshots, authorization, audit, configurable expiry and update linkage (U6) | Server, clients | M to L | Existing query and evidence APIs; user identity and durable audit |
| UX11 | Faster, larger and correct evidence pages (U7) | Server | M | None |
| UX12 | Complete-page checks and a whole-table helper (U7) | Clients | S | None |
| UX13 | Measurement of whole-table evidence reads (U7) | Server | S | None |

## Decisions needed

Should a new lifetime policy change existing shares?
**Recommendation:** apply it to new links and
require an explicit, audited action to change an existing expiry.
The 30-day default and administrator configurability are requirements.
