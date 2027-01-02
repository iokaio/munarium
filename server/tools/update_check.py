# SPDX-License-Identifier: Apache-2.0
"""Fill a database with an old Server image, update it, and compare.

The check starts PostgreSQL and two Servers in containers. The old Server
fills one tenant through its API, and SQL adds history to the tables that grow
without end. The new Server then updates the database while the old one goes on
to serve a second tenant. The check compares

- every row of the first tenant, in the columns that the old version has;
- facts at the head and at an earlier sequence number, findings, searches,
  pinned index versions, originals, evidence, sessions and the audit report;
- what each Server reads of the writes of the other.

It also measures each migration and the longest wait of each kind of request
during the update. With --way-back it restores the dump from before the update
and reads it with the old image. It creates everything that it uses and removes
it at the end, except the images.

See docs/guides/update-1.6-to-1.7.md. The receipt holds sizes, times and results
of this one run on this one machine.
"""

import argparse
import contextlib
import hashlib
import json
import os
import re
import secrets
import shutil
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlencode

import capacity
import restore_drill as drill
from restore_drill import DATA, Failed, Steps, number, pair, require, until

OLD = "iokaio/munarium:1.6.0"
TENANT = drill.TENANT
BESIDE = "beside"
NOBODY = "65532:65532"
QUERIES = (capacity.QUERY, "greenhouse inspection", "folio 000001")
# A Server writes these on its own, also when nobody asks it for anything.
UNSTEADY = {
    "console_sessions",
    "index_artifact_residency_snapshots",
    "index_build_tenant_turns",
    "index_lexeme_frequency",
}
# The newest row of a table is copied. Each key gets a number of its own.
HISTORY = {
    "interactions": {"id": "history-", "request_id": "history-"},
    "access_tokens": {"jti": "tok-history-"},
    "gate_findings": {},
    "mcp_invocations": {"invocation_id": "history-", "request_id": "history-"},
}
TIMES = {
    "interactions": "created_at",
    "access_tokens": "issued_at",
    "gate_findings": "recorded_at",
    "mcp_invocations": "admitted_at",
}
NOT_COVERED = [
    "semantic indexes, because they need an embedding endpoint",
    "answers of a model, because the turns only retrieve",
    "object stores other than a directory, TLS and Kubernetes",
]


def arguments(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    add = parser.add_argument
    add("--new", required=True, help="image of the build to update to")
    add("--old", default=OLD, help="image that fills the database")
    add("--receipt", type=Path, required=True, help="new JSON file for the results")
    add("--work", type=Path, help="directory for settings and logs")
    add("--collections", type=number(2), default=2, help="that every user may read")
    add("--documents", type=number(2), default=10, help="in each collection")
    add("--versions", type=number(1), default=3, help="lineages with facts")
    add("--facts", type=number(4), default=20, help="in each lineage")
    add("--sessions", type=number(1), default=3)
    add("--turns", type=number(1), default=4, help="in each session")
    for table in HISTORY:
        add(f"--{table.replace('_', '-')}", type=number(0), default=1000)
    add("--samples", type=number(1), default=20, help="of each kind through the API")
    add("--prepare", action="store_true", help="run `migrate --prepare` before")
    add("--way-back", action="store_true", help="restore the old version at the end")
    add("--setting", type=pair, action="append", default=[], help="for both Servers")
    add("--new-setting", type=pair, action="append", default=[])
    add("--postgres", type=pair, action="append", default=[], help="PostgreSQL setting")
    add("--memory", help="memory limit of a container, such as 2g")
    add("--image", default=drill.IMAGE, help="PostgreSQL with pgvector")
    add("--name", default="munarium-update", help="first part of each Docker name")
    add("--wait", type=number(1), default=3600, help="seconds for one wait")
    add("--keep", action="store_true", help="leave containers, volumes and files")
    args = parser.parse_args(argv)
    if args.receipt.exists():
        parser.error("the receipt exists")
    return args


def differences(before, after, path="", added=None):
    """Fields of the old answer that the new one lacks or changes. A field that
    only the new answer has is no difference; its name goes into `added`."""
    if isinstance(before, dict) and isinstance(after, dict):
        if added is not None:
            added.update(f"{path}.{key}" for key in after.keys() - before.keys())
        found = []
        for key, value in before.items():
            if key in after:
                found += differences(value, after[key], f"{path}.{key}", added)
            elif value is not None:
                found.append(f"{path}.{key} is missing")
        return found
    if isinstance(before, list) and isinstance(after, list):
        if len(before) != len(after):
            return [f"{path} has {len(after)} entries, not {len(before)}"]
        return [
            line
            for old, new in zip(before, after)
            for line in differences(old, new, f"{path}[]", added)
        ]
    if before != after:
        return [f"{path} is {str(after)[:80]!r}, not {str(before)[:80]!r}"]
    return []


def spread(rows, count):
    """At most `count` of the rows, over the whole list."""
    step = max(1, len(rows) // count)
    return rows[::step][:count]


class Database(drill.Postgres):
    """PostgreSQL of the drill, on a network that the Servers share."""

    def open(self, settings):
        self.network = True
        self.docker("network", "create", self.prefix)
        self.start("db", settings)
        self.docker("network", "connect", self.prefix, self.container)

    network = False

    def address(self, name="postgres"):
        host = self.container
        return f"postgres://postgres:{self.password}@{host}:5432/{name}"

    def rows(self, text, name="postgres"):
        out = self.run(
            *("psql", "-XAtq", "-F", "\t", "-v", "ON_ERROR_STOP=1"),
            *("-d", name, "-c", text),
        )
        return [line.split("\t") for line in out.splitlines()]

    def remove(self):
        super().remove()
        if self.network:
            self.docker("network", "rm", self.prefix, check=False)

    def columns(self):
        """The tables of a tenant with their columns, as they are now."""
        found = {}
        for table, column in self.rows(
            "SELECT c.relname, a.attname FROM pg_class c"
            " JOIN pg_attribute a ON a.attrelid = c.oid"
            " WHERE c.relkind IN ('r','p') AND NOT c.relispartition"
            " AND c.relnamespace = 'public'::regnamespace"
            " AND a.attnum > 0 AND NOT a.attisdropped"
            " AND EXISTS (SELECT 1 FROM pg_attribute t WHERE t.attrelid = c.oid"
            " AND t.attname = 'tenant_id')"
            " ORDER BY c.relname, a.attnum"
        ):
            found.setdefault(table, []).append(column)
        return {t: c for t, c in found.items() if t not in UNSTEADY}

    def moment(self):
        """The newest audit record, by the clock that wrote it."""
        found = self.rows(
            "SELECT to_char(max(created_at) AT TIME ZONE 'UTC',"
            """ 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"""
            f" FROM interactions WHERE tenant_id = '{TENANT}'"
        )[0][0]
        require(found, "the old Server recorded no request")
        return found

    def digests(self, columns):
        """The number of rows and the sum of their hashes, table by table. The
        sum does not depend on the order, so a rewritten table gives the same."""
        parts = []
        for table, names in columns.items():
            row = ", ".join(f't."{name}"' for name in names)
            parts.append(
                f"SELECT '{table}', count(*), coalesce(sum(hashtextextended("
                f"ROW({row})::text, 0)::numeric), 0)"
                f" FROM \"{table}\" t WHERE t.tenant_id = '{TENANT}'"
            )
        # One statement reads all tables at the same moment.
        return {
            table: (int(count), total)
            for table, count, total in self.rows(" UNION ALL ".join(parts))
        }

    def history(self, table, count):
        """Copies of the newest row of the tenant, spread over a year."""
        if not count:
            return
        keys = "".join(f", '{k}', '{v}' || g" for k, v in HISTORY[table].items())
        moment = TIMES[table]
        made = self.rows(
            f"WITH made AS (INSERT INTO {table} SELECT r.* FROM"
            f" (SELECT to_jsonb(t) AS old, t.{moment} AS moment FROM {table} t"
            f" WHERE t.tenant_id = '{TENANT}' ORDER BY t.{moment} DESC LIMIT 1) s,"
            f" generate_series(1, {count}) g,"
            f" LATERAL jsonb_populate_record(NULL::{table}, s.old ||"
            f" jsonb_build_object('{moment}',"
            f" s.moment - g * interval '1 year' / {count}{keys})) r"
            " RETURNING 1) SELECT count(*) FROM made"
        )
        require(made == [[str(count)]], f"{table} got {made} rows, not {count}")


class Server:
    """One image in a container. Its port is on the loopback address."""

    def __init__(self, database, kind, image, work, settings):
        self.database = database
        self.kind = kind
        self.image = image
        self.work = work
        self.settings = settings
        self.runs = 0
        self.container = None

    def launch(self, name="postgres", *command):
        """Starts the container. Nobody waits for an answer yet."""
        self.runs += 1
        container = f"{self.database.prefix}-{self.kind}-{self.runs}"
        rows = {
            **self.settings,
            "MUNARIUM_INSTANCE_ID": f"{self.kind}-{self.runs}",
            "MUNARIUM_DATABASE_URL": self.database.address(name),
            "MUNARIUM_DATASTORE_LOCAL_ROOT": f"/files/{self.kind}",
            "MUNARIUM_DATASTORE_STAGING_ROOT": f"/files/{self.kind}/staging",
        }
        file = self.work / f"{self.kind}.env"
        file.write_text("".join(f"{k}={v}\n" for k, v in rows.items()), "utf-8")
        memory = self.database.args.memory
        self.database.containers.append(container)
        self.database.docker(
            *("run", "-d", "--name", container, "--network", self.database.prefix),
            *("--env-file", str(file), "-p", "127.0.0.1::8080"),
            *(("--memory", memory) if memory else ()),
            *self.database.mount("files", "/files"),
            self.image,
            *command,
        )
        self.container = container

    def migrate(self, *options):
        """Runs the command to its end and returns what it printed."""
        self.launch("postgres", "migrate", *options)
        status = self.database.docker("wait", self.container)
        out = self.database.docker("logs", self.container)
        require(status == "0", f"migrate ended with {status}. {out[-600:]}")
        self.stop()
        return out

    def running(self):
        seen = self.database.docker(
            "inspect", "-f", "{{.State.Running}}", self.container
        )
        return seen == "true"

    def start(self, name="postgres"):
        self.launch(name)
        until(self.database.args.wait, f"the start of {self.kind}", self.ready)

    def ready(self):
        if not self.running():
            raise Failed(f"{self.kind} stopped. {self.log()[-600:]}")
        port = self.database.docker("port", self.container, "8080/tcp").splitlines()[0]
        self.origin = f"http://127.0.0.1:{port.rpartition(':')[2]}"
        try:
            with urllib.request.urlopen(self.origin + "/readyz", timeout=5) as reply:
                return reply.status == 200
        except OSError:
            return False

    def log(self):
        return self.database.docker("logs", "--tail", "20", self.container)

    def stop(self):
        if self.container:
            file = self.work / f"{self.container}.log"
            file.write_text(self.database.docker("logs", self.container), "utf-8")
            self.database.docker("stop", "-t", "60", self.container)
            self.container = None

    def call(
        self,
        actor,
        path,
        body=None,
        *,
        yaml=False,
        timeout=600,
        method=None,
        raw=False,
        sent=None,
        headers=None,
    ):
        """One request. The signature is the one that `capacity.Tenant` uses."""
        token, uid, _ = actor
        kind = "text/yaml" if yaml else "application/json"
        data = None if body is None else body
        if data is not None and not isinstance(data, bytes):
            data = capacity.canonical(data)
        request = urllib.request.Request(
            self.origin + path,
            data,
            {
                "Authorization": f"Bearer {token}",
                "X-Munarium-Uid": uid,
                "Content-Type": kind,
                "Idempotency-Key": secrets.token_hex(16),
                **(headers or {}),
            },
            method=method or ("GET" if data is None else "POST"),
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as reply:
                answer = reply.read()
        except urllib.error.HTTPError as error:
            detail = error.read().decode("utf-8", "replace")[:300]
            what = f"{request.method} {path.split('?')[0]} on {self.kind}"
            raise Failed(f"{what} answered {error.code}: {detail}") from None
        if sent:
            sent()
        return answer if raw else json.loads(answer or b"{}")


class Tenant(capacity.Tenant):
    """A tenant of the capacity fixture that can change its Server."""

    def __init__(self, server, name, tokens, collections):
        self.server = server
        rw, manager = ((token, "update", 0) for token in tokens)
        names = [f"{name}-{n}" for n in range(collections)] + [f"{name}-private"]
        super().__init__(self.send, rw, manager, names, [], name)
        self.ids = {}
        self.pins = {}
        self.lineages = []
        self.sessions = []
        self.evidence = []
        self.served = []

    def send(self, actor, path, *args, **more):
        # A collection that the datastore serves takes a new index version only
        # when the artifact of that version is ready.
        if path.endswith("/approve"):
            steps = self.call(self.rw, path.split("/steps/")[0])["steps"]
            for col in self.served:
                built = {s["name"]: s["detail"] for s in steps}["buildIndex:" + col]
                version = built["index_version"]
                self.call(self.rw, f"/v1/index-artifacts/{version}/rebuild", {})
                self.promote(version)
        return self.server.call(actor, path, *args, **more)

    # `Server.seal` of the drill makes its evidence with this call.
    def json(self, method, path, body=None, headers=None, token=None):
        actor = (token or self.rw[0], "update", 0)
        data = None if body is None else body.encode()
        return self.send(actor, path, data, method=method, headers=headers)

    def documents(self, count):
        self.configure("http://127.0.0.1:9")
        for col in self.cols:
            for n in range(count):
                self.ingest(col, n)
        self.build([])
        rows = self.call(self.rw, "/v1/collections")["collections"]
        self.ids = {row["name"]: row["id"] for row in rows}
        self.readers = [self.reader(f"{self.seed}-reader", 86400)]

    def replace(self, count):
        """New content under the old names, and a new index version."""
        for col in self.cols:
            self.pins[col] = self.call(
                self.rw,
                "/v1/search",
                {"query": QUERIES[0], "filter": {"collections": [col]}},
            )["envelope"]["index_version"]
        kept, self.seed = self.seed, self.seed + "-again"
        for col in self.cols:
            for n in range(count):
                self.ingest(col, n)
                self.counts[col] -= 10
        self.build([])
        self.seed = kept

    def publish(self, col):
        """An artifact for every index version of the collection."""
        result = self.call(
            self.rw, "/v1/index-artifacts/backfill", {"collection_id": self.ids[col]}
        )
        require(result["complete"] and result["versions"], "the backfill is incomplete")
        for row in result["versions"]:
            self.promote(row["index_version_id"])

    def promote(self, version):
        path = f"/v1/index-artifacts/{version}"
        slots = {b["slot"]: b for b in self.call(self.rw, path)["bindings"]}
        if "serving" not in slots:
            generations = {
                "expected_staged_generation": slots["staged"]["generation"],
                "expected_serving_generation": 0,
            }
            self.call(self.rw, path + "/promote", generations)

    def serve(self, col):
        """Searches of the collection go to the datastore from now on."""
        self.publish(col)
        self.call(
            self.rw,
            "/v1/retrieval-rollout",
            {
                "scope_kind": "collection",
                "scope_id": self.ids[col],
                "serving": "datastore",
            },
            method="PUT",
        )
        self.served.append(col)

    def claim(self, version, key, value, **more):
        body = {
            "claim_type": "fact",
            "subject": "orchard",
            "key": key,
            "value": value,
            **more,
        }
        return self.call(self.rw, f"/v1/versions/{version}/claims", body)["claim"]

    def ledger(self, versions, facts):
        for n in range(versions):
            version = self.call(self.rw, "/v1/versions", {})["version_id"]
            path = f"/v1/versions/{version}"
            rows = [self.claim(version, f"row-{k}", "cedar") for k in range(facts - 2)]
            self.claim(version, "row-0", "larch", supersedes_id=rows[0]["id"])
            # A second value without `supersedes_id` is a disputed fact.
            self.claim(version, "row-1", "maple")
            lock = {"subject": "orchard", "key": "row-2", "value": "cedar"}
            self.call(self.rw, path + "/anchors", lock)
            promise = {"key": "visit", "kind": "task", "description": "Inspect it"}
            self.call(self.rw, path + "/promises", promise)
            count = {"key": "visits", "scope_path": "orchard", "count": n + 1}
            self.call(self.rw, path + "/counters", count)
            child = {"parent_version_id": version}
            child = self.call(self.rw, "/v1/versions", child)["version_id"]
            self.claim(child, "row-3", "birch")
            middle = rows[len(rows) // 2]["seq"]
            self.lineages += [(version, middle), (child, middle)]

    def talk(self, sessions, turns):
        for _ in range(sessions):
            session = self.open()
            for n in range(turns):
                self.turn(session, QUERIES[n % len(QUERIES)])
            self.sessions.append(session)

    def open(self):
        path = f"/v1/runbooks/{self.cols[0]}@1/sessions"
        return self.call(self.readers[0], path, {})["session_id"]

    def turn(self, session, query=QUERIES[0]):
        path = f"/v1/sessions/{session}/turns"
        return self.call(self.readers[0], path, {"query": query, "complete": False})

    def find(self, col, query=QUERIES[0], pin=None):
        body = {"query": query, "filter": {"collections": [col]}, "top_k": 5}
        if pin:
            body["index_version"] = pin
        return self.call(self.rw, "/v1/search", body)

    def reads(self, samples, moment):
        """What a user and an operator see, in an order that stays the same."""
        seen = {}

        def get(path, actor=None):
            seen[path] = self.call(actor or self.rw, path)

        for version, middle in spread(self.lineages, samples):
            path = f"/v1/versions/{version}"
            for part in ("facts", "findings", "anchors", "promises", "counters"):
                get(f"{path}/{part}")
            for part in ("facts", "findings", "promises"):
                get(f"{path}/{part}?as_of_seq={middle}")
            # A read of facts leaves disputed ones out unless it asks for them.
            get(path + "/facts?statuses=disputed")
            get(path + "/lineage")
            get(path + "/head")
        for col in spread(self.cols, samples):
            for query in QUERIES:
                for pin in (None, self.pins[col]):
                    seen[f"search {col} {query} {pin}"] = self.find(col, query, pin)
        for source, _ in spread(sorted(self.sources.values()), samples):
            get(f"/v1/sources/{source}")
        for session in spread(self.sessions, samples):
            get(f"/v1/sessions/{session}", self.readers[0])
        for evidence in spread(self.evidence, samples):
            get(f"/v1/evidence/{evidence}")
            get(f"/v1/evidence/{evidence}/rows")
        step = {"to": moment}
        for page in range(samples):
            path = "/v1/reports/audit?" + urlencode(
                {"limit": 200, "bodies": "true", **step}
            )
            seen[f"audit page {page}"] = got = self.call(self.manager, path)
            if not got.get("next_before"):
                break
            step["before"] = got["next_before"]
        return seen


# The fixture writes its disputed fact and its promise after the middle.
MAY_BE_EMPTY = re.compile(r"/(findings|promises)\?as_of_seq=")


def filled(seen):
    """Two empty lists are equal and prove nothing."""
    for name, answer in seen.items():
        lists = [value for value in answer.values() if isinstance(value, list)]
        require(
            not lists or any(lists) or MAY_BE_EMPTY.search(name),
            f"the old Server has nothing to compare in {name}",
        )
    facts = [fact for answer in seen.values() for fact in answer.get("facts", [])]
    require(
        any(fact["status"] == "disputed" for fact in facts),
        "the old Server has no disputed fact",
    )


def compare(before, after, what, receipt, same_version=False):
    """Each difference is named. Fields that are new in the new version go into
    the receipt. The same version must not add any."""
    added = set()
    found = [f"{name} is new" for name in sorted(after.keys() - before.keys())]
    for name, old in before.items():
        found += [
            f"{name.split('?')[0]}: {line}"
            for line in differences(old, after.get(name), "", added)
        ]
    if not same_version:
        known = set(receipt.setdefault("new_fields", sorted(added)))
        added -= known
    found += [f"{name} is new" for name in sorted(added)]
    if found:
        receipt[f"differences {what}"] = found[:200]
        raise Failed(f"{what}: {len(found)} differences, first {found[0]}")
    return len(before)


class Traffic:
    """Requests to the old Server, one after the other for each kind, while the
    database is updated. The longest one shows how long a lock was felt."""

    def __init__(self, kinds):
        self.kinds = kinds
        self.seen = {kind: {"requests": 0, "longest_seconds": 0.0} for kind in kinds}
        self.over = threading.Event()

    def work(self, kind, request):
        row = self.seen[kind]
        while not self.over.is_set():
            start = time.monotonic()
            try:
                request()
            except Exception as error:  # An unexpected answer is a failure too.
                row["failures"] = row.get("failures", 0) + 1
                row.setdefault("first_failure", repr(error)[:300])
            took = round(time.monotonic() - start, 3)
            row["requests"] += 1
            row["longest_seconds"] = max(row["longest_seconds"], took)
            self.over.wait(0.02)

    def __enter__(self):
        self.threads = [
            threading.Thread(target=self.work, args=item, daemon=True)
            for item in self.kinds.items()
        ]
        for thread in self.threads:
            thread.start()
        return self.seen

    def __exit__(self, *_):
        self.over.set()
        for thread in self.threads:
            thread.join()


def traffic(tenant):
    version = tenant.lineages[0][0]
    session = tenant.sessions[0]
    return Traffic(
        {
            "append a fact": lambda: tenant.claim(version, "beside", "cedar"),
            "read facts": lambda: tenant.call(
                tenant.rw, f"/v1/versions/{version}/facts?limit=20"
            ),
            "search": lambda: tenant.find(tenant.cols[0]),
            "turn": lambda: tenant.turn(session),
            "issue a token": lambda: tenant.reader("beside-user", 60),
        }
    )


def accepted(seen):
    failed = {k: v for k, v in seen.items() if v.get("failures") or not v["requests"]}
    require(not failed, f"the old Server did not serve every request: {failed}")


def steady(database, columns, seconds):
    """The digests when two readings agree, so that no write is under way."""
    last = [None]

    def same():
        time.sleep(1)
        now = database.digests(columns)
        if now == last[0]:
            return now
        last[0] = now
        return None

    return until(seconds, "the last write of the old Server", same)


def mixed(tenant, old, new, row):
    """What each Server reads of the other's writes, in the second tenant."""

    def on(server, action):
        tenant.server = server
        return action()

    version = tenant.lineages[0][0]
    for writer, reader in ((old, new), (new, old)):
        key = f"from-{writer.kind}"
        on(writer, lambda key=key: tenant.claim(version, key, "cedar"))
        path = f"/v1/versions/{version}/facts"
        facts = on(reader, lambda: tenant.call(tenant.rw, path))["facts"]
        require(key in {f["key"] for f in facts}, f"{reader.kind} lacks fact {key}")
        session = on(writer, tenant.open)
        for turn in range(4):
            on((writer, reader)[turn % 2], lambda: tenant.turn(session))
        path = f"/v1/sessions/{session}"
        turns = on(reader, lambda: tenant.call(tenant.readers[0], path))["turns"]
        require(
            [t["ordinal"] for t in turns] == sorted({t["ordinal"] for t in turns})
            and len(turns) == 4,
            f"the turns of both Servers are not four in order on {reader.kind}",
        )
    # The new Server builds while the old one still answers.
    on(new, lambda: tenant.replace(2))
    for col in tenant.cols:
        for pin in (None, tenant.pins[col]):
            answers = [
                on(server, lambda col=col, pin=pin: tenant.find(col, pin=pin))["hits"]
                for server in (old, new)
            ]
            require(answers[0], f"the old Server finds nothing in {col}")
            lines = differences(*answers)
            require(not lines, f"{col}, index version {pin}: {lines[:1]}")
    row["index_versions_built_beside"] = len(tenant.cols)


def settings(args):
    tokens = {name: (secrets.token_hex(24), secrets.token_hex(24)) for name in (TENANT, BESIDE)}
    return tokens, {
        "MUNARIUM_TLS": "disabled",
        "MUNARIUM_OUTBOUND_TLS": "optional",
        "MUNARIUM_STORE": "postgres",
        "MUNARIUM_SOURCE_STORE": "file",
        "MUNARIUM_FILE_ROOT": "/files/objects",
        "MUNARIUM_RETRIEVAL_MODE": "datastore",
        "MUNARIUM_DATASTORE_ARTIFACT_STORE": "file",
        "MUNARIUM_DATASTORE_ARTIFACT_ROOT": "/files/artifacts",
        "MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS": "1000",
        "MUNARIUM_AUTH_MODE": "static",
        "MUNARIUM_STATIC_TOKENS": ",".join(
            f"{token}:{name}:{role}"
            for name, both in tokens.items()
            for token, role in zip(both, ("rw", "mgmt"))
        ),
        "MUNARIUM_TOKEN_SECRET": secrets.token_hex(32),
        **dict(args.setting),
    }


def latest(database):
    return int(database.rows("SELECT max(version) FROM _sqlx_migrations")[0][0])


def check(args, work, database, steps, receipt):
    step = steps.step
    tokens, shared = settings(args)
    old = Server(database, "old", args.old, work, shared)
    new = Server(
        database, "new", args.new, work, {**shared, **dict(args.new_setting)}
    )
    with step("start PostgreSQL and the old Server"):
        for kind in ("db", "files"):
            database.volume(kind)
        files = database.mount("files", "/files")
        made = "mkdir -p /files/objects /files/artifacts /files/old /files/new"
        database.helper("root", f"{made} && chown -R {NOBODY} /files", files)
        database.open([])
        old.start()
        receipt["old_migration"] = latest(database)
    tenant = Tenant(old, TENANT, tokens[TENANT], args.collections)
    beside = Tenant(old, BESIDE, tokens[BESIDE], 2)
    with step("fill through the API of the old Server"):
        for one, documents, versions, facts, sessions, turns in (
            (tenant, args.documents, args.versions, args.facts, args.sessions, args.turns),
            (beside, 2, 1, 4, 1, 1),
        ):
            one.documents(documents)
            one.replace(max(1, documents // 2))
            one.serve(one.cols[1])
            one.ledger(versions, facts)
            one.talk(sessions, turns)
        tenant.evidence = [drill.Server.seal(tenant, n) for n in range(3)]
    with step("add history by SQL"):
        database.sql(
            "INSERT INTO mcp_invocations (invocation_id, tenant_id, uid, token_jti,"
            " request_id, tool, protocol_version, form, instance_id, outcome,"
            f" outcome_status) VALUES ('first', '{TENANT}', 'update', 'tok-first',"
            " 'first', 'search', '2026-06-18', 'tools', 'old-1', 'ok', 200)"
        )
        for table in HISTORY:
            database.history(table, getattr(args, table))
        database.sql("ANALYZE")
    with step("read everything from the old Server") as row:
        columns = database.columns()
        steady(database, columns, args.wait)
        moment = database.moment()
        before = tenant.reads(args.samples, moment)
        filled(before)
        row["answers"] = len(before)
        rows = steady(database, columns, args.wait)
        receipt["rows"] = {t: n for t, (n, _) in rows.items() if n}
        receipt["database_bytes"] = int(
            database.rows("SELECT pg_database_size(current_database())")[0][0]
        )
    if args.way_back:
        with step("dump the database") as row:
            database.run("pg_dump", "-U", "postgres", "-Fc", "-f", f"{DATA}/before.dump")
            row["bytes"] = int(database.run("stat", "-c", "%s", f"{DATA}/before.dump"))
    if args.prepare:
        with step("prepare while the old Server answers") as row:
            with traffic(beside) as seen:
                row["requests_to_the_old_server"] = seen
                new.migrate("--prepare")
            accepted(seen)
            require(
                latest(database) == receipt["old_migration"],
                "the preparation applied a migration",
            )
    with step("update while the old Server answers") as row:
        with traffic(beside) as seen:
            row["requests_to_the_old_server"] = seen
            new.migrate()
            new.start()
        receipt["new_migration"] = latest(database)
        receipt["migrations"] = [
            {"version": int(version), "seconds": round(int(took) / 1e9, 3)}
            for version, took in database.rows(
                "SELECT version, execution_time FROM _sqlx_migrations"
                f" WHERE version > {receipt['old_migration']} ORDER BY version"
            )
        ]
        require(receipt["migrations"], "the new image has no migration of its own")
        accepted(seen)
    with step("compare every row of the old columns") as row:
        now = database.digests(columns)
        changed = sorted(t for t in rows if now[t] != rows[t])
        row["tables"] = len(rows)
        require(not changed, f"rows changed in {changed}")
    with step("compare the answers of both Servers") as row:
        tenant.server = new
        row["new"] = compare(before, tenant.reads(args.samples, moment), "new", receipt)
        tenant.server = old
        row["old"] = compare(
            before, tenant.reads(args.samples, moment), "old", receipt, same_version=True
        )
    with step("open the originals that the old Server stored") as row:
        row["originals"] = originals(tenant, new, args)
    with step("let both Servers write") as row:
        mixed(beside, old, new, row)
    with step("stop the old Server and start it again") as row:
        old.stop()
        old.launch()
        until(args.wait, "the refusal of the old Server", lambda: not old.running())
        row["refused"] = old.log()[-400:]
        require("migration" in row["refused"], "the old Server stopped for another reason")
        old.container = None
    with step("restart the new Server and compare again") as row:
        new.stop()
        new.start()
        tenant.server = new
        row["new"] = compare(
            before, tenant.reads(args.samples, moment), "after the restart", receipt
        )
    if args.way_back:
        with step("restore the dump and read it with the old Server") as row:
            new.stop()
            database.run("createdb", "-U", "postgres", "back")
            database.run(
                *("pg_restore", "-U", "postgres", "-d", "back", "--exit-on-error"),
                f"{DATA}/before.dump",
            )
            old.start("back")
            tenant.server = old
            row["old"] = compare(
                before,
                tenant.reads(args.samples, moment),
                "after the way back",
                receipt,
                same_version=True,
            )
    for server in (old, new):
        server.stop()


def originals(tenant, server, args):
    """Every sampled original has the bytes of the document that was ingested."""
    tenant.server = server
    count = 0
    for path, (source, digest) in spread(sorted(tenant.sources.items()), args.samples):
        col = path.split("/")[0]
        version = tenant.find(col)["envelope"]["index_version"]
        data = tenant.call(
            tenant.rw,
            f"/v1.2/collections/{tenant.ids[col]}/originals/{source}/{digest}?"
            + urlencode({"index_version": version}),
            raw=True,
        )
        require(hashlib.sha256(data).hexdigest() == digest, f"{path} has other bytes")
        count += 1
    return count


def main(argv=None):
    args = arguments(argv)
    receipt = args.receipt.open("x", encoding="utf-8")
    steps = Steps()
    facts = {}
    sizes = ("collections", "documents", "versions", "facts", "sessions", "turns")
    result = {
        "check": "update",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "passed": False,
        "sizes": {key: getattr(args, key) for key in (*sizes, *HISTORY)},
        "images": {},
        "processors": os.cpu_count(),
        "not_covered": NOT_COVERED,
    }
    if args.work:
        args.work.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="update-check-", dir=args.work)).resolve()
    database = Database(args)
    try:
        for kind, image in (("old", args.old), ("new", args.new), ("db", args.image)):
            result["images"][kind] = database.docker(
                "image", "inspect", "-f", "{{.Id}}", image
            )
        check(args, work, database, steps, facts)
        result["passed"] = True
    except (Failed, OSError, ValueError, KeyError) as error:
        result["error"] = str(error) or type(error).__name__
        print(f"failed: {result['error']}", file=sys.stderr)
    finally:
        if not result["passed"]:
            for container in database.containers:
                with contextlib.suppress(Failed):
                    log = database.docker("logs", container, check=False)
                    (work / f"{container}.log").write_text(log, "utf-8")
        if not args.keep:
            database.remove()
            # After a failure the logs say why. The settings hold secrets.
            for file in work.glob("*.env"):
                file.unlink()
            if result["passed"]:
                shutil.rmtree(work)
        if work.exists():
            print(f"files: {work}")
        result.update(facts, steps=steps.rows)
        with receipt:
            json.dump(result, receipt, indent=2)
            receipt.write("\n")
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
