# SPDX-License-Identifier: Apache-2.0
"""What the release checks share: databases, Servers, requests and the receipt.

Each check makes its own database in a disposable PostgreSQL and removes it. It
starts real Server processes on loopback ports and stops only those. The
programs psql, pg_dump and pg_restore must be on the PATH.
"""

import argparse
import base64
import contextlib
import hashlib
import http.client
import json
import os
import re
import secrets
import signal
import socket
import statistics
import subprocess
import sys
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlsplit

URL = "CHECK_POSTGRES_URL"
TENANT = "example"
LOOPBACK = ("127.0.0.1", "localhost", "::1")


class Stopped(Exception):
    """The check could not go on. This is no result about Server."""


def need(ok, what):
    if not ok:
        raise Stopped(what)


def until(seconds, what, ready, every=0.2):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = ready()
        if value:
            return value
        time.sleep(every)
    raise Stopped(f"{what} took longer than {seconds} seconds")


def millis(values):
    """The usual figures of a list of seconds, as milliseconds."""
    if not values:
        return {"count": 0}
    values = sorted(values)

    def at(part):
        return round(values[min(len(values) - 1, int(part * len(values)))] * 1000, 2)

    return {
        "count": len(values),
        "median": round(statistics.median(values) * 1000, 2),
        "p95": at(0.95),
        "p99": at(0.99),
        "max": round(values[-1] * 1000, 2),
    }


class Report:
    """The checks and the measurements of one case."""

    def __init__(self, name):
        self.name = name
        self.checks = []
        self.measured = {}
        self.notes = []
        self.error = None

    def check(self, what, ok, seen=""):
        seen = "" if ok else str(seen)[:600]
        self.checks.append({"check": what, "passed": bool(ok), "seen": seen})
        print(("  ok    " if ok else "  FAIL  ") + what + (f": {seen}" if seen else ""), flush=True)
        return bool(ok)

    def measure(self, what, value):
        self.measured[what] = value
        print(f"  {what}: {json.dumps(value)}", flush=True)

    def note(self, text):
        """A limit of this run. It goes into the receipt."""
        self.notes.append(text)
        print(f"  note: {text}", flush=True)

    def result(self):
        if self.error:
            return "error"
        if not self.checks and not self.measured:
            return "nothing was checked"
        return "passed" if all(c["passed"] for c in self.checks) else "failed"


class Database:
    """A new database, removed at the end."""

    def __init__(self, admin, name=None, create=True):
        self.admin = admin
        self.name = name or f"check_{secrets.token_hex(6)}"
        if create:
            self.sql(f"CREATE DATABASE {self.name}", database="postgres")

    def url(self, user=None, password=None, port=None, database=None):
        """The address, also for another role, or through the proxy on `port`."""
        parts = urlsplit(self.admin)
        user = user or parts.username
        password = password or parts.password or ""
        return (
            f"{parts.scheme}://{user}:{password}@127.0.0.1:{port or parts.port or 5432}"
            f"/{database or self.name}"
        )

    def program(self, *command, data=None, ok=True):
        done = subprocess.run(
            command, input=data, capture_output=True, text=True, encoding="utf-8"
        )
        if ok and done.returncode:
            # The address has a password, so the command is not repeated here.
            raise Stopped(f"{command[0]}: {done.stderr.strip()[-600:]}")
        return done

    def sql(self, text, database=None, ok=True, url=None):
        """The rows as text. A script runs statement by statement."""
        target = url or self.url(database=database)
        done = self.program(
            *("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-d", target), data=text, ok=ok
        )
        return done.stdout.strip() if ok else done

    def value(self, text):
        return self.sql(text)

    def rows(self, text):
        return [line.split("|") for line in self.sql(text).splitlines()]

    def json(self, text):
        return json.loads(self.sql(f"SELECT coalesce(json_agg(r), '[]') FROM ({text}) r") or "[]")

    def dump(self, file):
        self.program("pg_dump", "-Fc", "-f", str(file), "-d", self.url())

    def restored(self, file):
        other = Database(self.admin)
        self.program("pg_restore", "--exit-on-error", "-d", other.url(), str(file))
        return other

    def drop(self):
        self.sql(f"DROP DATABASE IF EXISTS {self.name} WITH (FORCE)", database="postgres")


class Session:
    """One open psql, for a transaction or a lock that stays open."""

    def __init__(self, url):
        self.child = subprocess.Popen(
            ["psql", "-XAtq", "-v", "ON_ERROR_STOP=0", "-d", url],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
        )

    def run(self, text):
        mark = secrets.token_hex(8)
        self.child.stdin.write(f"{text}\n\\echo {mark}\n")
        self.child.stdin.flush()
        lines = []
        for line in self.child.stdout:
            if line.strip() == mark:
                return "\n".join(lines)
            lines.append(line.rstrip("\n"))
        raise Stopped("psql ended")

    def close(self):
        with contextlib.suppress(OSError):
            self.child.stdin.close()
        self.child.wait(30)


def free_ports(count):
    sockets = [socket.socket() for _ in range(count)]
    try:
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


class World:
    """The credentials and settings that all Servers of one case share."""

    def __init__(self, database, work, **settings):
        self.database = database
        self.work = work
        self.rw, self.manager = secrets.token_hex(24), secrets.token_hex(24)
        self.settings = {
            "MUNARIUM_STORE": "postgres",
            "MUNARIUM_DATABASE_URL": database.url(),
            "MUNARIUM_SOURCE_STORE": "pg",
            "MUNARIUM_TLS": "disabled",
            "MUNARIUM_OUTBOUND_TLS": "optional",
            "MUNARIUM_AUTH_MODE": "static",
            "MUNARIUM_TOKEN_SECRET": secrets.token_hex(32),
            "MUNARIUM_STATIC_TOKENS": f"{self.rw}:{TENANT}:rw,{self.manager}:{TENANT}:mgmt",
            "MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID": "release-check",
            "MUNARIUM_SHUTDOWN_GRACE_SECS": "10",
            **settings,
        }
        self.servers = []

    def server(self, program, name, **settings):
        server = Server(program, self, name, settings)
        self.servers.append(server)
        return server.start()

    def stop(self):
        for server in self.servers:
            server.kill()


class Answer:
    def __init__(self, status, body, seconds):
        self.status, self.body, self.seconds = status, body, seconds

    @property
    def slug(self):
        kind = self.body.get("type", "") if isinstance(self.body, dict) else ""
        return str(kind).rsplit("/", 1)[-1]

    def __repr__(self):
        return f"{self.status} {json.dumps(self.body)[:300]}"


class Server:
    def __init__(self, program, world, name, settings):
        self.program, self.world, self.name = program, world, name
        self.rest, self.grpc, self.ops = free_ports(3)
        keep = ("PATH", "HOME", "TMPDIR", "SystemRoot", "TEMP", "TMP", "LD_LIBRARY_PATH")
        self.env = {key: os.environ[key] for key in keep if key in os.environ}
        self.env.update(world.settings)
        self.env.update(
            MUNARIUM_INSTANCE_ID=name,
            MUNARIUM_HTTP_ADDR=f"127.0.0.1:{self.rest}",
            MUNARIUM_GRPC_ADDR=f"127.0.0.1:{self.grpc}",
            MUNARIUM_OPS_ADDR=f"127.0.0.1:{self.ops}",
        )
        self.env.update({key: str(value) for key, value in settings.items()})
        self.file = world.work / f"{name}.log"
        self.local = threading.local()
        self.child = None

    def start(self, seconds=300):
        # The connections of the threads went to the process before this one.
        self.local = threading.local()
        with self.file.open("ab") as log:
            self.child = subprocess.Popen(
                [str(self.program)],
                cwd=self.world.work,
                env=self.env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=log,
            )
        until(seconds, f"the start of {self.name}", self.ready)
        return self

    def ready(self):
        need(self.child.poll() is None, f"{self.name} ended; its log says: {self.log()[-800:]}")
        try:
            # The port of the metrics opens a moment after the others.
            return self.call("GET", "/readyz").status == 200 and bool(self.metrics())
        except (OSError, http.client.HTTPException):
            return False

    def running(self):
        return self.child is not None and self.child.poll() is None

    def stop(self):
        """An orderly stop. Returns the exit code."""
        self.child.send_signal(signal.SIGTERM)
        return self.child.wait(90)

    def kill(self):
        if self.running():
            self.child.kill()
            self.child.wait(30)

    def log(self):
        return self.file.read_text(encoding="utf-8", errors="replace")

    def said(self, text):
        return text in self.log()

    def metrics(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.ops, timeout=30)
        with contextlib.closing(conn):
            conn.request("GET", "/metrics")
            text = conn.getresponse().read().decode()
        found = {}
        for line in text.splitlines():
            name, _, value = line.rpartition(" ")
            if name and not line.startswith("#"):
                with contextlib.suppress(ValueError):
                    found[name] = float(value)
        return found

    def metric(self, name):
        return self.metrics().get(name)

    def call(self, method, path, body=None, token=None, uid="checker", kind=None, timeout=120, headers=None):
        """One request on the connection of this thread. A broken connection is
        an OSError or an HTTPException for the caller."""
        conn = getattr(self.local, "conn", None)
        if conn is None:
            conn = self.local.conn = http.client.HTTPConnection("127.0.0.1", self.rest)
        conn.timeout = timeout
        if conn.sock:
            conn.sock.settimeout(timeout)
        raw = body if isinstance(body, bytes) or body is None else json.dumps(body).encode()
        send = {
            "Authorization": f"Bearer {token or self.world.rw}",
            "X-Munarium-Uid": uid,
            "Content-Type": kind or "application/json",
            **(headers or {}),
        }
        if method == "POST" and path.startswith(("/v1/versions", "/v1/answer-feedback")):
            send.setdefault("Idempotency-Key", secrets.token_hex(16))
        began = time.monotonic()
        try:
            conn.request(method, path, raw, send)
            reply = conn.getresponse()
            text = reply.read()
        except Exception:
            conn.close()
            raise
        try:
            value = json.loads(text) if text else {}
        except ValueError:
            value = text.decode(errors="replace")
        return Answer(reply.status, value, time.monotonic() - began)

    def good(self, method, path, body=None, **more):
        answer = self.call(method, path, body, **more)
        need(answer.status == 200, f"{method} {path} answered {answer}")
        return answer.body

    def apply(self, route, kind, name, spec):
        document = {
            "apiVersion": "munarium.ioka.io/v1",
            "kind": kind,
            "metadata": {"name": name, "version": 1},
            "spec": spec,
        }
        self.good("POST", f"/v1/{route}", document, kind="text/yaml")

    def corpus(self, name="orchard"):
        """A small collection with an index, and a runbook to open sessions on."""
        self.apply(
            "shapes",
            "Shape",
            name,
            {"chunking": {"strategy": "para@1", "max_chars": 256}, "indexing": {"rrf_k": 60, "candidate_n": 50}},
        )
        self.apply(
            "runbooks",
            "Runbook",
            name,
            {
                "collections": [
                    {
                        "name": name,
                        "shape": name + "@1",
                        "accessLevel": 0,
                        "sources": {"filenamePrefix": name + "/", "mediaTypes": ["text/plain"]},
                    }
                ],
                "retrieval": {"topK": 3, "candidateN": 20, "rrfK": 60},
                "steps": [
                    {"resolveSources": {}},
                    {"buildIndex": {}},
                    {"verify": {}},
                    {"cutover": {"approval": "required"}},
                ],
            },
        )
        for number, tree in enumerate(("cedar", "maple", "birch")):
            text = f"The {tree} stands in row {number} of the orchard.\n\nIt was planted in {1990 + number}.\n"
            self.good(
                "POST",
                "/v1/ingest",
                {
                    "filename": f"{name}/{tree}.txt",
                    "media_type": "text/plain",
                    "content_base64": base64.b64encode(text.encode()).decode(),
                },
            )
        run = self.good("POST", f"/v1/runbooks/{name}@1/runs", {})
        path = f"/v1/runs/{run['run_id']}"
        steps = self.good("GET", path)["steps"]
        for step in steps:
            if step["state"] == "awaiting_approval":
                self.good("POST", f"{path}/steps/{step['ordinal']}/approve", {})
        need(self.good("GET", path)["state"] == "done", "the run of the runbook did not end")

    def session(self, uid="checker", book="orchard"):
        return self.good("POST", f"/v1/runbooks/{book}@1/sessions", {}, uid=uid)["session_id"]

    def turn(self, session, query="Which tree stands in row 1?", uid="checker"):
        body = {"query": query, "complete": False}
        return self.call("POST", f"/v1/sessions/{session}/turns", body, uid=uid)

    def turns(self, session, uid="checker"):
        return self.call("GET", f"/v1/sessions/{session}", uid=uid)

    def version(self, parent=None):
        body = {"parent_version_id": parent} if parent else {}
        return self.good("POST", "/v1/versions", body)["version_id"]

    def claim(self, version, key, value, **more):
        body = {"claim_type": "fact", "subject": "orchard", "key": key, "value": value, **more}
        return self.call("POST", f"/v1/versions/{version}/claims", body)

    def claim_again(self, conflicts, *what, **more):
        """Another writer can be faster three times. Then the caller tries again,
        for at most a minute. `conflicts` gets the name of this Server each time."""
        end = time.monotonic() + 60
        while True:
            answer = self.claim(*what, **more)
            if answer.slug != "head-conflict":
                return answer
            conflicts.append(self.name)
            if time.monotonic() > end:
                return answer

    def facts(self, version, **query):
        text = "&".join(f"{k}={v}" for k, v in query.items() if v is not None)
        return self.good("GET", f"/v1/versions/{version}/facts" + (f"?{text}" if text else ""))["facts"]


class Load:
    """Repeats an action in threads until it is stopped, and keeps the times and
    every failure. `with Load(...)` stops it in any case."""

    def __init__(self, action, threads=1, pause=0.0):
        self.action, self.pause = action, pause
        self.seconds, self.failures = [], []
        self.end = threading.Event()
        self.lock = threading.Lock()
        self.threads = [threading.Thread(target=self._work, args=(n,), daemon=True) for n in range(threads)]

    def _work(self, number):
        while not self.end.is_set():
            began = time.monotonic()
            try:
                wrong = self.action(number)
            except (OSError, http.client.HTTPException, Stopped) as error:
                wrong = f"{type(error).__name__}: {error}"
            took = time.monotonic() - began
            with self.lock:
                if wrong:
                    self.failures.append(str(wrong)[:300])
                else:
                    self.seconds.append(took)
            self.end.wait(self.pause)

    def __enter__(self):
        self.began = time.monotonic()
        for thread in self.threads:
            thread.start()
        return self

    def stop(self):
        self.end.set()
        for thread in self.threads:
            thread.join(150)
        self.lasted = time.monotonic() - self.began

    def __exit__(self, *_):
        self.stop()

    def figures(self):
        return {**millis(self.seconds), "failed": len(self.failures), "per_second": round(len(self.seconds) / self.lasted, 1)}


class Lag:
    """A proxy in front of PostgreSQL that holds back each answer, as a longer
    network path would. It runs as a process of its own."""

    def __init__(self, admin, milliseconds):
        parts = urlsplit(admin)
        self.port = free_ports(1)[0]
        self.child = subprocess.Popen(
            [sys.executable, str(Path(__file__).with_name("lag.py")), str(self.port), "127.0.0.1", str(parts.port or 5432), str(milliseconds)],
            stdin=subprocess.DEVNULL,
        )
        until(20, "the start of the proxy", self.answers)

    def answers(self):
        need(self.child.poll() is None, "the proxy ended")
        with contextlib.suppress(OSError), socket.create_connection(("127.0.0.1", self.port), 1):
            return True
        return False

    def close(self):
        self.child.kill()
        self.child.wait(10)


def together(actions, workers=32):
    """Runs all actions side by side. Each gives its value or its exception."""

    def guarded(action):
        try:
            return action()
        except Exception as error:  # the caller looks at it
            return error

    with ThreadPoolExecutor(workers) as pool:
        return list(pool.map(guarded, actions))


def digest(file):
    with open(file, "rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def admin(parser):
    """The address of PostgreSQL. It has a password, so it is no argument."""
    url = urlsplit(os.environ.get(URL, ""))
    if url.scheme not in ("postgres", "postgresql") or url.hostname not in LOOPBACK or not url.username:
        parser.error(f"{URL} must be the address of a disposable PostgreSQL on loopback, with a superuser")
    return os.environ[URL]


def main(description, cases, options=lambda parser: None):
    """`cases` has for each name a function of (arguments, report, stack). What a
    case puts on the stack is closed when it ends."""
    parser = argparse.ArgumentParser(description=description, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("cases", nargs="+", choices=[*cases, "all"], metavar="CASE", help=", ".join([*cases, "all"]))
    parser.add_argument("--server", type=Path, required=True, help="munarium-server to check")
    parser.add_argument("--old-server", type=Path, help="munarium-server 1.6.0, for the cases that update")
    parser.add_argument("--work", type=Path, required=True, help="new directory for logs and backups")
    parser.add_argument("--revision", help="commit or tree of --server, for the receipt")
    options(parser)
    args = parser.parse_args()
    args.admin = admin(parser)
    for file in (args.server, args.old_server):
        if file is not None and not file.is_file():
            parser.error(f"{file} is not a file")
    args.server = args.server.resolve()
    args.old_server = args.old_server and args.old_server.resolve()
    args.work.mkdir(parents=True)
    args.work = args.work.resolve()
    names = [n for n in cases if n in args.cases or "all" in args.cases and not getattr(cases[n], "by_name", False)]
    postgres = Database(args.admin, "postgres", create=False)
    receipt = {
        "tool": Path(sys.argv[0]).name,
        "arguments": {k: str(v) for k, v in vars(args).items() if k not in ("admin", "work")},
        "began": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "server_sha256": digest(args.server),
        "old_server_sha256": args.old_server and digest(args.old_server),
        "postgres": postgres.value("SHOW server_version"),
        "processors": os.cpu_count(),
        "not_selected": [n for n in cases if n not in names],
        "cases": [],
    }
    for name in names:
        print(name, flush=True)
        report = Report(name)
        began = time.monotonic()
        case = argparse.Namespace(**vars(args))
        case.work = args.work / name
        case.work.mkdir()
        try:
            with contextlib.ExitStack() as stack:
                cases[name](case, report, stack)
        except Exception as error:
            report.error = f"{type(error).__name__}: {error}"[:1500]
            print("  ERROR " + report.error, flush=True)
            if not isinstance(error, Stopped):
                traceback.print_exc()
        row = {"case": name, "result": report.result(), "seconds": round(time.monotonic() - began, 1)}
        receipt["cases"].append({**row, "error": report.error, "checks": report.checks, "measured": report.measured, "notes": report.notes})
        # After each case, so that an interrupted run keeps what it has shown.
        (args.work / "receipt.json").write_text(json.dumps(receipt, indent=1), encoding="utf-8")
        print(f"  {row['result']} after {row['seconds']} s", flush=True)
    bad = [c["case"] for c in receipt["cases"] if c["result"] != "passed"]
    print(f"{len(names) - len(bad)} of {len(names)} cases passed" + (f"; not passed: {', '.join(bad)}" if bad else ""))
    sys.exit(1 if bad else 0)


def world(args, stack, database=None, **settings):
    """A new database, if none is given, and the Servers on it."""
    if database is None:
        database = Database(args.admin)
        stack.callback(database.drop)
    made = World(database, args.work, **settings)
    stack.callback(made.stop)
    return made


def by_name(case):
    """A case that runs only if it is named, because it takes long or much room."""
    case.by_name = True
    return case


def bounds_of(text):
    """The bounds in the catalog's text for a range partition."""
    return re.findall(r"'([^']*)'|(MINVALUE|MAXVALUE)", text)
