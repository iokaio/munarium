# Certify an answer

Certification lets a reviewer approve the exact answer to a recurring
question. A match returns the approved text with the review ID and date.
Server checks the caller and the evidence again for every use.

## Try it with a purchasing manual

Use PostgreSQL and an indexed collection called `manuals`. Finish upgrading
all replicas before enabling certification. An older replica can answer
normally, lacks the review operations and may reject the new request field.
Check `server.certified.answers.1` in the [capability report](../api/capabilities.md)
on each replica. Each collection starts with the feature off.

1. As the collection owner, use a named static write credential to send
   `PUT /v1.2/collections/manuals/certified-answers` with `{"enabled":true}`.
   Enable each collection in the question and each publication member that
   supplies evidence.
2. As Pat, send `POST /v1.2/query` with the following JSON.

   ```json
   {"collections":["manuals"],"question":"Who approves purchase orders?"}
   ```

3. As Lee, open **Review queue** in the console. Choose the answer under
   **Certified answers** and read the original reply and evidence. Check
   whether the manual supports the full answer. Choose **Certify answer**,
   explain why, check the preview and confirm with the displayed answer ID.
   The equivalent [REST operations](../api/rest.md#certified-answers) are
   `GET /v1/certified-answers`, `GET /v1/certified-answers/42`, then
   `POST /v1/certified-answers` with the following body. Replace 42 with the
   ID you read.

   ```json
   {"id":42,"reason":"Section 3 assigns approval to the supervisor."}
   ```

4. As a reader with access to the same evidence, ask the same question
   again. The query reply includes a field like the one below. A session
   turn carries this field inside `completion`, including in the transcript.

   ```json
   {"certification":{"id":42,"reviewed_at":"2027-01-05T14:02:00+00:00"}}
   ```

5. To request a fresh answer, add `"decline_certified":true` to the request.
   The evaluation runner does so for model answers. To withdraw approval,
   choose **Withdraw certification** and enter a reason, or send
   `POST /v1/certified-answers/42/withdraw` with `{"reason":"Recheck section 3"}`.
   Once withdrawal is confirmed, new questions cannot reuse that answer.
   A reply whose reuse committed just before withdrawal can still arrive.
   To stop capture and reuse throughout a collection, repeat step 1 with
   `{"enabled":false}`. Switching back on requires fresh reviews.

## What qualifies

Only a successful standalone query for today or the first completed turn
of a fresh session can be a candidate. Each entry point has its own records.
A reviewer cannot edit the answer or decide their own question. Reviewers
need [review authority](../api/rest.md#review-queue) and current access to
all the evidence. The history identifies asserted names on static credentials.
Keep sensitive information out of reasons.

Server must be able to read the current state of every input. It checks
the collection policy, active index, source, chunk, retention state and
the supporting facts and statements. This includes uncited inputs.
A fact layer needs complete inputs and static fact access. External tables,
counts, incomplete evidence, unsupported statements, unverifiable origins
and passages without a current PostgreSQL record cannot qualify. Earlier
turns without these records cannot be certified retroactively.

The `certified-question/1` rule applies Unicode NFC, removes outer whitespace,
joins each internal whitespace run with one space, folds case and drops
one final ASCII `?` or `.`. “WHO approves purchase orders.” matches the
example. “Who approves 2 purchase orders?” does not. Tenant, application,
collection set, filter, [conflict report option](multi-collection.md#ask-a-single-question)
and version must match. A session also needs the same
research profile, availability policy and pinned runbook. Later turns always run normally.

A miss, unavailable evidence or insufficient clearance follows ordinary
question handling without identifying a review. A hit skips model calls
and records zero new model tokens. It counts as one request against
[minute quotas](../ops/quotas.md), just like a fresh answer.
The usage report counts hits in
`certified_answers`. The `munarium_certified_answers_total` counter groups
them by `query` or `turn`. For an application or delegated grant, Server checks
the current issuance and registration, plus the current grant policy for a
delegated call. The audit trace identifies the issuance used for the new turn.

When an evidence update blocks a review decision, Server returns 409.
Read the current state before deciding again. A busy record can also
prevent capture or reuse. In that case the question follows the ordinary
path with the caller's current authority.

## When the evidence changes

An invalidation ends that review permanently. The queue gets one
`certification` item for a reviewed answer. The item points to the ID and
copies no question or evidence. A different reviewer can acknowledge it.
In the console, **Needs attention** counts the open items and links to them.
Only an operator who may change review items sees this entry. Server sends no
message, and the item names the reviewer who certified the answer.
Ask the question again and review the new candidate before reuse.

An index rebuild, policy revision or withdrawal does not by itself hide a
previously returned turn. Server checks current access to the collections,
runbook and any supporting facts using the retained review metadata.
The ordinary transcript retention rules still apply, including source denial.

The [retention inventory](../ops/retention-inventory.md) describes the
review copy and audit metadata. Parent session expiry, source denial,
hold or removal ends reuse. Source holds still protect the underlying
originals. The record limit defaults to 100,000 per tenant
(`MUNARIUM_CERTIFIED_MAX_RECORDS`, range 1 to 1,000,000). A candidate with
its evidence can occupy up to 2 MiB. If either limit prevents capture, the
caller still gets the ordinary answer.
