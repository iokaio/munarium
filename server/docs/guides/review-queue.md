# Review an item

Open **Review queue** at `/admin/reviews`. The open list includes items
awaiting an owner and items someone has taken. Filter by kind, state,
collection ID or assignee. Choose an ID to see the subject, its current
state and the latest actions.

The list is ordered by item ID. It does not show items in time order.
After an upgrade, **all earlier gate findings appear as open items**.
Each occurrence has its own ID, even if two messages at the same ledger
head are identical.

## Take an item and record the result

1. Select **Review assign** on an unassigned item. Enter your name if the
   console asks for it. Read the preview, type the item ID and confirm.
   The preview alone records no assignment.
2. Check the source. Use **Review release** to return the item to the
   queue. If an assignee leaves, a management reviewer can release that
   person's live assignment. The history records who released it. Anyone
   who wants to decide the item must first take it, including the reviewer
   who released it.
3. Sign in as the assignee with the same kind of credential. Choose a
   decision, optionally explain why, then select **Review decide**.
   Check the preview and type the item ID again. If another action changed
   the item, reload it and read the new history before proceeding.

| Subject | Decision | Optional result |
| --- | --- | --- |
| Flagged answer | `confirm` | None |
| Vocabulary proposal | `accept` | The current revision of that collection, newer than the proposed base |
| Disputed claim | `resolve` | The ID of a claim that directly supersedes the disputed claim |
| [Invalidated answer](certified-answers.md) | `acknowledge` | None |
| Gate finding | `acknowledge` | None |

Use `dismiss` for any kind when no follow-up is needed. Leave result
fields blank when dismissing. Reasons can contain up to 2,048 UTF-8 bytes.
They are retained customer content and other authorized reviewers can read
them. Keep secrets and copied source text out of the reason.

A decision leaves the answer, ledger, vocabulary and index unchanged.
For example, use the vocabulary operation separately to change a collection.
Then enter the resulting revision when accepting the proposal. The Server
checks that revision against the proposal's collection. If a new claim
superseded an assigned dispute, find it under **Ended** to record the
resolution with that claim ID.

## Read earlier actions

Open **Decided** for completed reviews. **Review reopen** returns a live
item to the unassigned list and preserves earlier decisions. **Ended** shows
why a subject left the open list, such as correction, withdrawal or
supersession. Withdrawn content is hidden. Expired turns and items outside
your current permissions can disappear entirely, including their history.

## Who can review

A management operator can review all five kinds. A view-only console
session can read the queue. A static `mgmt` credential can also use the
[review API](../api/rest.md#review-queue). Static `rw` and `ro` credentials
and installations with authentication disabled have no queue access.

Management can issue a named person a capability token with the explicit
`review` scope. [Application credentials](application-credentials.md) cannot
obtain it. The holder can review flags, proposals and invalidated answers within
current clearance. An invalidation notice names its certifier as the author.
It contains no evidence or answer text. No capability token can read a lineage today, so these reviewers
cannot see or work on disputed claims or gate findings. An assignment
does not preserve access after clearance or collection requirements change.

The Server refuses a decision when the reviewer's name matches the recorded
author, regardless of how either name was supplied. It marks separation
as checked only when both names come from capability tokens issued by
this Server. A console sign-in identifies a person in a different system.
A name supplied with a static credential is an assertion. Earlier flags
and proposals have a recorded name but no record of how it was obtained.

When no author is recorded, the item and decision say the author is
unknown. In all these cases a different reviewer can decide, but
separation remains unchecked. Treat the decision as a record of the
reviewer's conclusion. It does not establish independent approval.
