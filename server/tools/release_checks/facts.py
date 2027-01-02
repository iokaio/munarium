# SPDX-License-Identifier: Apache-2.0
"""Fact reads while the ledger and the table of claims change.

CHECK_POSTGRES_URL names a disposable PostgreSQL 16 with pgvector.

  same       every form of a fact read in 1.6.0 and in this Server, before and
             after the division of the claims
  pinned     pinned and current reads while eight writers append
  mixed      1.6.0 and this Server write to one lineage, and the update meanwhile
  readonly   a fact read writes nothing but its audit record
  unreadable a stored claim that Server cannot read
  owner      a database role that does not own the tables (about 11 minutes)
  start      two Servers check --claims stored claims together
  restore    a backup keeps the constraint and the parts

same, mixed, unreadable, owner, start and restore need --old-server.
"""

import itertools
import re
import threading
import time
from collections import Counter
from pathlib import Path

from common import Load, Stopped, need, main, until, world

CHECKED = "munarium_claims_checked"
PARTS = "munarium_claim_parts"
CONSTRAINT = "SELECT pg_get_constraintdef(oid) || convalidated::text FROM pg_constraint WHERE conname = 'claims_readable_1' AND conrelid = 'claims'::regclass"
CLAIMS = "SELECT count(*), md5(string_agg(md5((to_jsonb(c) - 'bucket')::text), '' ORDER BY tenant_id, id)) FROM (SELECT * FROM claims) c"
DOCS = Path(__file__).resolve().parents[2] / "docs"


def fill(data, roots, each, name="filled", parts=False):
    """Lineages with synthetic claims of 50 keys each. With `parts` they have the
    IDs of a divided table, otherwise those of 1.6.0. Returns the versions."""
    version = f"'memv-' || md5('{name}' || r)"
    bucket = f"lineage_bucket({version})" if parts else "0"
    plain = "'claim-' || left(h, 12) || '4' || substr(h, 14, 3) || 'a' || substr(h, 18)"
    of_bucket = "'claim-' || lpad(to_hex(b), 4, '0') || substr(h, 5, 8) || '8' || substr(h, 14, 3) || 'a' || substr(h, 18)"
    claim_id = of_bucket if parts else plain
    column, value = (", bucket", ", b") if parts else ("", "")
    old_root = ", in_bucket_0) SELECT 'example', {0}, {1}, false" if parts else ") SELECT 'example', {0}, {1}"
    data.sql(
        f"""
        INSERT INTO tenants (id, slug) VALUES ('example', 'example') ON CONFLICT DO NOTHING;
        INSERT INTO memory_versions (tenant_id, id, lineage_root_id)
        SELECT 'example', {version}, {version} FROM generate_series(1, {roots}) r;
        INSERT INTO lineage_heads (tenant_id, lineage_root_id, current_seq{old_root.format(version, each)}
          FROM generate_series(1, {roots}) r
            ON CONFLICT (tenant_id, lineage_root_id) DO UPDATE SET current_seq = excluded.current_seq;
        """
    )
    versions = [r[0] for r in data.rows(f"SELECT {version} FROM generate_series(1, {roots}) r")]
    # In steps, so that one transaction does not hold all of it.
    step = max(1, 1_000_000 // roots)
    for low in range(1, each + 1, step):
        high = min(each, low + step - 1)
        data.sql(
            f"""
            SELECT set_config('munarium.governance_writer', '1', false) \\g /dev/null
            INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value, scope_path, status, provenance, supersedes_id{column})
            SELECT 'example', {claim_id}, {version}, n, 'fact', 's' || n % 50, 'k', 'v' || n,
                   CASE WHEN n % 1000 = 7 THEN 'rare' ELSE 'scope.' || n % 20 END, 'accepted', 'witnessed',
                   CASE WHEN n > 50 THEN (SELECT {claim_id} FROM (SELECT md5('{name}' || r || '-' || n - 50) AS h) p) END{value}
              FROM generate_series(1, {roots}) r, generate_series({low}, {high}) n,
                   LATERAL (SELECT md5('{name}' || r || '-' || n) AS h, {bucket} AS b) x;
            """
        )
    data.sql("ANALYZE claims")
    return versions


def retire_old_server(data, report):
    """Lets ten minutes pass for the heartbeat of 1.6.0."""
    report.note("The heartbeat of 1.6.0 was deleted instead of waiting ten minutes for the division.")
    data.sql("DELETE FROM server_replica_heartbeats WHERE version LIKE '1.6%'")


def checked(server, seconds=300):
    until(seconds, "the check of the stored claims", lambda: server.metric(CHECKED) == 1)


def lineage(server):
    """A root, its children and a grandchild, with replaced, corrected and
    disputed claims, scopes, and claims of the root after it had children."""
    root = server.version()
    claims = {}

    def add(version, key, value, **more):
        answer = server.claim(version, key, value, **more)
        need(answer.status == 200, f"an append answered {answer}")
        claim = answer.body["claim"]
        claims[version, key] = claim["id"]
        return claim

    for n in range(30):
        add(root, f"k{n % 12}-{n}", f"r{n}", scope_path=("a", "a.b", "a.b.c", "d")[n % 4])
    for n in range(4):
        add(root, f"k{n}-{n}", f"again{n}", supersedes_id=claims[root, f"k{n}-{n}"])
    first = server.version(root)
    second = server.version(root)
    for n in range(8):
        add(first, f"f{n}", f"f{n}", scope_path="a.b")
        add(second, f"s{n}", f"s{n}")
        # 1.6.0 gives the parent the same numbers as its children here.
        add(root, f"late{n}", f"late{n}", scope_path="a")
    add(first, "k5-5", "changed in the child", supersedes_id=claims[root, "k5-5"])
    add(second, "k6-6", "other value")
    grand = server.version(first)
    add(grand, "f1", "changed below", supersedes_id=claims[first, "f1"])
    return [root, first, second, grand]


FORMS = list(itertools.product((None, 1, 5, 50, 1000), (None, "a", "a.%25", "none"), (None, "accepted", "disputed", "accepted,disputed")))


def every_read(server, versions, pins):
    found = {}
    for version in versions:
        for pin in pins:
            for limit, scope, statuses in FORMS:
                answer = server.call(
                    "GET",
                    f"/v1/versions/{version}/facts?"
                    + "&".join(f"{k}={v}" for k, v in (("as_of_seq", pin), ("limit", limit), ("scope_prefix", scope), ("statuses", statuses)) if v is not None),
                )
                need(answer.status == 200, f"a read answered {answer}")
                found[version, pin, limit, scope, statuses] = answer.body["facts"]
    return found


def differences(old, new):
    """Reads with another result. Claims with equal numbers had no order in 1.6.0,
    so their order among each other, and which of them a limit cuts off, may
    differ. The numbers stay in their order, and no claim is answered twice."""
    wrong, ties = [], 0
    for form, before in old.items():
        after = new[form]
        if before == after:
            continue
        version, pin, limit, scope, statuses = form
        numbers = [c["seq"] for c in before]
        if [c["seq"] for c in after] != numbers or len({c["id"] for c in after}) != len(after):
            wrong.append(form)
            continue
        whole = {c["id"]: c for c in old[version, pin, None, scope, statuses]}
        count = Counter(c["seq"] for c in whole.values())
        other = {c["id"] for c in before} ^ {c["id"] for c in after}
        if all(c["id"] in whole and whole[c["id"]] == c for c in after) and all(count[whole[i]["seq"]] > 1 for i in other):
            ties += 1
        else:
            wrong.append(form)
    return wrong, ties


def same(args, report, stack):
    """Reads of a lineage from 1.6.0 give the same claims after the update."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    versions = lineage(old)
    heads = [int(r[0]) for r in data.rows("SELECT DISTINCT seq FROM claims ORDER BY 1")]
    pins = [None, *(heads[len(heads) * n // 6] for n in range(1, 6))]
    before = every_read(old, versions, pins)
    tied = data.value("SELECT count(*) FROM (SELECT seq FROM claims GROUP BY seq HAVING count(*) > 1) t")
    report.check("parents and children have equal numbers in the fixture", int(tied) > 0, tied)
    need(old.stop() == 0, "1.6.0 did not stop in order")
    new = here.server(args.server, "new")
    checked(new)
    report.check("the claims are not divided yet", new.metric(PARTS) in (None, 0), new.metric(PARTS))
    wrong, ties = differences(before, every_read(new, versions, pins))
    report.check(f"{len(before)} reads are equal to those of 1.6.0", not wrong, wrong[:5])
    report.measure("reads_that_differ_only_among_equal_numbers", ties)
    new.stop()
    retire_old_server(data, report)
    new.start()
    until(120, "the division", lambda: (new.metric(PARTS) or 0) > 1)
    again = every_read(new, versions, pins)
    wrong, _ = differences(before, again)
    report.check("and equal after the division", not wrong, wrong[:5])
    unordered = [form for form, found in again.items() if [(c["seq"], c["id"]) for c in found] != sorted({(c["seq"], c["id"]) for c in found})]
    report.check("claims with equal numbers are in the order of their IDs", not unordered, unordered[:5])


def pinned(args, report, stack):
    """A pinned answer stays, and the parts of a current one belong together."""
    here = world(args, stack)
    a, b = (here.server(args.server, name) for name in "ab")
    checked(a)
    root = a.version()
    child = a.version(root)
    for n in range(20):
        need(a.claim(root, f"start{n}", "x", scope_path="a").status == 200, "an append")
    serial = itertools.count()

    def append(number):
        server, version = (a, b)[number % 2], (root, child)[number % 4 // 2]
        n = next(serial)
        answer = server.claim_again(conflicts, version, f"w{n}", "x", scope_path=("a", "b")[n % 2])
        return None if answer.status == 200 else repr(answer)

    kept, wrong, mixed, conflicts = [], [], [], []

    def read(number):
        server, version = (a, b)[number % 2], (root, child)[number % 2]
        answer = server.good("GET", f"/v1/versions/{version}/facts?limit=30")
        head, facts = answer["head_seq"], answer["facts"]
        # The head belongs to these facts: the same read at this head, in full.
        whole = server.facts(version, as_of_seq=head)
        if any(c["seq"] > head for c in facts) or whole[-30:] != facts:
            mixed.append((version, head))
        scoped = server.facts(version, as_of_seq=head, scope_prefix="a")
        if scoped != [c for c in whole if c.get("scope_path") == "a"]:
            wrong.append(("scope", version, head))
        with lock:
            kept.append((version, head, whole))
            old = kept[len(kept) // 2]
        if server.facts(old[0], as_of_seq=old[1]) != old[2] or server.facts(old[0], as_of_seq=old[1], limit=30) != old[2][-30:]:
            wrong.append(("later", *old[:2]))

    lock = threading.Lock()
    with Load(append, threads=8) as writers, Load(read, threads=4) as readers:
        time.sleep(args.seconds)
        # A read by its part is allowed only with this constraint.
        here.database.sql("ALTER TABLE claims DROP CONSTRAINT claims_readable_1")
        for _ in range(20):
            need(read(0) is None and read(1) is None, "a read")
    report.measure("appends", writers.figures())
    report.measure("head_conflicts_tried_again", len(conflicts))
    report.measure("rounds_of_six_reads", readers.figures())
    report.check("no append failed", not writers.failures, writers.failures[:3])
    report.check("no read failed", not readers.failures, readers.failures[:3])
    report.check("the newest facts and the head of one answer come from one moment", not mixed, mixed[:5])
    report.check("a pinned read by limit or scope equals the full one, also later and without the constraint", not wrong, wrong[:5])


def mixed(args, report, stack):
    """The numbers of a lineage while 1.6.0 and this Server write to it."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    old.version()
    fill(data, 20, max(1, args.claims // 20))
    root = old.version()
    child = old.version(root)
    log, conflicts = [], []
    lock = threading.Lock()
    serial = itertools.count()

    def append(server, number):
        began = time.monotonic()
        answer = server.claim_again(conflicts, (root, child)[number % 2], f"{server.name}{next(serial)}", "x")
        if answer.status != 200:
            return repr(answer)
        with lock:
            log.append((began, time.monotonic(), server.name, answer.body["claim"]["seq"]))

    with Load(lambda n: append(old, n), threads=6) as of_old:
        time.sleep(5)
        alone = of_old.seconds[:]
        new = here.server(args.server, "new")
        with Load(lambda n: append(new, n), threads=6) as of_new:
            time.sleep(args.seconds)
    report.measure("appends_of_1.6.0_before_the_update_ms", round(max(alone) * 1000))
    report.measure("appends_of_1.6.0_ms", of_old.figures())
    report.measure("head_conflicts_of_1.6.0", conflicts.count("old"))
    report.measure("head_conflicts_of_this_server", conflicts.count("new"))
    report.measure("appends_of_this_server_ms", of_new.figures())
    report.check("no append of 1.6.0 failed while the migrations ran and after them", not of_old.failures, of_old.failures[:3])
    report.check("no append of this Server failed", not of_new.failures, of_new.failures[:3])
    ended = sorted((end, seq) for _, end, _, seq in log)
    wrong, place, highest = [], 0, 0
    for began, _, name, seq in sorted(log):
        while place < len(ended) and ended[place][0] < began:
            highest = max(highest, ended[place][1])
            place += 1
        if name == "new" and seq <= highest:
            wrong.append((seq, highest))
    report.check("this Server never gives a number at or below one of the lineage", not wrong, wrong[:5])
    report.measure("numbers_given_twice_in_the_lineage_by_1.6.0", len(log) - len({r[3] for r in log}))


def readonly(args, report, stack):
    """The reads change no table but those of the audit."""
    here = world(args, stack)
    data = here.database
    a = here.server(args.server, "a")
    checked(a)
    versions = lineage(a)
    until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
    claim = a.facts(versions[0])[0]["id"]
    session = ("SELECT relname, n_tup_ins + n_tup_upd + n_tup_del FROM pg_stat_user_tables")

    def writes():
        # A backend reports its figures at most once a second when it is idle.
        time.sleep(3)
        return {name: int(count) for name, count in data.rows(session)}

    def changed(seconds_or_act):
        before = writes()
        seconds_or_act()
        after = writes()
        return {name: count - before.get(name, 0) for name, count in after.items() if count > before.get(name, 0)}

    quiet = changed(lambda: time.sleep(5))

    def reads():
        for _ in range(50):
            for version in versions:
                a.facts(version)
                a.facts(version, limit=5)
                a.facts(version, scope_prefix="a", as_of_seq=12)
                for part in ("head", "lineage", "anchors", "promises", "context"):
                    a.good("GET", f"/v1/versions/{version}/{part}")
            a.good("GET", f"/v1/claims/{claim}")

    tenants = data.value("SELECT xmin, xmax, ctid FROM tenants")
    busy = changed(reads)
    # A lock on the row would leave its transaction there.
    after = data.value("SELECT xmin, xmax, ctid FROM tenants")
    report.check("no read locks the row of the tenant", after == tenants != "", (tenants, after))
    # The cleanup of old records notes its turn once, up to a minute after the start.
    allowed = re.compile(r"interaction|audit|heartbeat|cleanup_turns")
    wrong = {name: count for name, count in busy.items() if name not in quiet and not allowed.search(name)}
    report.measure("rows_written_during_1650_reads", busy)
    report.check("only audit tables were written", not wrong, wrong)
    report.note("gRPC reads use the same store functions. The reads from a standby are in the checks of the standby.")


def unreadable(args, report, stack):
    """One stored claim with a value that Server does not know."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    bad, good = old.version(), old.version()
    for version in (bad, good):
        for n in range(5):
            need(old.claim(version, f"k{n}", "x").status == 200, "an append")
    data.sql(
        "SELECT set_config('munarium.governance_writer', '1', false);"
        f"UPDATE claims SET status = 'withdrawn' WHERE version_id = '{bad}' AND key = 'k2'"
    )

    def reads(server, version):
        return [server.call("GET", f"/v1/versions/{version}/facts{q}").status for q in ("", "?limit=1", "?scope_prefix=a")]

    def write(server, version):
        return server.claim(version, "k9", "y").status

    before = reads(old, bad), write(old, bad)
    old.stop()
    new = here.server(args.server, "new")
    until(60, "the warning", lambda: new.said("violated by some row"))
    report.check("Server starts and reports that the claims are not checked", new.metric(CHECKED) == 0, new.metric(CHECKED))
    after = reads(new, bad), write(new, bad)
    report.check("reads and appends of that version fail as in 1.6.0", after == before and 200 not in (*before[0], before[1]), (before, after))
    after = reads(new, good), write(new, good)
    report.check("another version works in full", after == ([200] * 3, 200), after)
    report.check("the table is not divided", new.metric(PARTS) in (None, 0), new.metric(PARTS))
    count = new.log().count("violated by some row")
    report.check("the warning came once", count == 1, count)
    new.stop()
    data.sql(
        "SELECT set_config('munarium.governance_writer', '1', false);"
        "UPDATE claims SET status = 'disputed' WHERE status = 'withdrawn'"
    )
    new.start()
    checked(new)
    after = reads(new, bad), write(new, bad)
    report.check("after the correction of the row all works", after == ([200] * 3, 200), after)


def statements(file, word):
    """The SQL of the guide, so that the check also covers the text."""
    blocks = re.findall(r"```sql\n(.*?)```", (DOCS / file).read_text(encoding="utf-8"), re.S)
    found = [b for b in blocks if word in b]
    need(len(found) == 1, f"{file} has {len(found)} blocks with {word}")
    return found[0]


def owner(args, report, stack):
    """Server with a role that does not own the tables, until the owner has run
    the statements of the guides."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    version = old.version()
    for n in range(5):
        need(old.claim(version, f"k{n}", "x").status == 200, "an append")
    old.stop()
    # The owner runs the migrations. Because of 1.6.0 nothing is divided then.
    first = here.server(args.server, "owner")
    checked(first)
    first.stop()
    role, password = f"{data.name}_app", "throwaway"
    stack.callback(lambda: data.sql(f"DROP OWNED BY {role}; DROP ROLE {role}"))
    data.sql(
        f"ALTER TABLE claims DROP CONSTRAINT claims_readable_1; DELETE FROM server_replica_heartbeats;"
        f"CREATE ROLE {role} LOGIN PASSWORD '{password}';"
        f"GRANT USAGE, CREATE ON SCHEMA public TO {role};"
        f"GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE ON ALL TABLES IN SCHEMA public TO {role};"
        f"GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO {role}; GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO {role}"
    )
    a = here.server(args.server, "a", MUNARIUM_DATABASE_URL=data.url(role, password), MUNARIUM_GATE_READS="keyed")
    until(60, "the first look", lambda: a.said("the indexes for append checks by key are missing"))
    report.check("the claims count as not checked", a.metric(CHECKED) == 0, a.metric(CHECKED))
    lines = a.log().splitlines()
    for what, text, guide in (
        ("the check of the claims", "its owner must add the constraint claims_readable_1", "server-1.7.md#check-that-stored-claims-can-be-read"),
        ("the indexes", "the indexes for append checks by key are missing", "rest.md#append-checks-on-large-versions"),
    ):
        found = [line for line in lines if text in line]
        report.check(f"one warning about {what} names the guide", len(found) == 1 and guide in found[0], found)
    report.check("reads are complete", len(a.facts(version)) == 5 and len(a.facts(version, limit=2)) == 2)
    report.check("an append is accepted", a.claim(version, "k5", "x").status == 200)

    def reads(kind):
        return a.metric(f'munarium_gate_reads_total{{read="{kind}"}}') or 0

    report.check("it has read all claims", reads("whole") >= 1 and reads("keyed") == 0, a.metrics())
    data.sql(statements("guides/server-1.7.md", "ADD CONSTRAINT claims_readable_1"))
    data.sql(statements("api/rest.md", "CREATE INDEX CONCURRENTLY claims_newest_of_key"))
    began = time.monotonic()
    until(700, "the next look", lambda: a.metric(CHECKED) == 1, every=2)
    report.measure("seconds_until_server_saw_the_work_of_the_owner", round(time.monotonic() - began))
    until(60, "the indexes", lambda: a.said("the indexes for append checks by key are ready"))
    before = reads("keyed")
    report.check("an append is accepted again", a.claim(version, "k6", "x").status == 200)
    report.check("and now reads by key", reads("keyed") > before, a.metrics())
    until(60, "the word about the division", lambda: a.said("the database role may not change the table claims; set MUNARIUM_DATABASE_DIRECT_URL"))
    # The warning and the guide say that the address of the owner is enough.
    a.env["MUNARIUM_DATABASE_DIRECT_URL"] = data.url()
    a.stop()
    try:
        a.start()
        refused = ""
    except Stopped as error:
        refused = str(error).rsplit("startup error:", 1)[-1]
    report.check("with the address of the owner Server starts", not refused, refused)
    if refused:
        # Server takes the address to mean a connection pooler. The rest of the
        # case runs with the settings that it then asks for.
        data.sql(
            f"ALTER ROLE {role} SET idle_in_transaction_session_timeout = '60s';"
            f"ALTER ROLE {role} SET plan_cache_mode = 'force_custom_plan'"
        )
        a.start()
    until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
    report.check("with the address of the owner the claims are divided", a.claim(version, "k7", "x").status == 200)
    fresh = a.version()
    report.check("and the role can write to the new parts", a.claim(fresh, "k", "x").status == 200)


def start(args, report, stack):
    """Two Servers start together on many stored claims, with appends meanwhile."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    old.version()
    versions = fill(data, 20, max(1, args.claims // 20))
    stored = data.value("SELECT count(*) FROM claims")
    old.stop()
    retire_old_server(data, report)
    a = here.server(args.server, "a")
    serial = itertools.count()

    def append(server, n):
        answer = server.claim(versions[n], f"new{next(serial)}", "x")
        return None if answer.status == 200 else repr(answer)

    with Load(lambda n: append(a, n), threads=8) as load:
        began = time.monotonic()
        b = here.server(args.server, "b")
        for server in (a, b):
            checked(server, 900)
        report.measure("seconds_until_both_report_the_check", round(time.monotonic() - began, 1))
        for server in (a, b):
            until(900, "the division", lambda s=server: (s.metric(PARTS) or 0) > 1)
        time.sleep(5)
    report.measure("appends_ms", load.figures())
    report.check("no append failed", not load.failures, load.failures[:3])
    report.check(f"no append took {args.slack} ms longer than the median", max(load.seconds) * 1000 <= load.figures()["median"] + args.slack, load.figures())
    kept = data.value("SELECT count(*) FROM claims_00000")
    report.check("the stored claims are in the first part", int(kept) >= int(stored), (stored, kept))
    valid = data.value(CONSTRAINT)
    report.check("the constraint is there and checked", valid.endswith("true"), valid[-100:])


def restore(args, report, stack):
    """A backup with pg_dump and a restore keep the constraint and the parts."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    versions = lineage(old)
    old.stop()
    retire_old_server(data, report)
    a = here.server(args.server, "a")
    checked(a)
    until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
    for version in versions:
        need(a.claim(version, "before the backup", "x").status == 200, "an append")
    answers = {v: a.facts(v) for v in versions}
    parts = a.metric(PARTS)
    a.stop()
    data.dump(args.work / "claims.dump")
    copy = data.restored(args.work / "claims.dump")
    stack.callback(copy.drop)
    report.check("the restored constraint is the same and checked", copy.value(CONSTRAINT) == data.value(CONSTRAINT) != "", copy.value(CONSTRAINT))
    report.check("the claims are the same", copy.value(CLAIMS) == data.value(CLAIMS), copy.value(CLAIMS))
    there = world(args, stack, copy)
    b = there.server(args.server, "restored")
    until(60, "the check of the stored claims", lambda: b.said("stored claims are checked"))
    report.check("Server reports the check and the parts", (b.metric(CHECKED), b.metric(PARTS)) == (1, parts), (b.metric(CHECKED), b.metric(PARTS)))
    report.check("the reads are the same", all(b.facts(v) == found for v, found in answers.items()))
    for version in versions:
        answer = b.claim(version, "after the restore", "x")
        report.check("a lineage goes on", answer.status == 200 and answer.body["claim"]["seq"] > answers[version][-1]["seq"], answer)
    outside = copy.value("SELECT count(*) FROM claims WHERE bucket = 0 AND key = 'after the restore'")
    report.check("the new claims are in the new parts", outside == "0", outside)


def options(parser):
    parser.add_argument("--claims", type=int, default=200_000, help="stored claims in the cases start and mixed (200000)")
    parser.add_argument("--seconds", type=int, default=30, help="of load in the cases pinned and mixed (30)")
    parser.add_argument("--slack", type=int, default=1000, help="milliseconds that one append may wait in the case start (1000)")


if __name__ == "__main__":
    main(__doc__, {f.__name__: f for f in (same, pinned, mixed, readonly, unreadable, owner, start, restore)}, options)
