# Lens wire fixtures, version 1 (candidate)

These files hold requests and the replies Lens gives, for every route and refusal
in the [endpoint profile](../../docs/reference/endpoint-profile.md). A reply is
its status, its exact body and five headers: `Allow`, `Cache-Control`,
`Content-Type`, `Retry-After` and `WWW-Authenticate`. Lens replays the cases in
its own tests. Munarium Server tests its client against a copy. A wire change
therefore fails a test before the two products run together.

The profile is still proposed, so the fixtures are a candidate. They record what
Lens 1.6 does; they do not accept the profile.

| File | Content |
|---|---|
| `VERSION` | The version of this set |
| `routes.json` | Successful replies for each route |
| `refusals.json` | Each refusal, for both stages, with the cases that fix which check comes first |
| `consumer-replies.json` | Replies a consumer must handle but Lens does not send, such as a repeated index |

In the first two files, `services` describes how the service is set up and
`authorization` says which bearer the caller sends. No credential is stored. A
`body` is the exact text, so member order and number spelling count. The running
release in `/readyz` is replaced by `0.0.0-fixture`.

Some cases record replies that the profile lists only as observed. An unknown
route returns 404 without a body, also when a configured bearer is missing. A
wrong method returns 405 with `Allow` and no body. On the four routes that need a
configured bearer, a wrong method without it returns 401 instead, also with
`Allow`. `/healthz` never asks for the bearer, so it keeps the 405.

## The required cases

Deleting a case must not go unnoticed. Lens lists every case with its status and
refusal code in `src/wire_fixtures_cases.txt`. Server keeps its own list in
`server/src/munarium-providers/tests/lens_wire_cases/required.txt`. Lens's own
tests, Server's provider test and Server's status check test each fail when the
fixtures and the list differ in either direction. Each list groups the cases that
show which refusal wins when more than one applies.

No tool writes these lists. They cannot tell whether a case still sends the
request its name describes, so read each changed request in review.

## Change the fixtures

Run these from `lens/`. The replies are rendered, so do not type them.

1. Edit or add a request in `routes.json` or `refusals.json`. Give a new case the
   reply `{"status": 0, "headers": {}, "body": ""}`.
2. Set `LENS_WIRE_FIXTURES_OUT` to an existing directory outside the repository
   and run `cargo test --locked --lib wire_fixtures`. The test fails and writes
   the replies it observed there.
3. Read each changed reply against the profile, then copy the file here. The
   replay now passes.
4. Add the new case to both lists of required cases.
5. Change `VERSION`. While the profile is proposed, raise the candidate number:
   `0.1.0-candidate.4` follows `0.1.0-candidate.3`. An incompatible change to an
   existing reply needs a maintainer decision first. No test compares `VERSION`
   with the previous set, so check it in review.
6. Delete the files in Server's copy and cut it again:

   ```sh
   python scripts/wire_fixtures.py --out ../server/src/munarium-providers/tests/fixtures/lens-wire-v1
   python scripts/wire_fixtures.py --check ../server/src/munarium-providers/tests/fixtures/lens-wire-v1
   ```

7. Decide what Server does with a new case in
   `server/src/munarium-providers/tests/lens_wire_fixtures.rs`. That test looks up
   a refusal by its status and code, and every other case by its name. A `/readyz`
   or `/v1/models` case also needs a line in `STATUS_CASES` in
   `server/src/munarium-server/src/inference.rs`.

Never edit Server's copy by hand. `fixtures.lock` lists a SHA-256 for each file,
and Server's test rejects a changed, missing or extra file without reading
`lens/`. The root test `scripts/test_lens_wire_fixtures.py` compares the two
copies.

## How Server handles the wire profile

- **Authentication.** Lens sends a 401 with `service_auth_required`,
  `WWW-Authenticate: Bearer` and `Cache-Control: no-store`. Server keeps that
  reason. Other 401 and 403 inference refusals use `unauthorized`. Neither
  reason permits a retry. The live status check still maps any 401 to
  `service_auth_required`.
- **Other endpoints.** Server also recognizes `deadline_exceeded`,
  `unknown_model`, `unknown_profile`, `unauthorized` and `forbidden`. Lens
  sends none of these codes.
- **Scores.** Server and Lens keep input order for equal scores, including
  `-0.0` and `0.0`.
- **Availability.** Server stops the call on `inference_unavailable`. A 503
  without a recognized code remains retryable.
- **Headers.** Lens sends JSON bodies with `Content-Type: application/json`
  and sends `Retry-After: 1` for `overloaded`. Server parses the body without
  checking its content type. For `overloaded` it waits until the indicated
  time only if another attempt remains and can start before the deadline.
  Server accepts whole seconds or an HTTP date. A missing header, zero
  seconds or a date in the past allows an immediate retry. An unreadable
  or repeated header stops retries.
- **Stage.** Authentication and readiness refusals omit `stage`. Server
  already knows the stage it requested and ignores this member.
- **Deadline.** Server sends the optional `x-munarium-deadline-ms` request
  header and enforces the deadline itself. Lens ignores the header.
- **Readiness.** A 200 needs `"status":"ready"` and at least one stage.
  Other valid reports are `not_ready`. An empty 200 shows reachability only
  (`unverified`, reason `readiness_not_reported`). Invalid JSON, including
  plain text `ok`, yields `invalid_reply`. Discovery is a separate check.

## Not covered

The replay uses plain HTTP and the reference backend. `tests/tls.rs` covers the
TLS listener. The fixtures say nothing about model quality, the gte backends,
speed or a live deployment.
