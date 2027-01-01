# SPDX-License-Identifier: Apache-2.0
"""A separately authorized native-tool check. No retry and no contribution to D31."""

from copy import deepcopy
from hashlib import sha256
import os
from pathlib import Path
import re
import time

from frozen_eval import digest, require, seal, source_identity
from qa1_benchmark import strict_json
import qa1_mcp as mcp
import qa1_model as model
import qa1_run as run
from qa1_tables import identity

COUNT = 3
SHARES = {n: COUNT * (model.MAX_INPUT * model.WRITE[n] + model.OUTPUT * 500)
          for n in model.MODELS}
LIMIT = sum(SHARES.values())
QUESTION = ("Use the compute_evidence tool to count the rows with the state queued or ready "
            "for each dome in the sealed table {}. Answer in one short sentence.")


def schema_ok(schema):
    return (isinstance(schema, dict) and schema.get("type") == "object"
            and not {"oneOf", "anyOf", "allOf", "enum", "not", "if", "const"}.intersection(schema))


def first(name, tools, evidence):
    require(sorted(t["name"] for t in tools) == [mcp.COMPUTE, mcp.READ]
            and all(schema_ok(t["inputSchema"]) for t in tools), "unexpected evidence schemas")
    prompt = QUESTION.format(evidence)
    body = model.request(name, prompt)
    if name == model.HAIKU:
        body.update(tool_choice=dict(type="auto", disable_parallel_tool_use=True),
                    tools=[dict(name=t["name"], description=t["description"],
                                input_schema=t["inputSchema"]) for t in tools])
    else:
        body.update(input=[dict(role="user", content=prompt)], tool_choice="auto",
                    parallel_tool_calls=False,
                    tools=[dict(type="function", name=t["name"], description=t["description"],
                                parameters=t["inputSchema"], strict=False) for t in tools])
    require(model.allowance(body) <= model.MAX_INPUT, "native tools exceed the input bound")
    return body


class PolicyStop(ValueError):
    """Stop both conversations immediately."""


class UnusableCall(ValueError):
    """The provider accepted the tools but the reply cannot be dispatched."""


def check_policy(name, reply):
    if name == model.HAIKU:
        refused = reply.get("stop_reason") == "refusal"
    else:
        refused = (reply.get("incomplete_details") or {}).get("reason") == "content_filter" or any(
            b.get("type") == "refusal" for i in reply["output"] for b in (i.get("content") or []))
    if refused:
        raise PolicyStop("provider policy stop")


def parse(name, reply):
    """Accept at most one native client call. Never recover arguments from prose."""
    if name == model.HAIKU:
        items = reply["content"]
        reason = reply["stop_reason"]
        require(reply["model"] == name and reply["usage"].get("service_tier", "standard") == "standard"
                and reason in ("end_turn", "tool_use", "max_tokens"), "incomplete response")
        require(all(b["type"] in ("text", "thinking", "redacted_thinking", "tool_use") for b in items),
                "unexpected block")
        if reason == "max_tokens":
            raise UnusableCall("output_limit")
        calls = [b for b in items if b["type"] == "tool_use"]
        require(bool(calls) == (reason == "tool_use"), "inconsistent stop")
    else:
        items = reply["output"]
        require(re.fullmatch(r"gpt-6-luna(?:-\d{4}-\d{2}-\d{2})?", reply["model"])
                and reply["service_tier"] == "default"
                and all(i["type"] in ("message", "reasoning", "function_call") for i in items)
                and all(b["type"] == "output_text" for i in items if i["type"] == "message"
                        for b in (i.get("content") or [])), "unexpected response")
        if (reply["status"] == "incomplete"
                and reply["incomplete_details"]["reason"] == "max_output_tokens"):
            raise UnusableCall("output_limit")
        require(reply["status"] == "completed", "incomplete response")
        calls = [i for i in items if i["type"] == "function_call"]
    if not calls:
        require(model.output_text(name, reply).strip(), "missing answer")
        return None
    if len(calls) > 1:
        raise UnusableCall("parallel_calls")
    call = calls[0]
    if name == model.HAIKU:
        call_id, args = call["id"], call["input"]
    else:
        call_id = call["call_id"]
        try:
            args = strict_json(call["arguments"])
        except (ValueError, TypeError) as exc:
            raise UnusableCall("invalid_arguments") from exc
    require(isinstance(call_id, str) and call_id, "invalid call ID")
    if not isinstance(args, dict):
        raise UnusableCall("invalid_arguments")
    return call_id, call["name"], args


def extend(name, body, reply, call_id, envelope):
    text = envelope["content"][0]["text"]
    if name == model.HAIKU:
        body["messages"].extend([dict(role="assistant", content=reply["content"]),
                                 dict(role="user", content=[dict(type="tool_result", tool_use_id=call_id,
                                                               content=text, is_error=envelope["isError"])])])
    else:
        body["input"].extend(reply["output"])
        body["input"].append(dict(type="function_call_output", call_id=call_id, output=text))


def connection(revision, target, record):
    client = mcp.Client(revision, "compute", target, mcp.loopback("compute"), record)
    client.connect()
    return client


def config(candidate, evidence, listings):
    fields = run.config("paid", candidate)
    require(re.fullmatch(r"ev-[a-z0-9-]+", evidence), "invalid example ID")
    target = dict(evidence_id=evidence, rows=4, worker=candidate["worker"], **identity(mcp.EXAMPLE))
    tools = listings[mcp.MODERN]["tools"]
    requests = {n: first(n, tools, evidence) for n in model.MODELS}
    for revision in mcp.REVISIONS:
        require("nextCursor" not in listings[revision] and
                all(first(n, listings[revision]["tools"], evidence) == requests[n] for n in model.MODELS),
                "tool lists differ")
    sources = dict(fields["sources"], native=source_identity(Path(__file__)))
    return dict(mode="paid", candidate=candidate, target=target, listings=listings, requests=requests,
                shares=SHARES, maximum_nusd=LIMIT, sources=sources, order=list(model.MODELS))


def plan(folder, candidate_file):
    folder = mcp.outside(folder)
    candidate = run.checked(mcp.outside(candidate_file), "candidate")
    evidence = os.environ["CM5_EVIDENCE_ID"]
    target = dict(evidence_id=evidence, rows=4, **identity(mcp.EXAMPLE))
    records, listings = [], {}
    for revision in mcp.REVISIONS:
        client = connection(revision, target, records.append)
        listings[revision] = client.listing
        client.start()  # Check the example's bytes and row count locally before freezing.
    frozen = seal("cm_native_plan", created=run.now(), **config(candidate, evidence, listings))
    folder.mkdir(parents=True)
    run.save(folder / "preflight.json", records)
    run.save(folder / "plan.json", frozen)
    return dict(plan=frozen["id"], maximum_nusd=LIMIT)

def read_plan(folder):
    frozen = run.checked(folder / "plan.json", "cm_native_plan")
    fields = config(frozen["candidate"], frozen["target"]["evidence_id"], frozen["listings"])
    require(frozen == seal("cm_native_plan", created=frozen["created"], **fields), "native plan drift")
    return frozen


def conversation(name, frozen, record, account):
    client = connection(mcp.MODERN, frozen["target"], record)
    require(client.listing == frozen["listings"][mcp.MODERN], "tool list drift")
    body = deepcopy(frozen["requests"][name])
    seen = set()
    for turn in range(COUNT):
        bound = model.allowance(body)
        reserve = model.MAX_INPUT * model.WRITE[name] + model.OUTPUT * 500
        require(bound <= model.MAX_INPUT and account["cost_nusd"] + reserve <= SHARES[name],
                "native budget exceeded")
        record(dict(request_body=body, reserved_nusd=reserve, input_bound=bound, at=run.now()))
        account["cost_nusd"] += reserve
        started = time.monotonic()
        status, reply = model.provider(name, body, native=True)
        record(dict(status=status, response=reply, elapsed_ms=round((time.monotonic() - started) * 1000)))
        if status != 200:
            if re.search(r"policy|content.filter|safety|moderation", mcp.compact(reply), re.I):
                raise PolicyStop("provider policy stop")
            return "refused" if status == 400 else "unknown"
        check_policy(name, reply)
        tokens, output, charge = model.bill(name, reply["usage"])
        require(tokens <= bound and charge <= reserve, "usage outside native reservation")
        record(dict(input_tokens=tokens, output_tokens=output, cost_nusd=charge))
        account["cost_nusd"] -= reserve - charge
        try:
            call = parse(name, reply)
        except UnusableCall as exc:
            account["unusable"] = str(exc)
            return "accepted"
        if call is None:
            account["answer"] = True
            return "accepted"
        call_id, tool, args = call
        if turn == COUNT - 1:
            account["extra_call"] = True
            return "accepted"
        mode = ("describe", "run")[turn]
        if (tool != mcp.COMPUTE or call_id in seen or args.get("mode") != mode
                or args.get("evidence_id") != client.evidence
                or (turn and args.get("artifact_hash") != client.target["artifact_hash"])):
            account["unexpected_call"] = True
            return "accepted"
        seen.add(call_id)
        envelope = client.rpc("tools/call", name=tool, arguments=args)
        data = envelope["structuredContent"]
        require(strict_json(envelope["content"][0]["text"]) == data, "inconsistent MCP reply")
        account["calls"].append(dict(mode=mode, error=envelope["isError"]))
        if not envelope["isError"]:
            require(data["artifact_hash"] == client.target["artifact_hash"] and data["rows"] == 4
                    and data["evidence_id"] == client.evidence and data["mode"] == mode,
                    "wrong example")
            if mode == "run":
                require(data["derived"] is True and data["worker"] == client.target["worker"]
                        and data["program_sha256"] == "sha256:" + sha256(args["program"].encode()).hexdigest()
                        and digest(data["result"]) == data["result_sha256"], "wrong worker or result")
        extend(name, body, reply, call_id, envelope)


def execute(folder, start):
    folder = mcp.outside(folder)
    frozen = read_plan(folder)
    auth = run.authorization(frozen, start, None)
    run.save(folder / "started.json", dict(plan=frozen["id"], at=run.now(), authority=auth))
    results = {}
    with (folder / "native.jsonl").open("xb") as stream:
        record = run.Events(stream)
        for name in model.MODELS:
            outcome = dict(status="unknown", cost_nusd=0, calls=[], answer=False)
            results[name] = outcome
            record(dict(provider=name))
            try:
                outcome["status"] = conversation(name, frozen, record, outcome)
            except PolicyStop:
                outcome["status"] = "policy_stop"
            except (OSError, ValueError, KeyError, TypeError, IndexError, mcp.TransportStop) as e:
                outcome["error"] = type(e).__name__
            record(dict(outcome=outcome))
            if outcome["status"] not in ("accepted", "refused"):
                break
    report = seal("cm_native_report", plan=frozen["id"], results=results,
                  trace="sha256:" + record.hash.hexdigest(),
                  spent_nusd=sum(v["cost_nusd"] for v in results.values()))
    run.save(folder / "report.json", report)
    return report


def accepted(folder, candidate):
    require(folder is not None, "native tool report required")
    folder = mcp.outside(folder)
    frozen = read_plan(folder)
    report = run.checked(folder / "report.json", "cm_native_report")
    require(frozen["candidate"] == candidate and report["plan"] == frozen["id"]
            and report["trace"] == "sha256:" + sha256((folder / "native.jsonl").read_bytes()).hexdigest()
            and all(report["results"].get(n, {}).get("status") == "accepted" for n in model.MODELS),
            "native tools not accepted for this candidate")
    return report["id"]
