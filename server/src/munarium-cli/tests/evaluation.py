# SPDX-License-Identifier: Apache-2.0
"""Run through cargo test or pass a built mmctl path as the only argument."""

import copy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest

ROOT = Path(__file__).resolve().parents[4]
MMCTL = Path(sys.argv.pop(1)).resolve()
KEY = ROOT / "docs/benchmark/answer-keys/answer-key.json"


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def save(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")
    return path


class Command(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MUNARIUMCTL_")}
        self.env["MUNARIUMCTL_URL"] = "http://127.0.0.1:1"

    def invoke(self, *args):
        return subprocess.run(
            [MMCTL, "eval", *map(str, args)], env=self.env, timeout=15,
            text=True, capture_output=True, encoding="utf-8",
        )


class Parity(Command):
    def test_constructed_turns(self):
        # Observe the public suite's actual grader invocations while its
        # temporary fixtures exist. Return Python's result to its own checks.
        spec = importlib.util.spec_from_file_location("qa1_tests", ROOT / "scripts/test_qa1_benchmark.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        exits = []

        def compare(argv, **kwargs):
            expected = subprocess.run(argv, **kwargs)
            if "grade" in argv:
                key, raw = argv[argv.index("--key") + 1], argv[argv.index("--raw") + 1]
                actual = self.invoke("grade", key, raw)
                self.assertEqual(actual.returncode, expected.returncode, actual.stderr)
                exits.append(actual.returncode)
                if expected.returncode == 2:
                    self.assertFalse(actual.stdout)
                else:
                    self.assertEqual(json.loads(actual.stdout), json.loads(expected.stdout))
            return expected

        module.subprocess = SimpleNamespace(run=compare)
        suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(t)
                                   for t in (module.GradeEvidenceTests, module.ScorecardTests))
        outcome = unittest.TestResult()
        suite.run(outcome)
        self.assertTrue(outcome.wasSuccessful(), outcome.errors + outcome.failures)
        self.assertEqual(set(exits), {0, 1, 2, 3})

    def test_qa1_parity(self):
        cases = read(KEY)["cases"]
        self.assertEqual(len(cases), 8)
        rows = []
        for n, case in enumerate(cases):
            expected = case["expect"]
            paths = expected.get("cite_all", [])
            hits = [{"source_path": p, "text": (ROOT / "docs/benchmark/corpus" / p).read_text(
                encoding="utf-8")} for p in paths]
            completion = {"text": expected.get("exact_answers", ["Insufficient evidence."])[0]}
            if paths:
                completion["citations"] = [{"source_path": p} for p in paths]
            rows.append({
                "id": case["id"], "status": "completed" if paths else "abstained",
                "reason": "constructed", "turn": {"hits": hits, "completion": completion},
                "elapsed_ms": n, "usage": {"input_tokens": n, "output_tokens": 0},
            })
        bad = copy.deepcopy(rows)
        bad[0]["turn"]["completion"]["text"] = "17,500.00 or -2.5 and 3"
        bad[1]["turn"]["completion"]["citations"] = [{"source_path": "absent.md"}]
        bad[2]["turn"]["hits"] = [{"source_path": "policy/restricted/private.md"}]
        bad[3]["turn"].pop("hits")
        bad[4]["status"] = "failed"
        bad[5]["status"] = "interrupted"
        bad[6]["turn"]["completion"] = None
        bad[7]["usage"] = None
        for data in (rows, bad, rows[:3], []):
            with self.subTest(count=len(data), failed=data == bad):
                raw = save(self.root / "raw.json", {"schema_version": 1, "run_id": "test", "rows": data})
                expected = subprocess.run(
                    [sys.executable, "-B", ROOT / "scripts/qa1_benchmark.py", "grade",
                     "--key", KEY, "--raw", raw], capture_output=True, text=True, timeout=15,
                )
                self.assertIn(expected.returncode, [0, 1, 3], expected.stderr)
                actual = self.invoke("grade", KEY, raw)
                self.assertEqual(actual.returncode, expected.returncode, actual.stderr)
                self.assertEqual(json.loads(actual.stdout), json.loads(expected.stdout))


class Server(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.handle_request(None)

    def do_POST(self):
        self.handle_request(self.rfile.read(int(self.headers.get("content-length", 0))))

    def handle_request(self, body):
        state = self.server
        state.requests.append((self.path, str(self.headers), body))
        mode = state.mode

        def respond(data, code=200):
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(data).encode())

        def disconnect():
            self.connection.shutdown(socket.SHUT_RDWR)
            self.connection.close()

        if self.path == "/version":
            return respond({"version": "1.6.0"})
        if self.path == "/v1/runbooks/book@1/sessions":
            state.sessions += 1
            if mode == "session" or (mode == "later" and state.sessions == 2):
                return respond({"detail": "private-error test-credential"}, state.code)
            if mode == "changed":
                return respond({"runbook_ref": "book@2", "session_id": "other"})
            if mode == "before":
                return disconnect()
            return respond({"runbook_ref": "book@1", "session_id": f"s{state.sessions}",
                            "permitted_collections": ["visible"]})
        if self.path == "/v1/runbooks/book@1":
            if mode == "changed-first":
                return respond({"runbook_ref": "book@2", "has_completion": True})
            if mode == "preflight" or (mode == "pins" and state.sessions):
                return respond({"detail": "private-error test-credential"}, state.code)
            index = "changed" if mode == "drift" and state.turns else "i1"
            if mode == "after" and state.turns:
                return disconnect()
            return respond({"runbook_ref": "book@1", "has_completion": True, "status": "active",
                            "retrieval": {"model_query_expansion": {} if mode == "extra" else None},
                            "collections": [{"name": "visible", "active_index": index},
                                            {"name": "hidden", "active_index": "private-index"}],
                            "models": {"tasks": {"intent": {}} if mode == "extra" else {},
                                       "default": {"provider": "fixed-config", "model": "v1"}}})
        if self.path == f"/v1/sessions/s{state.sessions}" and mode in ("withheld", "conflict"):
            return respond({"session_id": f"s{state.sessions}", "runbook_ref": "book@1",
                            "turns": [state.saved]})
        if self.path == f"/v1/sessions/s{state.sessions}/turns":
            state.turns += 1
            if mode == "turn":
                return respond({"detail": "private-error test-credential"}, state.code)
            if mode == "stop":
                state.started.set()
                state.release.wait(10)
                return disconnect()
            if mode == "disk":
                save(state.collision, {"existing": True})
            if mode == "during":
                return disconnect()
            if mode == "other_424":
                return respond({"type": "https://example.org/other"}, 424)
            if mode == "refused":
                return respond({"type": "https://example.org/statement-support-refused"}, 424)
            question = json.loads(body)["query"]
            answer = "Insufficient evidence." if question == "Second?" else "Alpha"
            completion = {"provider": "fixed", "model": "v1", "text": answer,
                          "input_tokens": 0, "output_tokens": 2}
            if mode == "certified":
                completion["certification"] = {"id": 3, "reviewed_at": "2026-07-01T00:00:00Z"}
            if mode == "unknown":
                del completion["output_tokens"]
            if mode == "ambiguous":
                completion["provider"] = "openai"
            if mode == "numbers":
                completion["text"] = "Stock 5 [visible/c1]" if state.turns == 1 else "Stock 7 [visible/c1]"
            if mode == "support":
                completion["statement_support"] = {
                    "mode": "disclose", "refused": False, "supported": 1, "weak": 0,
                    "unsupported": 0, "not_checked": 0, "not_statement": 0,
                    "results": [{"start": 0, "end": len(answer), "result": "supported",
                                 "passages": 1, "model_revision": "fixed",
                                 "limits": {"weak": 0.2, "supported": 0.8}}],
                }
            hit = {"source_path": "open.md", "collection": "visible", "chunk_id": "c1",
                   "text": "private-passage"}
            result = {"session_id": f"s{state.sessions}", "ordinal": 1,
                      "hits": [hit], "collections_searched": ["visible"],
                      "envelopes": [{"collection": "visible", "envelope": {
                          "index_version": "i2" if mode == "envelope" else "i1"}}],
                      "completion": completion}
            if mode == "numbers":
                hit["text"] = "Stock 5"
            if mode in ("withheld", "conflict"):
                if mode == "withheld":
                    completion["text"] = ""
                    completion["statement_support"] = {
                        "mode": "require", "refused": True, "supported": 0, "weak": 0,
                        "unsupported": 1, "not_checked": 0, "not_statement": 0,
                        "results": [{"start": 0, "end": 5, "result": "unsupported", "passages": 1}],
                    }
                result["envelope"] = result.pop("envelopes")
                result["query"] = question
                state.saved = result
                return respond({"type": "https://example.org/statement-support-refused"}, 424)
            if mode == "partial":
                result["coverage"] = {"complete": False, "members": [], "policy": "report"}
            if mode == "skipped":
                result["skipped"] = ["visible"]
            if mode == "unresolved":
                completion["text"] = "Alpha [visible/absent]"
            if mode == "missing":
                del result["hits"]
            if mode == "hidden":
                hit["collection"] = "hidden"
                hit["source_path"] = "hidden-name.md"
            return respond(result)
        respond({}, 404)


class Runner(Command):
    def setUp(self):
        super().setUp()
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
        self.server.requests = []
        self.server.mode = "normal"
        self.server.sessions = self.server.turns = 0
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        threading.Thread(target=self.server.serve_forever, args=(0.03,), daemon=True).start()
        self.env.update(MUNARIUMCTL_TOKEN="test-credential", MUNARIUMCTL_UID="tester",
                        MUNARIUMCTL_URL=f"http://127.0.0.1:{self.server.server_port}")
        self.key = self.root / "key-path.json"
        self.out = self.root / "results"
        self.cases = [{"id": "local-id", "split": "test", "ask": "First?",
                       "expect": {"exact_answers": ["Alpha", "key-only"], "cite_all": ["open.md"]}},
                      {"id": "two", "split": "test", "ask": "Second?",
                       "expect": {"insufficient": True}},
                      {"id": "three", "split": "validation", "ask": "Expert?", "expert": True}]
        save(self.key, {"schema_version": 1, "cases": self.cases})
        self.args = [self.key, "book@1", self.out, "--max-calls", "72", "--extra-calls-per-turn", "12"]

    def run_eval(self, code, command="run", *extra):
        result = self.invoke(command, *self.args, *extra)
        self.assertEqual(result.returncode, code, result.stderr)
        self.assertIn("calls", result.stderr)
        self.assertNotIn("test-credential", result.stdout + result.stderr)
        if self.args[4] == "72":
            self.assertIn("72 model calls", result.stderr)
            self.assertIn("4 logical", result.stderr)
        return json.loads(result.stdout)

    def test_certified_reply_never_counts_as_a_model_result(self):
        self.server.mode = "certified"
        report = self.run_eval(3)
        self.assertFalse(report["valid_frozen"])
        self.assertEqual(self.server.turns, 1)
        self.assertEqual(report["rows"][0]["status"], "interrupted")
        self.assertEqual(report["rows"][0]["reason"], "certified answer is not a model result")
        self.assertNotIn("turn", report["rows"][0])
        self.assertEqual(report["measures"]["answer_correctness"]["numerator"], 0)
        self.assertNotIn("Alpha", str(report))

    def test_private_requests_and_experts(self):
        report = self.run_eval(3)
        self.assertEqual(self.server.sessions, 3)
        self.assertTrue(report["small_set"])
        self.assertTrue(report["valid_frozen"])
        self.assertEqual([r["status"] for r in report["rows"]], ["completed", "abstained", "completed"])
        self.assertEqual(report["measures"]["answer_correctness"]["numerator"], 1)
        self.assertEqual(report["measures"]["correct_refusals"]["numerator"], 1)
        for measure in ("answer_correctness", "correct_refusals"):
            self.assertEqual(report["measures"][measure]["denominator"], 1)
        self.assertEqual(report["measures"]["unsupported_numbers"]["numerator"], 0)
        self.assertEqual(report["measures"]["unsupported_numbers"]["denominator"], 3)
        self.assertEqual(report["measures"]["supported_statements"]["denominator"], 0)
        self.assertEqual(report["measures"]["latency"]["denominator"], 3)
        self.assertEqual(report["measures"]["tokens"]["input_tokens"], 0)
        self.assertEqual(report["manifest"]["pins"]["collections"], {"visible": "i1"})
        self.assertEqual([json.loads(body) for path, _, body in self.server.requests if path.endswith("/turns")],
                         [{"query": c["ask"], "complete": True, "decline_certified": True} for c in self.cases])
        for path, headers, body in self.server.requests:
            for local in ("Alpha", "key-path", "local-id", "validation", "expert", "key-only", "exact_answers", "open.md"):
                self.assertNotIn(local, str((path, headers, body)))
            self.assertIn("Bearer test-credential", headers)
            self.assertIn("x-munarium-uid: tester", headers.lower())
            if path.endswith("/turns"):
                self.assertEqual(set(json.loads(body)), {"query", "complete", "decline_certified"})
            else:
                self.assertFalse(body)
        for f in self.out.glob("*"):
            for hidden in ("test-credential", "private-passage", "hidden", "private-index"):
                self.assertNotIn(hidden, f.read_text(encoding="utf-8"))
        original = self.out / "result.json"
        before = original.read_bytes()
        sheet, grades = self.root / "sheet.json", self.root / "grades.json"
        self.assertEqual(self.invoke("export", original, sheet).returncode, 0)
        data = read(sheet)
        self.assertEqual(data["rows"][2]["answer"], "Alpha")
        self.assertEqual(data["rows"][2]["sources"][0]["chunk_id"], "c1")
        data["name"] = "A Reader"
        data["rows"][2]["correct"] = True
        data["rows"][2]["note"] = "grading-note"
        save(sheet, data)
        self.assertEqual(self.invoke("import", original, sheet, grades).returncode, 0)
        for file in (sheet, grades):
            for private in ("test-credential", "key-only", "exact_answers", "private-passage"):
                self.assertNotIn(private, file.read_text(encoding="utf-8"))
        self.assertEqual(read(grades)["identity"], "asserted")
        self.assertEqual(read(grades)["run"], report["id"])
        self.assertEqual(self.invoke("import", original, sheet, grades).returncode, 2)
        data["run"] = "other"
        save(sheet, data)
        self.assertEqual(self.invoke("import", original, sheet, self.root / "other").returncode, 2)
        self.assertEqual(original.read_bytes(), before)
        self.assertNotIn("grading-note", str(self.server.requests))

    def test_duplicate_id(self):
        save(self.key, {"schema_version": 1, "cases": self.cases * 2})
        r = self.invoke("run", *self.args)
        self.assertEqual(r.returncode, 2)
        self.assertIn("duplicate", r.stderr)
        self.assertIn("local-id", r.stderr)
        self.assertFalse(self.server.requests)

    def test_invalid_or_over_budget(self):
        missing = self.cases[0].copy()
        del missing["split"]
        for bad in ([], [missing], [dict(self.cases[0], split=" ")], [dict(self.cases[0], typo=True)],
                    [dict(self.cases[0], expect={})], [dict(self.cases[0], expect={"typo": True})],
                    [dict(self.cases[0], expert=True)], [dict(self.cases[0], ask=" ")],
                    [dict(self.cases[0], expect={"insufficient": False})]):
            save(self.key, {"schema_version": 1, "cases": bad})
            r = self.invoke("run", *self.args)
            self.assertEqual(r.returncode, 2)
            self.assertIn("invalid", r.stderr)
        save(self.key, {"schema_version": 1, "cases": self.cases})
        for options in ([], ["--max-calls", "72"], ["--extra-calls-per-turn", "12"]):
            r = self.invoke("run", *self.args[:3], *options)
            self.assertEqual(r.returncode, 2)
            self.assertIn("calls", r.stderr)
        self.assertFalse(self.server.requests)
        self.args[4] = "71"
        low = self.invoke("run", *self.args)
        self.assertEqual(low.returncode, 2)
        self.assertIn("72 model calls", low.stderr)
        self.assertEqual((self.server.sessions, self.server.turns), (0, 0))
        self.args[4] = "72"
        self.server.requests.clear()
        self.out.mkdir()
        keep = save(self.out / "result.json", {"stay": True})
        self.assertEqual(self.invoke("run", *self.args).returncode, 2)
        self.assertEqual(read(keep), {"stay": True})
        self.assertFalse(self.server.requests)

    def test_thirty(self):
        cases = [dict(self.cases[0], id=str(i)) for i in range(30)]
        save(self.key, {"schema_version": 1, "cases": cases})
        self.args[4] = "720"
        report = self.run_eval(0)
        self.assertFalse(report["small_set"])
        self.assertEqual(self.server.sessions, 30)
        self.assertEqual(report["summary"]["passed"], 30)

    def test_receipts_and_passages(self):
        self.server.mode = "support"
        report = self.run_eval(3, "run", "--passages")
        self.assertEqual(report["measures"]["supported_statements"]["numerator"], 3)
        self.assertEqual(report["measures"]["supported_statements"]["denominator"], 3)
        self.assertEqual(report["rows"][0]["turn"]["hits"][0]["text"], "private-passage")

    def test_versions(self):
        for mode in ("drift", "envelope"):
            self.server.mode = mode
            self.server.turns = 0
            self.args[2] = self.root / mode
            report = self.run_eval(1)
            self.assertFalse(report["valid_frozen"])
            self.assertIn("changed", report["stop"])
            self.assertEqual(self.server.turns, 1)
            self.assertEqual(report["rows"][-1]["status"], "unexecuted")
            self.assertFalse(self.run_eval(1, "resume")["valid_frozen"])
            self.assertEqual(self.server.turns, 1)

    def test_failures(self):
        for mode in ("missing", "refused"):
            self.server.mode = mode
            self.args[2] = self.root / mode
            report = self.run_eval(1)
            self.assertEqual(report["rows"][0]["status"], "abstained" if mode == "refused" else "failed")
            if mode == "refused":
                self.assertFalse(report["rows"][0].get("turn", {}).get("completion", {}).get("text"))
            self.assertNotIn("private-error", str(report))
            self.assertNotIn("test-credential", str(report))

    def test_424_distinguishes_statement_refusal_from_other_errors(self):
        for mode, reason, status in (
            ("refused", "statement-support-refused", "abstained"),
            ("other_424", "HTTP 424", "failed"),
        ):
            with self.subTest(mode=mode):
                self.server.mode = mode
                self.args[2] = self.root / mode
                row = self.run_eval(1)["rows"][0]
                self.assertEqual((row["reason"], row["status"]), (reason, status))

    def test_missing_usage(self):
        for mode in ("unknown", "ambiguous"):
            with self.subTest(mode=mode):
                self.args[2] = self.root / mode
                self.server.mode = mode
                report = self.run_eval(3)
                usage = report["measures"]["tokens"]
                self.assertEqual(usage["denominator"], 0)
                self.assertIsNone(usage["numerator"])
                self.assertEqual(len(usage["unmeasured"]), 3)

    def test_hidden_evidence(self):
        self.server.mode = "hidden"
        report = self.run_eval(1)
        self.assertNotIn("hidden-name", str(report))
        self.assertEqual(report["rows"][0]["status"], "failed")
        self.assertFalse(report["valid_frozen"])

    def test_preflight(self):
        self.server.mode = "extra"
        r = self.invoke("run", *self.args)
        self.assertEqual(r.returncode, 2)
        self.assertIn("90 model calls", r.stderr)
        self.assertEqual(self.server.sessions, 0)

    def test_before_mark(self):
        cases = [self.cases[0], self.cases[1], dict(self.cases[0], id="third", ask="Third?")]
        save(self.key, {"schema_version": 1, "cases": cases})
        for mode in ("preflight", "session", "pins"):
            for status in (401, 403, 429, 503):
                with self.subTest(mode=mode, status=status):
                    self.server.sessions = self.server.turns = 0
                    self.server.mode, self.server.code = mode, status
                    out = self.args[2] = self.root / f"{mode}-{status}"
                    stopped = self.invoke("run", *self.args)
                    self.assertEqual(stopped.returncode, 3, stopped.stderr)
                    report = json.loads(stopped.stdout)
                    self.assertEqual(report["stop"], f"HTTP {status}")
                    self.assertEqual(report["summary"], {"passed": 0, "failed": 0, "not_run": 3})
                    self.assertEqual([r["status"] for r in report["rows"]], ["unexecuted"] * 3)
                    self.assertNotIn("private-error", stopped.stdout + stopped.stderr)
                    self.assertEqual(read(next(out.glob("snapshot-*.json"))), report)
                    for path in ("0.started", "0.json", "result.json"):
                        self.assertFalse((out / path).exists())
                    self.assertEqual(self.server.sessions, 0 if mode == "preflight" else 1)
                    self.assertEqual(self.server.turns, 0)
                    self.server.mode = "normal"
                    resumed = self.run_eval(0, "resume")
                    self.assertTrue(resumed["valid_frozen"])
                    self.assertEqual(resumed["summary"]["passed"], 3)
                    self.assertEqual(self.server.turns, 3)

    def test_retry_preflight_budget(self):
        self.server.mode, self.server.code = "preflight", 503
        self.args[4] = "71"
        self.assertEqual(self.invoke("run", *self.args).returncode, 3)
        self.server.mode = "normal"
        resumed = self.invoke("resume", *self.args)
        self.assertEqual(resumed.returncode, 2)
        self.assertIn("72 model calls", resumed.stderr)
        self.assertEqual((self.server.sessions, self.server.turns), (0, 0))

    def test_unauthorized_turn(self):
        for status in (401, 403):
            with self.subTest(status=status):
                self.server.sessions = self.server.turns = 0
                self.server.mode, self.server.code = "turn", status
                out = self.args[2] = self.root / f"turn-{status}"
                report = self.run_eval(3)
                self.assertEqual(report["stop"], f"HTTP {status}")
                self.assertFalse(report["valid_frozen"])
                self.assertEqual(report["summary"], {"passed": 0, "failed": 0, "not_run": 3})
                self.assertEqual(report["rows"][0]["status"], "interrupted")
                self.assertTrue((out / "0.started").exists())
                self.assertTrue((out / "0.json").exists())
                self.assertEqual(self.server.turns, 1)
                self.server.mode = "normal"
                resumed = self.run_eval(3, "resume")
                self.assertEqual(resumed["rows"][0]["score"]["outcome"], "not_run")
                self.assertEqual(resumed["rows"][0]["reason"], f"HTTP {status}")
                self.assertFalse(resumed["valid_frozen"])
                self.assertEqual(self.server.turns, 3)
                self.assertEqual(self.server.sessions, 3)

    def test_before_mark_version_change(self):
        self.server.mode = "changed"
        report = self.run_eval(1)
        self.assertFalse(report["valid_frozen"])
        self.assertIn("changed", report["stop"])
        self.assertEqual(read(self.out / "result.json"), report)
        self.assertFalse((self.out / "0.json").exists())
        self.assertEqual(report["rows"][0]["status"], "unexecuted")
        self.server.mode = "normal"
        self.assertEqual(self.run_eval(1, "resume"), report)
        self.assertEqual(self.server.turns, 0)

    def test_first_version_change(self):
        self.server.mode = "changed-first"
        stopped = self.invoke("run", *self.args)
        self.assertEqual(stopped.returncode, 1, stopped.stderr)
        report = json.loads(stopped.stdout)
        self.assertIn("changed", report["stop"])
        self.assertEqual(read(self.out / "result.json"), report)
        self.assertEqual(self.server.sessions, 0)
        self.assertFalse((self.out / "0.json").exists())

    def test_later_stop(self):
        self.server.mode, self.server.code = "later", 429
        stopped = self.run_eval(3)
        self.assertFalse(stopped["valid_frozen"])
        self.assertEqual(stopped["rows"][1]["reason"], "HTTP 429")
        self.assertFalse((self.out / "1.json").exists())
        self.assertEqual(self.server.turns, 1)
        self.server.mode = "normal"
        resumed = self.run_eval(3, "resume")
        self.assertTrue(resumed["valid_frozen"])
        self.assertEqual(self.server.turns, 3)
        self.assertEqual(resumed["rows"][0], stopped["rows"][0])

    def test_existing_outcome(self):
        self.server.mode = "disk"
        self.server.collision = self.out / "0.json"
        self.assertEqual(self.invoke("run", *self.args).returncode, 2)
        self.assertEqual(read(self.server.collision), {"existing": True})
        self.assertEqual(self.invoke("resume", *self.args).returncode, 2)
        self.assertEqual(self.server.turns, 1)

    def test_repeated_field(self):
        original = self.key.read_text(encoding="utf-8")
        self.key.write_text(original.replace('"ask":', '"ask":"wrong","ask":', 1), encoding="utf-8")
        self.assertEqual(self.invoke("run", *self.args).returncode, 2)
        self.assertFalse(self.server.requests)

    def test_explanation_and_numbers(self):
        self.server.mode = "numbers"
        r = self.invoke("run", *self.args)
        self.assertEqual(r.returncode, 1)
        report = json.loads(r.stdout)
        numbers = report["measures"]["unsupported_numbers"]
        self.assertEqual((numbers["numerator"], numbers["denominator"]), (2, 3))
        self.assertEqual(report["measures"]["reference_resolution"]["numerator"], 3)
        self.assertEqual(report["measures"]["latency"]["denominator"], 3)
        self.assertIn("exact_answers", r.stderr)
        self.assertIn("unsupported numbers", r.stderr)
        self.assertNotIn("text", report["rows"][0]["turn"]["hits"][0])

    def test_refusal_history(self):
        for mode in ("withheld", "conflict"):
            with self.subTest(mode=mode):
                self.args[2] = self.root / mode
                self.server.mode = mode
                report = self.run_eval(1 if mode == "conflict" else 3)
                self.assertEqual([r["status"] for r in report["rows"]], ["abstained"] * 3)
                self.assertEqual(report["measures"]["supported_statements"]["denominator"],
                                 3 if mode == "withheld" else 0)
                self.assertNotIn("Alpha", str(report))

    def test_incomplete_evidence(self):
        for mode in ("partial", "skipped", "unresolved"):
            with self.subTest(mode=mode):
                self.args[2] = self.root / mode
                self.server.mode = mode
                report = self.run_eval(1)
                row = report["rows"][0]
                self.assertEqual(row["status"], "completed")
                self.assertEqual(row["score"]["evidence_outcome"], "failed")
                self.assertEqual(report["measures"]["tokens"]["denominator"], 3)
                self.assertIn("Alpha", row["turn"]["completion"]["text"])

    def test_process_stop(self):
        self.server.mode = "stop"
        self.server.started = threading.Event()
        self.server.release = threading.Event()
        process = subprocess.Popen([MMCTL, "eval", "run", *map(str, self.args)],
                                   env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            self.assertTrue(self.server.started.wait(10))
            self.assertTrue((self.out / "0.started").is_file())
            self.assertEqual(self.invoke("resume", *self.args).returncode, 2)
        finally:
            process.kill()
            process.communicate(timeout=5)
            self.server.release.set()
        snapshot = self.invoke("report", self.key, self.out)
        self.assertEqual(snapshot.returncode, 3)
        self.assertEqual([r["status"] for r in json.loads(snapshot.stdout)["rows"]],
                         ["interrupted", "unexecuted", "unexecuted"])
        self.server.mode = "normal"
        self.assertEqual(self.run_eval(3, "resume")["rows"][0]["status"], "interrupted")
        self.assertEqual(self.server.turns, 3)

    def test_resume(self):
        for mode in ("before", "during", "after"):
            self.server.turns = 0
            self.server.mode = mode
            self.args[2] = self.root / mode
            report = self.run_eval(3)
            self.assertEqual(report["rows"][-1]["status"], "unexecuted")
            self.assertEqual(report["rows"][0]["status"],
                             {"before": "unexecuted", "during": "interrupted", "after": "completed"}[mode])
            self.server.mode = "normal"
            resumed = self.run_eval(3, "resume")
            self.assertEqual(self.server.turns, 3)
            self.assertEqual(resumed["rows"][-1]["status"], "completed")
            if mode == "during":
                self.assertEqual(resumed["rows"][0]["status"], "interrupted")


if __name__ == "__main__":
    unittest.main()
