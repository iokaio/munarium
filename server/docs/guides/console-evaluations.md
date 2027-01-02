# Run an evaluation in the console

Server can ask a fixed set of questions, grade the answers and show the
result in the console. It uses the same question file, grading rules and
measures as [`mmctl eval`](evaluation-cli.md). It needs PostgreSQL and a signing
key for [access tokens](managing-key-and-secrets.md).

## Choose where the keys are

| | In the console | With `mmctl eval` |
|---|---|---|
| Who works | Server, also after you close the page | Your computer, while the command runs |
| Expected answers | In PostgreSQL, and so in every backup and standby | Only in your file |
| Access of the questions | A user ID, level and compartments that you enter | Your own API credential |
| Result | In the console and at `GET /v1/evaluations/{id}` | A local file |

Use `mmctl` if the expected answers must not enter Server. The page with the
form says the same before you upload a file.

## Start a run

1. Open **Evaluations → New evaluation**, or the link on the page of a
   runbook version.
2. Enter a runbook version with a completion, choose the
   [question file](evaluation-cli.md#prepare-the-questions), and enter the user
   ID, access level and compartments for the questions.
3. Enter the most model calls for the whole run and the extra calls for each
   question. Extra calls are embedding, reranking, statement support and other
   calls that Server does not count itself, with their retries. Server refuses a
   maximum below the calculated number. It does not enforce the extra calls.
4. Keep **Delete the keys when all answers are graded** if you do not need to
   see the expected answers again. The scores stay.
5. Store the questions. Nothing starts yet. Check the calculated number of
   model calls on the page of the run, then start it.

A file has at most 512 questions. The deployer can change this number with
[`MUNARIUM_EVALUATION_MAX_QUESTIONS`](../reference/settings.md). The file must also
fit into one console request.

You need the permissions `evaluation.start` and `token.issue`, because the
questions have the access of a token that you could issue. The credential of the
first sign-in cannot start a run. If two people must approve
`token.issue`, no evaluation can run in the console.

## What happens to a question

Server takes one question at a time from a run, or as many as you allowed.
`MUNARIUM_EVALUATION_PARALLEL` sets how many questions one Server asks at once
over all runs. The default is one for every eight database connections, and at least
one. Zero turns the work off on that Server. With several Servers, any of them
can continue a run.

Before each question, Server checks again that the person who started the run
still has both permissions. Otherwise, the run stops and says so. For a
person who signed in, the check uses the groups and roles of that sign-in with
the present mapping. Server then makes an access token for this question only.
The token is not stored. The question goes through the ordinary session routes, so the
access rules, quotas, budgets and audit records are those of any other question.

Server records that a question was sent before it sends it, and never sends it again.
If a Server ends during a question, the outcome is `interrupted`.
If Server has no free capacity, the run waits 30 seconds and continues. A run ends with an
invalid result if the visible indexes, the runbook or the model changed
during it.

**Stop** lets the questions that were sent finish. Another person with both
permissions can continue the run, and it then runs under that person's name.

## Where the keys are

One table of PostgreSQL holds the expected answers. Only the part of Server that
grades an answer reads it, after the answer is stored, and the page of the run for
people who may start runs. That page is not kept by the browser
(`Cache-Control: no-store`). No search, prompt, session, log, audit record, report
or export contains a key. The console action has the ID of the run only. The
REST reply has neither the keys nor the paths that a check expected.

Server cannot prevent a copy of the same file in your corpus. It refuses a
file whose bytes are already a source of the tenant. If a served passage has
the form of a question file and contains a question of the run, the run ends and its
result is invalid. An expected answer alone, such as `Blue`, is ordinary text and
does not end a run.

Delete the keys or the run on its page. A deletion does not change older
backups. Restoring one brings the keys back.

## Read the result

The measures are those of [`mmctl eval`](evaluation-cli.md#read-the-measures).
Check first whether the result is marked valid. Server keeps the answers in
their sessions, and the page reads them from there. It does not show an answer
if one of its sources was withdrawn, or if you may not read sessions. Sessions are
not deleted with a run.

Expert grades are not part of the console. Questions with `"expert": true` run and
stay without a grade. Use `mmctl eval export` with a local run for them.

`GET /v1/evaluations` lists the runs of the tenant and
`GET /v1/evaluations/{id}` returns one with its rows, for the management role.
See the [REST reference](../api/rest.md#evaluations).

## What is checked

Tests with a scripted model check the order of work, the grading, the loss of
a permission, the loss of a Server and the places where a key may be. No run with
a real model and no run with a large question set has been measured.
