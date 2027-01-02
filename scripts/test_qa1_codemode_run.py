# SPDX-License-Identifier: Apache-2.0
"""The CM7 client, accounting and comparison must work without API access."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from qa1_tables import SIZES, identity, table


class ClientTests(unittest.TestCase):
    def test_qualification(self):
        import qa1_mcp as mcp

        for revision in mcp.REVISIONS:
            with self.subTest(revision=revision):
                server = mcp.ScriptedServer()
                events = []
                target = mcp.fixture_target("small")
                client = mcp.Client(revision, "compute", target, server, events.append)
                client.connect()
                client.start()
                data = client.compute("(rows) => rows.length")
                self.assertEqual(data["result"], 240)
                self.assertIn("Computed", client.display('{"standing":"uncertain","value":1}'))
                self.assertIn("uncertain", client.display('{"standing":"uncertain","value":1}'))
                methods = [event["request"]["method"] for event in events]
                connect = (["server/discover"] if revision == "2026-07-28" else
                           ["initialize", "notifications/initialized"])
                self.assertEqual(methods, connect + ["tools/list", "tools/call", "tools/call"])
                last = events[-1]
                self.assertEqual(last["headers"]["MCP-Protocol-Version"], revision)
                params = last["request"]["params"]
                if revision == "2026-07-28":
                    self.assertEqual(last["headers"]["Mcp-Name"], "compute_evidence")
                    self.assertEqual(last["headers"]["Mcp-Method"], "tools/call")
                    self.assertEqual(params["_meta"]["io.modelcontextprotocol/protocolVersion"], revision)
                self.assertEqual(set(params["arguments"]), {"mode", "evidence_id", "artifact_hash", "program"})
                self.assertEqual(params["arguments"]["artifact_hash"], identity(table("small"))["artifact_hash"])
                with self.assertRaises(ValueError):
                    client.compute("(rows) => rows.length")

    def test_repeat_policy(self):
        import qa1_mcp as mcp

        for rev in mcp.REVISIONS:
            for problem in ("program-invalid", "program-failed", "program-limit", "compute-timeout",
                            "compute-unavailable", "overloaded", "evidence-incomplete",
                            "evidence-not-computable", "evidence-hash-mismatch", "scope-missing",
                            "mcp-audit-unavailable", "rate-limited"):
                with self.subTest(rev=rev, problem=problem):
                    events = []
                    client = mcp.Client(rev, "compute", mcp.fixture_target("small"),
                                        mcp.ScriptedServer([problem]), events.append)
                    client.connect()
                    client.start()
                    original = "(rows) => rows.length"
                    with patch("qa1_mcp.time.sleep") as wait:
                        client.compute(original)
                        if problem in ("compute-timeout", "compute-unavailable", "overloaded"):
                            wait.assert_called_once()
                            self.assertTrue(client.derived)
                            self.assertEqual(events[-2]["request"]["params"], events[-1]["request"]["params"])
                        else:
                            wait.assert_not_called()
                            before = len(events)
                            with self.assertRaises(ValueError):
                                client.compute(original)
                            self.assertEqual(len(events), before)
                            if problem.startswith("program-"):
                                client.compute("(r) => r.length")
                            else:
                                with self.assertRaises(ValueError):
                                    client.compute("(r) => r.length")

    def test_wrong_marking(self):
        import qa1_mcp as mcp

        def transport(*args):
            status, body = server(*args)
            if body and body.get("result", {}).get("_meta", {}).get(mcp.KIND) == "derived":
                body["result"]["_meta"][mcp.KIND] = "native"
            return status, body

        for revision in mcp.REVISIONS:
            server = mcp.ScriptedServer()
            client = mcp.Client(revision, "compute", mcp.fixture_target("small"),
                                transport, lambda _: None)
            client.connect()
            client.start()
            with self.assertRaises(ValueError):
                client.compute("(rows) => rows.length")
            self.assertFalse(client.derived)


class AccountingTests(unittest.TestCase):
    def test_budget(self):
        import qa1_model as model

        self.assertEqual(model.ceiling(model.HAIKU) * 86, 4_086_169_600)
        self.assertEqual(model.ceiling(model.LUNA) * 86, 4_931_584_000)
        calls = []
        sample = dict(input_tokens=20, output_tokens=30,
                      input_tokens_details=dict(cached_tokens=5, cache_write_tokens=3))
        self.assertEqual(model.bill(model.LUNA, sample), (20, 30, 16625))
        haiku = dict(input_tokens=12, output_tokens=30, cache_read_input_tokens=5,
                     cache_creation_input_tokens=3, cache_creation=dict(
                         ephemeral_5m_input_tokens=2, ephemeral_1h_input_tokens=1))
        self.assertEqual(model.bill(model.HAIKU, haiku), (20, 30, 16700))
        for bad in ({}, dict(sample, input_tokens=True), dict(sample, input_tokens=3),
                    dict(sample, output_tokens=2049), dict(sample, input_tokens_details={})):
            with self.assertRaises(ValueError):
                model.bill(model.LUNA, bad)
        wallet = model.Wallet(100, calls.append)
        with self.assertRaises(ValueError):
            wallet.call(model.LUNA, "question", lambda *_: self.fail("over budget"))
        self.assertFalse(calls)

    def test_unknown_charge(self):
        import qa1_model as model

        events = []
        wallet = model.Wallet(model.ceiling(model.LUNA), events.append)
        with self.assertRaises(TimeoutError):
            wallet.call(model.LUNA, "question", self.disconnect)
        self.assertEqual(wallet.spent, events[0]["reserved_nusd"])
        self.assertGreater(wallet.spent, 0)
        with self.assertRaises(ValueError):
            wallet.call(model.LUNA, "question", lambda *_: self.fail("unknown charge"))

    @staticmethod
    def disconnect(*args):
        raise TimeoutError

    def test_changed_key(self):
        from qa1_codemode import KEY, QUESTIONS, check_answers, verify

        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "changed.json"
            key = json.loads(KEY.read_text(encoding="utf-8"))
            questions = json.loads(QUESTIONS.read_text(encoding="utf-8"))
            # Isolate the comparison after the full independent reference run in cm-check.
            references = {case: item["answer"] for case, item in key.items()}
            edges = dict.fromkeys(key)
            for case, field, value, reason in (
                ("cm01", "answer", "0.01", "reference disagreement"),
                ("cm35", "answer", "0.00", "refusal mismatch"),
                ("cm12", "wrong", key["cm12"]["answer"], "grading mismatch"),
                ("cm04", "tolerance", 100, "grading mismatch"),
            ):
                changed = dict(key, **{case: dict(key[case], **{field: value})})
                with self.assertRaisesRegex(ValueError, reason):
                    check_answers(changed, questions, references, references, edges)
            del key["cm02"]
            path.write_text(json.dumps(key), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "count changed"):
                verify(path)


class RunnerTests(unittest.TestCase):
    def test_schedule(self):
        import qa1_run as run

        rows = run.schedule()
        self.assertEqual(len(rows), 344)
        self.assertEqual(run.digest(rows[:320]),
                         "sha256:3d02e65923a8d6caf832faea7e03fadd519dc9ac982ad6c6ebab8fa4b9eee4d1")
        self.assertEqual({row["case"] for row in rows[320:]}, {"cm41", "cm42", "cm43"})
        self.assertEqual(rows, run.schedule())
        self.assertEqual(len({tuple(row.values()) for row in rows}), len(rows))
        for i in range(0, len(rows), 2):
            first, second = rows[i:i+2]
            self.assertEqual(first["arm"], ("compute", "paging")[(i // 2) % 2])
            self.assertEqual(first, dict(second, arm=first["arm"]))
            self.assertNotEqual(first["arm"], second["arm"])

    def test_only_grand_total_decides(self):
        import qa1_run as run

        order = [dict(run.schedule()[0], case=case, arm=arm)
                 for case in ("cm02", "cm43") for arm in run.ARMS]
        for grades, expected in [
                (["right", "right", "wrong_confident", "unanswered"], ("hold", "pass")),
                (["wrong_confident", "right", "right", "wrong_confident"], ("pass", "hold"))]:
            with TemporaryDirectory() as tmp, patch.object(run, "schedule", return_value=order):
                folder = Path(tmp) / "run"
                frozen = run.plan(folder, "offline")
                self.assertEqual(run.execute(folder)["completed"], 4)
                # Only exercise the paid verdict path after the offline run is complete.
                with patch.object(run, "read_plan", return_value=dict(frozen, mode="paid")), \
                        patch("qa1_codemode.grade", side_effect=grades):
                    report = run.score(folder)
                self.assertEqual((report["verdict"], report["without_wide"]), expected)
                self.assertEqual(report["wide"]["paging"]["input_limited"], 0)

    def test_no_keys_or_external_requests(self):
        import qa1_run as run
        from qa1_codemode import KEY
        from qa1_model import MAX_INPUT

        original = Path.open

        def check(path, *args, **kwargs):
            self.assertNotEqual(path.resolve(), KEY.resolve())
            return original(path, *args, **kwargs)

        with TemporaryDirectory() as tmp, patch("socket.socket.connect", side_effect=AssertionError):
            folder = Path(tmp) / "private"
            plan = run.plan(folder, "offline")
            with patch.object(Path, "open", check):
                receipt = run.execute(folder)
            self.assertEqual(receipt["completed"], 344)
            self.assertEqual(receipt["spent_nusd"], 0)
            self.assertEqual(receipt["plan"], plan["id"])
            self.assertLessEqual(receipt["max_input_bound"], MAX_INPUT)
            report = run.score(folder)
            self.assertEqual(report["verdict"], "rehearsal")
            self.assertEqual(report["overall"]["paging"]["unanswered"], 172)
            self.assertEqual(report["overall"]["compute"]["ran"], 172)
            self.assertEqual(report["wide"]["paging"]["unanswered"], 12)
            self.assertEqual(report["wide"]["paging"]["replacements"], 0)
            self.assertEqual(report["without_wide"], "rehearsal")
            self.assertEqual(report["splits"]["original"]["compute"]["ran"], 160)
            with self.assertRaises(FileExistsError):
                run.execute(folder)
            with self.assertRaises(FileExistsError):
                run.plan(folder, "offline")

    def test_private_record_boundary(self):
        import qa1_mcp as mcp

        with self.assertRaises(ValueError):
            mcp.outside(Path(__file__).parent / "private")

    def test_comparison(self):
        from qa1_run import decide

        def verdict(compute=0, paging=0, unreadable=0, ran=80, missing=0):
            return decide({"compute": dict(wrong_confident=compute, unreadable=unreadable,
                                           ran_answerable=ran, answerable=100),
                           "paging": dict(wrong_confident=paging)}, missing)
        self.assertEqual(verdict(1, 1), "pass")
        self.assertEqual(verdict(1, 0), "hold")
        self.assertEqual(verdict(0, 1), "pass")
        self.assertEqual(verdict(0, 1, 2), "hold")
        self.assertEqual(verdict(0, 1, 1), "pass")
        self.assertEqual(verdict(ran=79), "incomplete")
        self.assertEqual(verdict(missing=1), "incomplete")


class InteractionTests(unittest.TestCase):
    def test_later_page_and_second_program(self):
        import qa1_mcp as mcp

        client = mcp.Client(mcp.MODERN, "paging", mcp.fixture_target("large"),
                            mcp.ScriptedServer(arm="paging", name="large"), lambda _: None)
        client.connect()
        client.start()
        self.assertEqual(client.page(2, cursor=500)["rows"][0]["line"], "501")
        self.assertIn("inputSchema", client.tool)
        client = mcp.Client(mcp.LEGACY, "compute", mcp.fixture_target("small"),
                            mcp.ScriptedServer(), lambda _: None)
        client.connect()
        client.start()
        client.compute("(rows) => rows.length")
        client.compute("(r) => r.length")

    def test_haiku_and_cut_reply(self):
        import qa1_model as model

        self.assertEqual(model.request(model.HAIKU, "question")["thinking"], {"type": "disabled"})
        data = dict(model=model.HAIKU, content=[{"type": "thinking"}, {"type": "text", "text": "hi"}],
                    stop_reason="end_turn", usage=dict(input_tokens=1, cache_creation_input_tokens=0,
                                                       cache_read_input_tokens=0, output_tokens=10))
        self.assertEqual(model.output_text(model.HAIKU, data), "hi")
        wallet = model.Wallet(1_000_000_000, lambda _: None)
        text, counts = wallet.call(model.HAIKU, "q", lambda *_: dict(data, stop_reason="max_tokens"))
        self.assertFalse(text)
        self.assertEqual(wallet.spent, 5100)


class StopTests(unittest.TestCase):
    def test_resume(self):
        import qa1_run as run

        with TemporaryDirectory() as tmp, patch("qa1_run.schedule", return_value=run.schedule()[:4]):
            root = Path(tmp)
            folder = root / "records"
            plan = run.plan(folder, "offline")
            seen = []

            def interrupted(client):
                seen.append(client.arm)
                if len(seen) == 3:
                    raise run.model.TransportStop("timeout")
                return '{"standing":"unanswered","value":null}' if len(seen) == 1 else run_script(client)

            run_script = run.scripted
            with patch("qa1_run.scripted", interrupted):
                first = run.execute(folder)
            self.assertEqual(first["completed"], 1)
            self.assertEqual(first["attempts"][-1]["requests"], 1)
            with self.assertRaises(ValueError):
                run.execute(folder, resume=True)
            start = root / "authority.json"
            run.save(start, dict(plan=plan["id"], previous=first["id"], reference="offline-resume",
                                 reserved_nusd=0, date_utc=run.now()[:10], prices_checked=False, action="resume"))
            second = run.execute(folder, start, resume=True)
            self.assertEqual(second["completed"], 4)
            self.assertEqual([row["index"] for row in second["attempts"]], [1, 2, 3])
            score = run.score(folder)
            self.assertEqual(len(score["cases"]), 5)
            self.assertEqual(score["cases"][0]["outcome"], "unanswered")
            self.assertEqual(score["cases"][1]["outcome"], "interrupted")
            path = folder / first["attempts"][0]["trace"]
            path.write_text("changed", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "trace changed"):
                run.history(folder, plan)

    def test_paid_requires_matching_record(self):
        import qa1_run as run

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            candidate = root / "candidate.json"
            run.save(candidate, run.seal("candidate", evidence={n: "ev-" + n for n in SIZES},
                                        worker="sha256:" + "1" * 64, server="sha256:" + "2" * 64,
                                        revision="3" * 40))
            plan = run.plan(root / "paid", "paid", candidate)
            with patch("socket.socket.connect", side_effect=AssertionError):
                with self.assertRaisesRegex(ValueError, "start record"):
                    run.execute(root / "paid")
                start = root / "start.json"
                run.save(start, dict(plan=plan["id"], previous=None, reference="wrong",
                                     reserved_nusd=run.COST - 1, date_utc=run.now()[:10],
                                     prices_checked=True, action="start"))
                with self.assertRaisesRegex(ValueError, "start record"):
                    run.execute(root / "paid", start)

    def test_page_refusal_and_later_direct_read(self):
        import qa1_mcp as mcp
        import qa1_run as run

        client = mcp.Client(mcp.MODERN, "paging", mcp.fixture_target("large"),
                            mcp.ScriptedServer(arm="paging", name="large"), lambda _: None)
        client.connect()
        client.start()

        def call(cursor, limit):
            return run.dispatch(client, dict(name=mcp.READ, arguments=dict(
                evidence_id=client.evidence, rows=dict(cursor=cursor, limit=limit))))

        self.assertIn("refused", call(0, 121))
        self.assertEqual(call(90000, 120)["rows"][0][0], "90001")
        self.assertEqual(call(0, 120)["rows"][0][0], "1")
        self.assertIn("refused", call(0, 1))
        self.assertIn("refused", run.dispatch(client, {"name": "other"}))

    def test_full_small_after_one_refusal(self):
        import qa1_mcp as mcp
        import qa1_run as run

        for name in run.model.MODELS:
            client = mcp.Client(mcp.LEGACY, "paging", mcp.fixture_target("small"),
                                mcp.ScriptedServer(arm="paging"), lambda _: None)
            scripted = run.scripted
            refused = False

            def stand_in(current):
                nonlocal refused
                if not refused:
                    refused = True
                    return json.dumps(dict(name=mcp.READ, arguments=dict(
                        evidence_id=current.evidence, rows=dict(limit=500))))
                return scripted(current)

            events = []
            with patch("qa1_run.scripted", stand_in):
                result = run.play(client, {"ask": "Count the rows."}, name, None, False, events.append)
            self.assertEqual(result["rows_delivered"], 240)
            self.assertEqual(result["calls"], 4)
            self.assertIn("refused", events[1]["client_reply"])
            self.assertTrue(all("refused" not in event["client_reply"] for event in events[2:]
                                if "client_reply" in event))
            self.assertLess(sum(e.get("input_bound", 0) for e in events), run.model.INPUT)


class ProviderFixtureTests(unittest.TestCase):
    def test_paid_path_with_local_responses(self):
        import qa1_run as run

        with TemporaryDirectory() as tmp, patch("qa1_run.schedule", return_value=run.schedule()[:4]):
            root = Path(tmp)
            candidate = root / "candidate.json"
            run.save(candidate, run.seal("candidate", evidence={n: "ev-" + n for n in SIZES},
                                        worker="sha256:" + "0" * 64, server="sha256:" + "2" * 64,
                                        revision="3" * 40))
            folder = root / "paid"
            plan = run.plan(folder, "paid", candidate)
            seen = []
            interrupted = False

            def local(arm):
                def transport(headers, request):
                    if request["method"] == "tools/call":
                        name = request["params"]["arguments"]["evidence_id"][3:]
                        server = run.mcp.ScriptedServer(arm=arm, name=name)
                        server.target["evidence_id"] = "ev-" + name
                    else:
                        server = run.mcp.ScriptedServer(arm=arm)
                    return server(headers, request)
                return transport

            def provider(name, body):
                nonlocal interrupted
                prompt = body["messages"][0]["content"]
                context = json.loads(prompt.split("\n")[-1])
                self.assertNotIn("wrong", context)
                self.assertNotIn("key", context)
                self.assertEqual(context["requests_left"], 7 if len(seen) == 2 else 8)
                seen.append(context["tool"]["name"])
                if len(seen) == 2 and not interrupted:
                    interrupted = True
                    raise run.model.TransportStop("timeout")
                return dict(model=name, content=[dict(type="text", text='{"standing":"answered","value":1}')],
                            stop_reason="end_turn", usage=dict(input_tokens=100, output_tokens=5,
                            cache_creation_input_tokens=0, cache_read_input_tokens=0))

            def authority(previous=None):
                path = root / ("resume.json" if previous else "start.json")
                run.save(path, dict(plan=plan["id"], previous=previous, reference="scripted-only",
                                    reserved_nusd=run.COST, date_utc=run.now()[:10],
                                    prices_checked=True, action="resume" if previous else "start"))
                return path

            with patch("qa1_native.accepted", return_value="native-test-id"), patch("qa1_model.provider", provider), \
                    patch("qa1_mcp.loopback", local), \
                    patch("socket.socket.connect", side_effect=AssertionError):
                first = run.execute(folder, authority())
                self.assertEqual(first["native_report"], "native-test-id")
                self.assertEqual(run._read_json(folder / "started-000.json")["native_report"], first["native_report"])
                self.assertEqual(first["completed"], 1)
                self.assertTrue(first["attempts"][-1]["unknown_charge"])
                second = run.execute(folder, authority(first["id"]), resume=True)
                self.assertEqual(second["spent_nusd"], first["spent_nusd"] + 3 * 12500)
                self.assertEqual(second["completed"], 4)
                self.assertEqual(run.score(folder)["verdict"], "incomplete")


class EndToEndTests(unittest.TestCase):
    def test_wrong_scripted_result_stops_trial(self):
        import qa1_run as run

        fake = run.mcp.ScriptedServer()

        def transport(headers, request):
            status, body = fake(headers, request)
            if request["params"].get("arguments", {}).get("mode") == "run":
                result = body["result"]
                result["structuredContent"]["result"] = 0
                result["content"][0]["text"] = json.dumps(result["structuredContent"])
            return status, body

        client = run.mcp.Client(run.mcp.MODERN, "compute", fake.target, transport, lambda _: None)
        with self.assertRaisesRegex(ValueError, "row count"):
            run.play(client, {"ask": "x"}, run.model.HAIKU, None, False, lambda _: None)

    def test_fictional_seed(self):
        import qa1_run as run

        targets = {}

        def server(origin, token, method, path, headers, body):
            if path == "/v1/evidence":
                data = json.loads(body)["manifest"]
                rows = data["identity"]["rows"]
                eid = f"ev-{rows}"
                name = next(n for n, count in SIZES.items() if count == rows)
                self.assertEqual(data["schema"]["columns"], run.columns(name))
                self.assertNotIn("rows_excluded", data["completeness"])
                targets[eid] = data
                return 200, dict(state="pending", evidence_id=eid, grant=dict(grant_id="gr-1"))
            eid = path.split("/")[3]
            if method == "PUT":
                self.assertEqual(identity(body)["artifact_hash"], targets[eid]["artifact_hash"])
                return 204, None
            return 200, dict(evidence_id=eid, state="committed")

        with TemporaryDirectory() as tmp, patch.dict("os.environ", CM5_URL="http://127.0.0.1:1",
                CM7_SEAL_TOKEN="stand-in"), patch("qa1_mcp.local_request", server):
            path = Path(tmp) / "candidate.json"
            run.seed(path, "test", "a" * 40, "sha256:" + "b" * 64, "sha256:" + "c" * 64)
            self.assertEqual(len(targets), 4)
            self.assertNotIn("stand-in", path.read_text(encoding="utf-8"))
            self.assertNotIn("gr-1", path.read_text(encoding="utf-8"))

    def test_multiple_programs_and_refusal(self):
        import qa1_run as run

        fake = run.mcp.ScriptedServer()
        client = run.mcp.Client(run.mcp.MODERN, "compute", fake.target, fake, lambda _: None)
        client.connect()
        client.start()
        call = run.tool_request(run.scripted(client))
        run.dispatch(client, call)
        self.assertIn("refused", run.dispatch(client, call))
        call["arguments"]["program"] = "(r) => r.length"
        self.assertEqual(run.dispatch(client, call)["result"], 240)


    def test_worked_example(self):
        import qa1_mcp as mcp
        from frozen_eval import digest

        def example(arm):
            fake = mcp.ScriptedServer(arm=arm)
            fake.target.update(identity(mcp.EXAMPLE), evidence_id="ev-1", rows=4)

            def transport(headers, request):
                if request["method"] != "tools/call":
                    return fake(headers, request)
                args = request["params"]["arguments"]
                if args.get("mode") == "run":
                    self.assertEqual(mcp.sha256(args["program"].encode()).hexdigest(),
                                     "60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42")
                    result = {"east": 1, "west": 2}
                    value = dict(evidence_id="ev-1", artifact_hash=identity(mcp.EXAMPLE)["artifact_hash"],
                                 coverage=dict(truncated=False), rows=4, mode="run", profile="codemode-v1",
                                 derived=True, result=result, result_sha256=digest(result),
                                 program_sha256="sha256:" + mcp.sha256(args["program"].encode()).hexdigest())
                    kind = "derived"
                elif "rows" in args:
                    start = args["rows"]["cursor"]
                    data = [("west", "queued"), ("east", "queued"), ("west", "ready"), ("west", "done")]
                    rows = [dict(dome=z, state=s) for z, s in data[start:start + 2]]
                    value = {"evidence_id": "ev-1", "from": start, "rows": rows, "total": 4,
                             "has_more": not start, "next_cursor": None if start else 2}
                    kind = "projection"
                else:
                    status, body = fake(headers, request)
                    value = body["result"]["structuredContent"]
                    if arm == "paging":
                        value["identity"]["rows"] = 4
                    else:
                        value["rows"] = 4
                    kind = body["result"]["_meta"][mcp.KIND]
                return 200, dict(jsonrpc="2.0", id=request["id"], result=dict(
                    _meta={mcp.KIND: kind}, structuredContent=value, isError=False,
                    content=[dict(type="text", text=json.dumps(value))]))
            return transport

        with TemporaryDirectory() as tmp, patch("qa1_mcp.loopback", example), \
                patch.dict("os.environ", CM5_EVIDENCE_ID="ev-1"):
            folder = Path(tmp) / "qualification"
            self.assertEqual(mcp.qualify(folder)["example"], "passed")
            self.assertEqual(len(list(folder.glob("*.jsonl"))), 4)


    def test_luna_cache_and_no_native_tools(self):
        import qa1_model as model

        usage = dict(input_tokens=40, output_tokens=20, input_tokens_details=dict(
            cached_tokens=4, cache_write_tokens=7,
            cache_write_tokens_details=dict(ttl_30m_tokens=3, ttl_12h_tokens=4)))
        response = dict(model="gpt-6-luna-2026-12-01", status="completed", service_tier="default",
                        usage=usage, output=[dict(type="message", content=[
                            dict(type="output_text", text="final")])])
        recorded = []
        wallet = model.Wallet(model.ceiling(model.LUNA), recorded.append)
        text, counts = wallet.call(model.LUNA, "question", lambda *_: response)
        self.assertEqual(text, "final")
        self.assertEqual(counts, (40, 20, 14315))
        for name in model.MODELS:
            self.assertNotIn("tools", model.request(name, "question"))
        with self.assertRaises(ValueError):
            model.output_text(model.LUNA, dict(response, output=[dict(type="function_call")]))
        with self.assertRaises(ValueError):
            model.output_text(model.LUNA, dict(response, model="another-model"))

    def test_refusal_is_final_without_retry(self):
        import qa1_model as model

        wallet = model.Wallet(model.ceiling(model.LUNA), lambda _: None)
        response = dict(model=model.LUNA, status="completed", service_tier="default",
                        usage=dict(input_tokens=20, output_tokens=5, input_tokens_details=dict(
                            cached_tokens=0, cache_write_tokens=0)),
                        output=[dict(type="message", content=[dict(type="refusal")])])
        with self.assertRaisesRegex(ValueError, "provider refusal"):
            wallet.call(model.LUNA, "question", lambda *_: response)
        self.assertEqual(wallet.spent, 4500)


class ReviewTests(unittest.TestCase):
    def test_format_and_tool_corrections(self):
        import qa1_run as run
        import qa1_mcp as mcp

        for arm, other in (("compute", mcp.READ), ("paging", mcp.COMPUTE)):
            events = []
            client = mcp.Client(mcp.MODERN, arm, mcp.fixture_target("small"),
                                mcp.ScriptedServer(arm=arm), events.append)
            final = '{"standing":"answered","value":2}'
            original = run.scripted

            def replies():
                yield json.dumps(dict(name=other, arguments={}))
                yield "I will check.\n{}"
                yield '{"name":"x","arguments":{"program":"raw\nline"}}'
                yield chr(96) * 3 + "json\n" + original(client) + "\n" + chr(96) * 3
                yield final

            with patch("qa1_run.scripted", side_effect=replies()):
                answer = run.play(client, {"ask": "How many?"}, run.model.HAIKU, None, False, events.append)
            self.assertEqual(answer["calls"], 5)
            self.assertEqual(answer["final"], final)
            self.assertEqual(sum("refused" in e.get("client_reply", {}) for e in events), 3)
            self.assertEqual(sum(e.get("request", {}).get("method") == "tools/call" for e in events), 2)
            self.assertNotIn(other, run.PROMPT[arm])

    def test_transport_faults(self):
        import socket
        import ssl
        import qa1_model as model
        import qa1_mcp as mcp

        for fault in (socket.gaierror(), ssl.SSLEOFError(), OSError(101, "unreachable")):
            with patch.object(mcp.HTTPConnection, "request", side_effect=fault):
                with self.assertRaises(model.TransportStop):
                    mcp.local_request("http://127.0.0.1:1", "fixture", "POST", "/", {}, b"")
            with patch.object(model.HTTPSConnection, "request", side_effect=fault), \
                    patch.object(model.os, "environ", {"OPENAI_API_KEY": "fixture"}):
                with self.assertRaises(model.TransportStop):
                    model.provider(model.LUNA, {})

    def test_close_exhausted_trial(self):
        import qa1_run as run

        for repeats in (1, 2):
            order = run.schedule()[:2]
            with TemporaryDirectory() as tmp, patch.object(run, "schedule", return_value=order):
                folder = Path(tmp) / "run"
                plan = run.plan(folder, "offline")

                def resume(last):
                    start = folder / (last["id"][7:] + ".json")
                    run.save(start, dict(action="resume", previous=last["id"], reference="test",
                                         date_utc=run.now()[:10], prices_checked=False, reserved_nusd=0,
                                         plan=plan["id"]))
                    return run.execute(folder, start, resume=True)

                def fault(client, question, name, wallet, paid, record, *args):
                    for _ in range(8 if repeats == 1 else 1):
                        record(dict(scripted="{}"))
                    raise run.model.TransportStop("fixture")

                with patch.object(run, "play", side_effect=fault):
                    receipt = run.execute(folder)
                    if repeats == 2:
                        receipt = resume(receipt)
                result = resume(receipt)
                self.assertEqual(result["completed"], 1)
                self.assertEqual([a["index"] for a in result["attempts"]], [1])
                report = run.score(folder)
                self.assertEqual(report["missing"], [order[0]])
                self.assertEqual(report["cases"][-1]["trial"], order[1])

    def test_surrogate_and_replacement(self):
        import qa1_run as run
        import qa1_mcp as mcp

        target = mcp.fixture_target("small")
        client = mcp.Client(mcp.MODERN, "compute", target, mcp.ScriptedServer(), lambda _: None)
        client.connect()
        self.assertIn("refused", run.dispatch(client, dict(name=mcp.COMPUTE, arguments=dict(
            evidence_id=client.evidence, mode="run", artifact_hash=target["artifact_hash"],
            program="\ud800"))))
        with TemporaryDirectory() as tmp:
            with (Path(tmp) / "trace").open("xb") as stream:
                run.Events(stream)(dict(final="\ud800"))
        client = mcp.Client(mcp.MODERN, "paging", target, mcp.ScriptedServer(arm="paging"), lambda _: None)
        with patch.object(run.model, "MAX_INPUT", 12000):
            result = run.play(client, {"ask": "Read."}, run.model.HAIKU, None, False, lambda _: None)
        self.assertEqual(result["replacements"], 1)
        self.assertTrue(result["input_limited"])


class ShortReplyTests(unittest.TestCase):
    def test_clean_eof_before_announced_length(self):
        import qa1_mcp as mcp
        import qa1_model as model

        for module, cls, call in (
                (model, "HTTPSConnection", lambda: model.provider(model.LUNA, {})),
                (mcp, "HTTPConnection", lambda: mcp.local_request(
                    "http://127.0.0.1:1", "fixture", "POST", "/", {}, b""))):
            with self.subTest(cls=cls), patch.object(module, cls) as connection, \
                    patch.object(model.os, "environ", {"OPENAI_API_KEY": "fixture"}):
                response = connection.return_value.getresponse.return_value
                response.status, response.length = 200, 4
                response.read.return_value = b"{}"
                with self.assertRaises(mcp.TransportStop):
                    call()

    def test_unreachable_candidate(self):
        import qa1_mcp as mcp
        from qa1_benchmark import main

        for command, target, extra in (
                ("cm-qualify", "qa1_mcp.qualify", []),
                ("cm-seed", "qa1_run.seed", ["--tenant", "test", "--revision", "0",
                                              "--server", "a", "--worker", "b"])):
            with self.subTest(command=command), patch(target, side_effect=mcp.TransportStop("fixture")), \
                    patch("sys.stderr") as error:
                self.assertEqual(main([command, "unused", *extra]), 3)
                self.assertIn("interrupted", str(error.write.call_args_list))
