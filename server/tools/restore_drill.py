# SPDX-License-Identifier: Apache-2.0
"""Back up, damage, restore and check a disposable installation, and time it.

The drill starts PostgreSQL in a container and Server as a process, with the
originals and the sealed evidence in a directory. It takes a physical base
backup with a log archive, changes the installation, restores the database to
a time before the changes, and runs `object-check` and the recovery epoch
steps. It creates everything that it uses and removes it at the end.

See docs/ops/backup-restore.md. The receipt holds sizes, times and results of
this one run on this one machine.
"""

import argparse
import base64
import contextlib
import hashlib
import http.client
import json
import os
import random
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

IMAGE = (
    "pgvector/pgvector:pg16@sha256:"
    "ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b"
)
TENANT = "drill"
DATA = "/var/lib/postgresql/data"
# Copied under another name first, so that no restore reads half a segment.
ARCHIVE = (
    "test ! -f /archive/%f && cp %p /archive/%f.part && sync /archive/%f.part"
    " && mv /archive/%f.part /archive/%f"
)
NOT_COVERED = [
    "search artifacts, because the drill builds no Datastore index",
    "object versions of a bucket, the drill keeps the earlier file itself",
    "a standby, TLS and more than one Server",
]


class Failed(Exception):
    """A step did not do what the procedure promises."""


def require(ok, what):
    if not ok:
        raise Failed(what)


def content(n, size, revision=0):
    """The same bytes each time. They do not compress."""
    return random.Random(f"{n}/{revision}").randbytes(size)


def name(n):
    return f"drill/{n // 1000:06}/{n:09}.bin"


def number(low):
    def parse(text):
        value = int(text)
        if value < low:
            raise argparse.ArgumentTypeError(f"at least {low}")
        return value

    return parse


def pair(text):
    key, sign, value = text.partition("=")
    if not key or not sign:
        raise argparse.ArgumentTypeError("NAME=VALUE")
    return key, value


def arguments(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    add = parser.add_argument
    add("--server", type=Path, required=True, help="munarium-server executable")
    add("--receipt", type=Path, required=True, help="new JSON file for the results")
    add("--work", type=Path, help="directory for objects, reports and logs")
    add("--documents", type=number(2), default=200, help="before the base backup")
    add("--later-documents", type=number(1), default=50, help="in the log archive")
    add("--document-bytes", type=number(1), default=16384)
    add("--evidence", type=number(1), default=5, help="sealed tables")
    add("--uploads", type=number(1), default=os.cpu_count() or 1, help="at once")
    add("--mode", choices=("presence", "digest"), default="digest")
    add("--prepare", type=Path, help="Python file to run before the base backup")
    add("--cleanup", type=Path, help="Python file to run after the restore time")
    add("--setting", type=pair, action="append", default=[], help="for Server")
    add("--postgres", type=pair, action="append", default=[], help="PostgreSQL setting")
    add("--memory", help="memory limit of a container, such as 2g")
    add("--image", default=IMAGE, help="PostgreSQL with pgvector")
    add("--name", default="munarium-drill", help="first part of each Docker name")
    add("--wait", type=number(1), default=3600, help="seconds for one wait")
    add("--keep", action="store_true", help="leave containers, volumes and files")
    args = parser.parse_args(argv)
    for file in (args.server, args.prepare, args.cleanup):
        if file is not None and not file.is_file():
            parser.error(f"{file} is not a file")
    if args.receipt.exists():
        parser.error("the receipt exists")
    return args


class Steps:
    """Times of the steps, in order. A failed step is the last one."""

    def __init__(self):
        self.rows = []

    @contextlib.contextmanager
    def step(self, title, restore=False):
        print(title, flush=True)
        row = {"step": title, "restore": restore, "ok": False}
        self.rows.append(row)
        start = time.monotonic()
        try:
            yield row
            row["ok"] = True
        finally:
            row["seconds"] = round(time.monotonic() - start, 3)

    def restore_seconds(self):
        return round(sum(r["seconds"] for r in self.rows if r["restore"]), 3)


def until(seconds, what, ready):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = ready()
        if value:
            return value
        time.sleep(0.2)
    raise Failed(f"{what} took longer than {seconds} seconds")


class Postgres:
    """One container at a time. Only names made here are ever removed."""

    def __init__(self, args):
        self.args = args
        self.prefix = f"{args.name}-{secrets.token_hex(4)}"
        self.password = secrets.token_hex(16)
        self.containers = []
        self.volumes = []

    def docker(self, *args, check=True):
        done = subprocess.run(
            ["docker", *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            env={**os.environ, "POSTGRES_PASSWORD": self.password},
        )
        if check and done.returncode:
            raise Failed(f"docker {args[0]}: {done.stderr.strip()[-400:]}")
        return done.stdout.strip()

    def volume(self, kind):
        self.docker("volume", "create", f"{self.prefix}-{kind}")
        self.volumes.append(f"{self.prefix}-{kind}")

    def mount(self, kind, at, mode=""):
        return ("-v", f"{self.prefix}-{kind}:{at}{mode}")

    def helper(self, user, command, *mounts):
        """A short command on the volumes, without a database."""
        self.docker(
            *("run", "--rm", "--network", "none", "--user", user),
            *(x for mount in mounts for x in mount),
            *("--entrypoint", "sh", self.args.image, "-c", command),
        )

    def start(self, kind, settings, *mounts):
        container = f"{self.prefix}-{kind}"
        self.containers.append(container)
        memory = ("--memory", self.args.memory) if self.args.memory else ()
        options = [*self.args.postgres, *settings]
        self.docker(
            *("run", "-d", "--name", container, *memory, "--shm-size", "256m"),
            *("-e", "POSTGRES_PASSWORD", "-p", "127.0.0.1::5432"),
            *self.mount(kind, DATA),
            *(x for mount in mounts for x in mount),
            self.args.image,
            *(x for key, value in options for x in ("-c", f"{key}={value}")),
        )
        self.container = container
        # TCP answers only after the first start inside the image is over.
        until(self.args.wait, "the start of PostgreSQL", self.ready)
        port = self.docker("port", container, "5432/tcp").splitlines()[0]
        address = f"127.0.0.1:{port.rpartition(':')[2]}"
        self.url = f"postgres://postgres:{self.password}@{address}/postgres"

    def ready(self):
        state = self.docker("inspect", "-f", "{{.State.Running}}", self.container)
        if state != "true":
            log = self.docker("logs", "--tail", "5", self.container)
            raise Failed(f"PostgreSQL stopped. {log}")
        answer = self.docker(
            *("exec", self.container, "pg_isready", "-h", "127.0.0.1"), check=False
        )
        return "accepting" in answer

    def run(self, *command):
        return self.docker("exec", "-u", "postgres", self.container, *command)

    def sql(self, text):
        return self.run("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", text)

    def stop(self):
        self.docker("stop", "-t", str(self.args.wait), self.container)

    def remove(self):
        for container in self.containers:
            self.docker("rm", "-f", container, check=False)
        for volume in self.volumes:
            self.docker("volume", "rm", volume, check=False)


class Server:
    def __init__(self, args, work):
        self.args = args
        self.work = work
        self.child = None
        self.token = secrets.token_hex(24)
        self.manager = secrets.token_hex(24)
        keep = ("SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "TMPDIR")
        self.env = {key: os.environ[key] for key in keep if key in os.environ}
        self.env.update(
            {
                "MUNARIUM_TLS": "disabled",
                "MUNARIUM_GRPC_ADDR": "disabled",
                "MUNARIUM_STORE": "postgres",
                "MUNARIUM_SOURCE_STORE": "file",
                "MUNARIUM_FILE_ROOT": str(work / "objects"),
                "MUNARIUM_AUTH_MODE": "static",
                "MUNARIUM_STATIC_TOKENS": f"{self.token}:{TENANT}:rw,"
                f"{self.manager}:{TENANT}:mgmt",
                "MUNARIUM_TOKEN_SECRET": secrets.token_hex(32),
                **dict(args.setting),
            }
        )

    def command(self, *args):
        return subprocess.run(
            [str(self.args.server.resolve()), *args],
            cwd=self.work,
            env=self.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )

    def epoch(self, *args):
        done = self.command("recovery-epoch", *args)
        require(done.returncode == 0, f"recovery-epoch: {done.stderr.strip()}")
        return done.stdout.strip()

    def start(self):
        ports = []
        for _ in range(2):
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                ports.append(sock.getsockname()[1])
        self.port = ports[0]
        self.env["MUNARIUM_HTTP_ADDR"] = f"127.0.0.1:{ports[0]}"
        self.env["MUNARIUM_OPS_ADDR"] = f"127.0.0.1:{ports[1]}"
        with (self.work / "server.log").open("ab") as log:
            self.child = subprocess.Popen(
                [str(self.args.server.resolve())],
                cwd=self.work,
                env=self.env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=log,
            )
        until(self.args.wait, "the start of Server", self.ready)

    def ready(self):
        require(self.child.poll() is None, "Server stopped, see server.log")
        try:
            with contextlib.closing(self.connect()) as conn:
                return self.call(conn, "GET", "/readyz")[0] == 200
        except (OSError, http.client.HTTPException):
            return False

    def connect(self):
        return http.client.HTTPConnection("127.0.0.1", self.port, timeout=300)

    def call(self, conn, method, path, body=None, headers=None, token=None):
        conn.request(
            method,
            path,
            body,
            {
                "Authorization": f"Bearer {token or self.token}",
                "X-Munarium-Uid": "drill",
                **(headers or {}),
            },
        )
        reply = conn.getresponse()
        return reply.status, reply.read()

    def json(self, method, path, body=None, headers=None, token=None, conn=None):
        once = contextlib.nullcontext if conn else contextlib.closing
        with once(conn or self.connect()) as conn:
            status, data = self.call(conn, method, path, body, headers, token)
        require(status == 200, f"{method} {path.split('?')[0]} answered {status}")
        return json.loads(data)

    def put(self, n, size, revision=0, conn=None):
        data = content(n, size, revision)
        stored = self.json(
            "PUT",
            "/v1/sources",
            data,
            {
                "Content-Type": "application/octet-stream",
                "X-Filename": name(n),
                "X-Content-Sha256": hashlib.sha256(data).hexdigest(),
            },
            conn=conn,
        )
        return stored["source_id"]

    def fill(self, first, count, size):
        """Each worker keeps one connection and one document in memory."""
        workers = min(self.args.uploads, count)
        stop = threading.Event()

        def work(offset):
            try:
                with contextlib.closing(self.connect()) as conn:
                    for n in range(first + offset, first + count, workers):
                        if stop.is_set():
                            return
                        self.put(n, size, conn=conn)
            except BaseException:
                stop.set()
                raise

        with ThreadPoolExecutor(workers) as pool:
            for done in [pool.submit(work, n) for n in range(workers)]:
                done.result()

    def seal(self, n):
        data = f'"station","state"\n"drill-{n}","ready"\n'.encode()
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        column = {"type": "string", "nullable": False}
        source = {"source_id": "drill", "source_version": 1, "adapter": "postgres"}
        moment = "2026-11-20T10:00:00Z"
        manifest = {
            "contract_version": "0.1.0",
            "canon": "canon@1",
            "tenant": TENANT,
            "kind": "table",
            "logical_result_hash": digest,
            "artifact_hash": digest,
            "bytes_len": len(data),
            "media_type": "text/csv; charset=utf-8",
            "source": source,
            "versions": {"policy": "drill@1"},
            "schema": {
                "columns": [
                    dict(column, id="c1", name="station", key=True),
                    dict(column, id="c2", name="state"),
                ]
            },
            "identity": {"row_id_rule": "keys", "rows": 1},
            "completeness": {"truncated": False},
            "snapshot_vector": [
                {"source_id": "drill", "replay_level": "sealed_result"}
            ],
            "execution": {"started_at": moment, "ended_at": moment},
            "authorization_class": {"access_level": 0, "compartments": []},
        }
        body = {"manifest": manifest, "bytes_base64": base64.b64encode(data).decode()}
        sealed = self.json(
            "POST",
            "/v1/evidence",
            json.dumps(body),
            {"Content-Type": "application/json"},
        )
        require(sealed.get("state") == "committed", "the evidence is not sealed")
        return sealed["evidence_id"]

    def erase(self, evidence):
        self.json("DELETE", f"/v1/evidence/{evidence}", token=self.manager)

    def continuity(self):
        grant = self.json(
            "POST",
            "/v1/access-tokens",
            json.dumps(
                {"uid": "drill", "access_level": 0, "scopes": ["capabilities_read"]}
            ),
            {"Content-Type": "application/json"},
            self.manager,
        )
        seen = self.json("GET", "/v1/capabilities", token=grant["token"])
        return seen["continuity"]

    def script(self, file):
        """A step of the caller, against the running installation."""
        env = {
            **os.environ,
            **self.env,
            "DRILL_ORIGIN": f"http://127.0.0.1:{self.port}",
            "DRILL_TENANT": TENANT,
            "DRILL_RW_TOKEN": self.token,
            "DRILL_MGMT_TOKEN": self.manager,
        }
        done = subprocess.run([sys.executable, str(file.resolve())], env=env)
        require(done.returncode == 0, f"{file.name} ended with {done.returncode}")

    def stop(self):
        if self.child is not None and self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=60)
            except subprocess.TimeoutExpired:
                self.child.kill()
                self.child.wait()
        self.child = None


def listed(report):
    """What the check named: kind, ID and result of each object."""
    with (report / "objects.jsonl").open(encoding="utf-8") as lines:
        rows = [json.loads(line) for line in lines]
    return sorted((row["kind"], row["id"], row["result"]) for row in rows)


def check(server, report, mode, row, status, expected):
    """The command must end with this status and name exactly these objects."""
    done = server.command("object-check", "--mode", mode, "--report", str(report))
    row["status"] = done.returncode
    require(
        (report / "state.json").is_file() and done.returncode in (0, 1, 3),
        f"object-check ended with {done.returncode}: {done.stderr.strip()[-400:]}",
    )
    row["counts"] = json.loads((report / "state.json").read_text("utf-8"))["counts"]
    found = listed(report)
    row["listed"] = len(found)
    require(
        found == sorted(expected),
        f"object-check named {found[:10]}, expected {sorted(expected)}",
    )
    require(
        done.returncode == status,
        f"object-check ended with {done.returncode}, expected {status}",
    )


def drill(args, work, database, server, steps, facts):
    step = steps.step
    objects = work / "objects"
    objects.mkdir()
    with step("start PostgreSQL with a log archive, and Server"):
        for kind in ("live", "archive", "base", "restored"):
            database.volume(kind)
        archive = database.mount("archive", "/archive")
        base = database.mount("base", "/base")
        database.helper("root", "chown postgres /archive /base", archive, base)
        logged = [
            ("wal_level", "replica"),
            ("archive_mode", "on"),
            ("archive_command", ARCHIVE),
        ]
        database.start("live", logged, archive, base)
        server.env["MUNARIUM_DATABASE_URL"] = database.url
        server.start()
    with step("load documents and evidence"):
        server.fill(0, args.documents, args.document_bytes)
        evidence = [server.seal(n) for n in range(args.evidence)]
        if args.prepare:
            server.script(args.prepare)
    witness = server.epoch("show")

    with step("base backup") as row:
        database.run("pg_basebackup", "-D", "/base", "-c", "fast")
        row["bytes"] = int(database.run("du", "-sb", "/base").split()[0])
    with step("verify the base backup"):
        database.run("pg_verifybackup", "/base")
    after_backup = database.sql("SELECT pg_current_wal_lsn()")
    with step("load documents that only the log archive has"):
        server.fill(args.documents, args.later_documents, args.document_bytes)
    facts["database_bytes"] = int(
        database.sql("SELECT pg_database_size(current_database())")
    )
    facts["log_bytes_to_replay"] = int(
        database.sql(f"SELECT pg_wal_lsn_diff(pg_current_wal_lsn(),'{after_backup}')")
    )
    target = database.sql("SELECT clock_timestamp()")
    facts["restore_to"] = target
    time.sleep(2)

    with step("replace, erase, add and clean up after the restore time"):
        # The earlier version, as a bucket with versions would keep it.
        replaced = objects / TENANT / name(0)
        version = work / "earlier-version"
        shutil.copyfile(replaced, version)
        original = server.put(0, args.document_bytes + 1, revision=1)
        server.erase(evidence[0])
        total = args.documents + args.later_documents
        added = server.put(total, args.document_bytes)
        if args.cleanup:
            server.script(args.cleanup)
    with step("archive the last log segment and stop the old writer"):
        server.stop()
        last = database.sql("SELECT pg_walfile_name(pg_current_wal_lsn())")
        database.sql("SELECT pg_switch_wal()")
        done = f"test -f /archive/{last} && echo yes || true"
        until(
            args.wait,
            "the log archive",
            lambda: database.run("sh", "-c", done) == "yes",
        )
        database.stop()

    with step("copy the base backup", restore=True):
        fresh = database.mount("restored", DATA)
        database.helper("root", f"chown postgres {DATA}", fresh)
        database.helper(
            "postgres",
            f"cp -a /base/. {DATA}/ && chmod 700 {DATA}"
            f" && touch {DATA}/recovery.signal",
            database.mount("base", "/base", ":ro"),
            fresh,
        )
    with step("replay the log to the restore time", restore=True):
        recovery = [
            ("restore_command", "cp /archive/%f %p"),
            ("recovery_target_time", target),
            ("recovery_target_action", "promote"),
            # The restored writer must not write into the archive of the old.
            ("archive_mode", "off"),
        ]
        segments = database.mount("archive", "/archive", ":ro")
        database.start("restored", recovery, segments)
        until(
            args.wait,
            "the replay of the log",
            lambda: database.sql("SELECT pg_is_in_recovery()") == "f",
        )
        server.env["MUNARIUM_DATABASE_URL"] = database.url

    # Both objects changed after the restore time. Nothing else may be named.
    gone = ("evidence", evidence[0], "missing")
    other = ("original", original, "wrong-size")
    with step("check all objects", restore=True) as row:
        check(server, work / "check-1", args.mode, row, 1, [gone, other])
    with step("bring back the earlier version of the original", restore=True):
        shutil.copyfile(version, replaced)
        require(
            replaced.read_bytes() == content(0, args.document_bytes),
            "the earlier version has other bytes",
        )
    with step("advance the recovery epoch and start Server", restore=True):
        require(server.epoch("show") == witness, "another installation")
        advanced = server.epoch("advance", witness)
        require(advanced != witness, "the epoch did not change")
        server.env["MUNARIUM_RECOVERY_WITNESS"] = advanced
        server.start()
    with step("apply the erasure again", restore=True):
        server.erase(evidence[0])
    with step("check all objects again", restore=True) as row:
        erased = [("evidence", evidence[0], "not-required")]
        check(server, work / "check-2", args.mode, row, 0, erased)
    with step("compare the restored installation"):
        require(server.continuity() == "current", "the epoch is not current")
        with contextlib.closing(server.connect()) as conn:
            status, _ = server.call(conn, "GET", f"/v1/sources/{added}")
        require(status == 404, "a document from after the restore time is there")
        rows = int(database.sql("SELECT count(*) FROM sources"))
        facts["restored_documents"] = rows
        require(args.prepare or rows == total, f"{rows} documents, expected {total}")


def main(argv=None):
    args = arguments(argv)
    receipt = args.receipt.open("x", encoding="utf-8")
    steps = Steps()
    facts = {}
    result = {
        "drill": "restore",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "passed": False,
        "sizes": {
            key: getattr(args, key)
            for key in ("documents", "later_documents", "document_bytes", "evidence")
        },
        "mode": args.mode,
        "uploads": args.uploads,
        "image": args.image,
        "processors": os.cpu_count(),
        "not_covered": NOT_COVERED,
    }
    if args.work:
        args.work.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="restore-drill-", dir=args.work)).resolve()
    database, server = Postgres(args), Server(args, work)
    try:
        with args.server.open("rb") as file:
            result["server_sha256"] = hashlib.file_digest(file, "sha256").hexdigest()
        drill(args, work, database, server, steps, facts)
        result["passed"] = True
    except (Failed, OSError, ValueError, http.client.HTTPException) as error:
        result["error"] = str(error) or type(error).__name__
        print(f"failed: {result['error']}", file=sys.stderr)
    finally:
        server.stop()
        if not args.keep:
            database.remove()
            # After a failure the log and the reports say why.
            if result["passed"]:
                shutil.rmtree(work)
        if work.exists():
            print(f"files: {work}")
        result.update(facts, steps=steps.rows)
        if result["passed"]:
            result["restore_seconds"] = steps.restore_seconds()
        with receipt:
            json.dump(result, receipt, indent=2)
            receipt.write("\n")
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
