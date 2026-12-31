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
   `0.1.0-candidate.3` follows `0.1.0-candidate.2`. An incompatible change to an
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

## Differences that need a maintainer decision

The fixtures pin today's behavior on both sides. They change none of these.

- **Unlisted refusal code.** Server's client does not list `service_auth_required`.
  It reports `unauthorized` because the status is 401. Server's status check
  reports `service_auth_required`, also from the status alone.
- **Codes Lens never sends.** Server lists `deadline_exceeded`, `unknown_model`,
  `unknown_profile`, `unauthorized` and `forbidden`. Lens has none of these codes.
- **Order of -0.0 and 0.0.** The profile ties them and keeps the original order.
  Server sorts again and puts 0.0 first, so the order can differ from Lens's.
- **Retry after `inference_unavailable`.** Server may retry within its attempt
  limit and deadline. The Lens guidance for callers is to wait until readiness
  changes.
- **Reply headers.** Lens sends `Retry-After: 1` with `overloaded` and a JSON
  content type with every body. Server reads neither, so only the Lens replay
  detects a change to them.
- **`stage` in a refusal.** Server knows which stage it called and does not read
  this member. No decision is needed.
- **Deadline header.** Server sends `x-munarium-deadline-ms`. Lens ignores it.
- **Ready status.** Server's status check treats any 200 `/readyz` reply it can
  parse as ready. It does not read `status`, and it accepts an empty `stages`.
- **401 replies.** They omit `stage` and carry `Cache-Control: no-store`. The
  profile lists both as observed, not agreed.

## Not covered

The replay uses plain HTTP and the reference backend. `tests/tls.rs` covers the
TLS listener. The fixtures say nothing about model quality, the gte backends,
speed or a live deployment.
