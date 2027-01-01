# SPDX-License-Identifier: Apache-2.0
"""The native tool batch uses scripted replies only in these tests."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import qa1_mcp as mcp
import qa1_model as model
import qa1_run as run
import qa1_native as native

TOOLS = [dict(name=name, description=name, inputSchema={"type": "object"})
         for name in (mcp.COMPUTE, mcp.READ)]


class NativeTests(unittest.TestCase):
    def test_exact_limits_and_real_schema(self):
        self.assertEqual(native.LIMIT, 94_617_600)
        self.assertEqual(native.LIMIT + run.COST, 18_130_124_800)
        for name in model.MODELS:
            body = native.first(name, TOOLS, "ev-example")
            field = "input_schema" if name == model.HAIKU else "parameters"
            self.assertEqual([t[field] for t in body["tools"]], [t["inputSchema"] for t in TOOLS])
            self.assertEqual([t["name"] for t in body["tools"]], [mcp.COMPUTE, mcp.READ])
            self.assertNotIn("east", mcp.compact(body))
            self.assertNotIn("west", mcp.compact(body))
            with self.assertRaises(ValueError):
                native.first(name, [dict(TOOLS[0], inputSchema={"oneOf": []}), TOOLS[1]], "ev-example")

    def test_original_call_ids_and_inputs(self):
        args = dict(mode="describe", evidence_id="ev-example")
        for name in model.MODELS:
            body = native.first(name, TOOLS, "ev-example")
            reply = self.response(name, args)
            call = native.parse(name, reply)
            self.assertEqual(call, ("one", mcp.COMPUTE, args))
            native.extend(name, body, reply, "one", dict(content=[dict(text="{}")], isError=False))
            if name == model.HAIKU:
                self.assertEqual(body["messages"][-1]["content"][0]["tool_use_id"], "one")
            else:
                self.assertEqual(body["input"][-1]["call_id"], "one")
            reply["content" if name == model.HAIKU else "output"] *= 2
            with self.assertRaises(ValueError):
                native.parse(name, reply)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.folder = self.root / "batch"
        self.start = self.root / "authority.json"
        self.assertNotIn("answer", native.QUESTION.split("Answer")[0])
        self.usage = dict(input_tokens=100, output_tokens=20, cache_read_input_tokens=0,
                          cache_creation_input_tokens=0, input_tokens_details=dict(
                              cached_tokens=0, cache_write_tokens=0))
        self.example = dict(evidence_id="ev-example", rows=4, **native.identity(mcp.EXAMPLE))
        self.candidate = run.seal("candidate", revision="a"*40, server="sha256:"+"1"*64,
                                  worker="sha256:"+"0"*64,
                                  evidence={k:"ev-"+k for k in run.SIZES})
        run.save(self.root / "candidate.json", self.candidate)
        self.calls = []
        self.sent = []
        self.problem = False
        self.changed = False
        self.script = {}
        for context in (patch.dict(native.os.environ, CM5_EVIDENCE_ID="ev-example"),
                        patch("socket.socket.connect", side_effect=AssertionError),
                        patch.object(mcp, "loopback", return_value=self.server),
                        patch.object(model, "provider", self.provider)):
            context.start()
            self.addCleanup(context.stop)

    def freeze(self):
        plan = native.plan(self.folder, self.root / "candidate.json")
        self.auth = dict(plan=plan["plan"], previous=None, action="start",
                         reserved_nusd=native.LIMIT, date_utc=run.now()[:10],
                         reference="local-only", prices_checked=True)
        run.save(self.start, self.auth)
        self.calls.clear()

    def server(self, headers, req):
        if req["method"] != "tools/call":
            status, reply = mcp.ScriptedServer(arm="compute")(headers, req)
            if req["method"] == "tools/list" and self.changed:
                reply["result"]["tools"][0]["description"] += " changed"
            return status, reply
        args = req["params"]["arguments"]
        self.calls.append(args)
        value = dict(self.example, profile="codemode-v1", coverage={"truncated":False},
                     mode=args["mode"], computable=True)
        kind = "projection"
        if args["mode"] == "run":
            kind = "derived"
            value.update(derived=True, result=4, result_sha256=run.digest(4),
                         worker=self.candidate["worker"], program_sha256="sha256:" +
                         native.sha256(args["program"].encode()).hexdigest())
        if self.problem:
            kind, value = "problem", dict(type="urn:test/overloaded")
        result = dict(structuredContent=value, isError=self.problem, _meta={mcp.KIND:kind},
                      content=[dict(type="text", text=json.dumps(value, indent=2))])
        return 200, dict(jsonrpc="2.0", id=req["id"], result=result)

    def provider(self, name, body, *, native):
        self.assertTrue(native)
        index = sum(b["model"] == name for b in self.sent)
        self.sent.append(json.loads(json.dumps(body)))
        step = self.script.get((name, index), ("describe", "run", "answer")[index])
        if isinstance(step, Exception):
            raise step
        if isinstance(step, tuple):
            return step
        if step == "answer":
            if name == model.HAIKU:
                return 200, dict(model=name, content=[dict(type="text", text="Answer")],
                                 stop_reason="end_turn", usage=self.usage)
            return 200, dict(model=name, service_tier="default", status="completed", usage=self.usage,
                             output=[dict(type="message", content=[dict(type="output_text", text="Answer")])])
        args = dict(mode=step, evidence_id="ev-example")
        if step == "run":
            args.update(artifact_hash=self.example["artifact_hash"], program="(rows) => rows.length")
        reply = self.response(name, args)
        reply["usage"] = self.usage
        if name == model.LUNA:
            reply["output"][0]["call_id"] = str(index)
            reply["output"].insert(0, dict(type="reasoning", summary=[]))
        else:
            reply["content"][0]["id"] = str(index)
            reply["content"].insert(0, dict(type="thinking", thinking="stand-in"))
        return 200, reply

    def test_both_complete(self):
        self.freeze()
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["spent_nusd"], 6 * 20000)
        self.assertEqual(len(self.sent), 6)
        self.assertEqual(len(self.calls), 4)
        for offset, name in enumerate(model.MODELS):
            first, second, third = self.sent[3*offset:3*offset+3]
            self.assertEqual(first["tools"], second["tools"])
            self.assertEqual(first["tools"], third["tools"])
            self.assertTrue(report["results"][name]["answer"])
            self.assertEqual([x["mode"] for x in report["results"][name]["calls"]], ["describe", "run"])
            if name == model.HAIKU:
                self.assertEqual(first["tool_choice"], dict(type="auto", disable_parallel_tool_use=True))
                self.assertEqual(len(third["messages"]), 5)
                self.assertEqual(third["messages"][1]["content"][0]["type"], "thinking")
            else:
                self.assertFalse(first["parallel_tool_calls"])
                self.assertFalse(first["tools"][0]["strict"])
                self.assertEqual([i["type"] for i in third["input"][1:]],
                                 ["reasoning", "function_call", "function_call_output"] * 2)
        native.accepted(self.folder, self.candidate)
        with self.assertRaises(ValueError):
            native.accepted(self.folder, dict(self.candidate, revision="b"*40))
        with self.assertRaises(FileExistsError):
            native.execute(self.folder, self.start)
        with (self.folder / "native.jsonl").open("ab") as stream:
            stream.write(b" ")
        with self.assertRaises(ValueError):
            native.accepted(self.folder, self.candidate)

    def test_unusable_calls_are_billed_without_dispatch(self):
        self.freeze()
        haiku = self.response(model.HAIKU, {})
        haiku["content"] *= 2
        luna = self.response(model.LUNA, {})
        luna["output"].insert(0, dict(type="reasoning", content=None))
        luna["output"][1]["arguments"] = "{"
        for name, reply in zip(model.MODELS, (haiku, luna)):
            self.script[name, 0] = (200, dict(reply, usage=self.usage))
        report = native.execute(self.folder, self.start)
        self.assertEqual(len(self.sent), 2)
        self.assertFalse(self.calls)
        for name, kind in zip(model.MODELS, ("parallel_calls", "invalid_arguments")):
            result = report["results"][name]
            self.assertEqual(result["status"], "accepted")
            self.assertEqual(result["unusable"], kind)
            self.assertEqual(result["cost_nusd"], 20000)

    def test_cut_off_replies_do_not_stop_the_other_provider(self):
        self.freeze()
        self.script[model.HAIKU, 0] = (200, dict(self.response(model.HAIKU, {}),
                                                stop_reason="max_tokens", usage=self.usage))
        self.script[model.LUNA, 0] = (200, dict(self.response(model.LUNA, {}), status="incomplete",
            incomplete_details=dict(reason="max_output_tokens"), usage=self.usage))
        report = native.execute(self.folder, self.start)
        self.assertFalse(self.calls)
        self.assertEqual(report["spent_nusd"], 40000)
        for name in model.MODELS:
            self.assertEqual(report["results"][name]["unusable"], "output_limit")
            self.assertEqual(report["results"][name]["status"], "accepted")

    def test_unknown_block_stays_unknown_even_at_output_limit(self):
        self.freeze()
        self.script[model.HAIKU, 0] = (200, dict(model=model.HAIKU, usage=self.usage,
            stop_reason="max_tokens", content=[dict(type="unknown")]))
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["results"][model.HAIKU]["status"], "unknown")
        self.assertEqual(len(self.sent), 1)

    def test_no_call_and_third_call(self):
        self.freeze()
        self.script[model.HAIKU, 0] = "answer"
        self.script[model.LUNA, 2] = "run"
        report = native.execute(self.folder, self.start)
        self.assertEqual(len(self.sent), 4)
        self.assertEqual(len(self.calls), 2)
        self.assertTrue(report["results"][model.LUNA]["extra_call"])
        native.accepted(self.folder, self.candidate)

    def test_bad_start_and_drift(self):
        self.freeze()
        for key, value in (("date_utc", "wrong"), ("plan", "wrong"), ("reserved_nusd", run.COST),
                           ("prices_checked", False), ("action", "resume")):
            wrong = self.root / key
            run.save(wrong, dict(self.auth, **{key:value}))
            with self.assertRaises(ValueError):
                native.execute(self.folder, wrong)
        with self.assertRaises(ValueError):
            native.execute(self.folder, None)
        self.changed = True
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["results"][model.HAIKU]["status"], "unknown")
        self.assertFalse(self.sent)
        with self.assertRaises(ValueError):
            native.accepted(self.folder, self.candidate)

    def test_refusal_kept_no_retry(self):
        self.freeze()
        self.script[model.HAIKU, 1] = (400, dict(error=dict(message="invalid schema")))
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["results"][model.HAIKU]["status"], "refused")
        self.assertEqual(report["results"][model.LUNA]["status"], "accepted")
        self.assertEqual(len(self.sent), 5)
        self.assertIn("invalid schema", (self.folder / "native.jsonl").read_text())
        with self.assertRaises(ValueError):
            native.accepted(self.folder, self.candidate)

    def test_policy_stops_both(self):
        self.freeze()
        self.script[model.HAIKU, 0] = (200, dict(stop_reason="refusal"))
        report = native.execute(self.folder, self.start)
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(report["results"][model.HAIKU]["status"], "policy_stop")
        self.assertEqual(report["spent_nusd"], native.SHARES[model.HAIKU] // 3)

    def test_broken_body_does_not_retry(self):
        self.freeze()
        self.script[model.HAIKU, 0] = mcp.TransportStop("short body")
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["results"][model.HAIKU]["status"], "unknown")
        self.assertEqual(report["spent_nusd"], native.SHARES[model.HAIKU] // 3)
        with self.assertRaises(FileExistsError):
            native.execute(self.folder, self.start)


    def response(self, name, args):
        if name == model.HAIKU:
            call = dict(type="tool_use", id="one", name=mcp.COMPUTE, input=args)
            return dict(model=name, stop_reason="tool_use", content=[call], usage={})
        call = dict(type="function_call", call_id="one", name=mcp.COMPUTE, arguments=json.dumps(args))
        return dict(model=name, status="completed", service_tier="default", output=[call])

    def test_schema_shape_and_provider_drift(self):
        for k in ("oneOf", "anyOf", "allOf", "enum", "not", "if", "const"):
            self.assertFalse(native.schema_ok({"type": "object", k: []}))
        self.assertFalse(native.schema_ok({}))
        self.assertTrue(native.schema_ok(dict(type="object", properties={"x": {"oneOf":[]}})))
        self.freeze()
        frozen = native.read_plan(self.folder)
        frozen["listings"][mcp.LEGACY]["tools"][0]["description"] += " changed"
        with self.assertRaises(ValueError):
            native.config(self.candidate, "ev-example", frozen["listings"])
        with patch.object(native, "QUESTION", "other {}"):
            with self.assertRaisesRegex(ValueError, "drift"):
                native.execute(self.folder, self.start)
        self.assertFalse(self.sent)

    def test_error_envelope_is_returned_verbatim_once(self):
        self.freeze()
        self.problem = True
        for n in model.MODELS:
            self.script[n, 1] = "answer"
        report = native.execute(self.folder, self.start)
        self.assertEqual(len(self.calls), 2)
        self.assertEqual(len(self.sent), 4)
        text = json.dumps(dict(type="urn:test/overloaded"), indent=2)
        for name in model.MODELS:
            self.assertTrue(report["results"][name]["calls"][0]["error"])
        item = self.sent[1]["messages"][-1]["content"][0]
        self.assertEqual(item["content"], text)
        self.assertTrue(item["is_error"])
        self.assertEqual(self.sent[3]["input"][-1]["output"], text)

    def test_unexpected_call_is_not_dispatched(self):
        self.freeze()
        self.script[model.HAIKU, 0] = "run"
        self.script[model.LUNA, 0] = "other"
        native.execute(self.folder, self.start)
        self.assertEqual(len(self.sent), 2)
        self.assertFalse(self.calls)

    def test_luna_refusal(self):
        self.freeze()
        self.script[model.LUNA, 0] = (200, dict(output=[dict(type="message",
                                                            content=[dict(type="refusal")])]))
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["results"][model.LUNA]["status"], "policy_stop")
        with self.assertRaises(ValueError):
            native.accepted(self.folder, self.candidate)

    def test_unknown_usage_holds_full_reserve(self):
        self.freeze()
        self.usage.pop("input_tokens")
        report = native.execute(self.folder, self.start)
        self.assertEqual(report["spent_nusd"], native.SHARES[model.HAIKU] // 3)
        self.assertEqual(len(self.sent), 1)
        self.assertFalse(self.calls)

    def test_paid_comparison_needs_accepted_report(self):
        folder = self.root / "paid"
        plan = run.plan(folder, "paid", self.root / "candidate.json")
        run.save(self.start, dict(plan=plan["id"], previous=None, reference="unused",
                                  action="start", date_utc=run.now()[:10], prices_checked=True,
                                  reserved_nusd=run.COST))
        with self.assertRaisesRegex(ValueError, "native tool report"):
            run.execute(folder, self.start)
        self.assertFalse(self.sent)


class NativeTransportTests(unittest.TestCase):
    def test_no_redirect_or_retry_and_no_credentials_in_error(self):
        with patch.dict(native.os.environ, ANTHROPIC_API_KEY="fabricated-1",
                        OPENAI_API_KEY="fabricated-2"), patch.object(model, "HTTPSConnection") as http:
            answer = http.return_value.getresponse.return_value
            answer.length = 0
            for name, key in zip(model.MODELS, ("fabricated-1", "fabricated-2")):
                answer.status = 400
                answer.read.return_value = json.dumps(dict(error=dict(message=key))).encode()
                with self.assertRaisesRegex(ValueError, "credential"):
                    model.provider(name, {}, native=True)
                body = dict(error=dict(message="schema", code="bad", type="request"))
                answer.read.return_value = json.dumps(body).encode()
                self.assertEqual(model.provider(name, {}, native=True), (400, body))
                for status in (301, 401, 403, 429, 500, 529):
                    answer.status = status
                    self.assertEqual(model.provider(name, {}, native=True),
                                     (status, dict(type="request", code="bad")))
            self.assertEqual(http.return_value.request.call_count, 16)
