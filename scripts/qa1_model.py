# SPDX-License-Identifier: Apache-2.0
"""CM7 standard-tier text requests and integer accounting in billionths of USD."""

from http.client import HTTPException, HTTPSConnection
import os
import re
import time

from frozen_eval import require
from qa1_benchmark import strict_json
from qa1_mcp import TransportStop, compact

HAIKU, LUNA = MODELS = ("claude-haiku-5-5", "gpt-6-luna")
CALLS, INPUT, OUTPUT = 8, 196608, 2048
MAX_INPUT = 65536
WRITE = {HAIKU: 200, LUNA: 250}
LIMIT = 25_000_000_000


def ceiling(model):
    return INPUT * WRITE[model] + CALLS * OUTPUT * 500


def tokens(mapping, field):
    value = mapping.get(field)
    require(type(value) is int and value >= 0, "unknown usage")
    return value


def bill(model, usage):
    require(model in MODELS and isinstance(usage, dict), "unknown provider or usage")
    normal = tokens(usage, "input_tokens")
    output = tokens(usage, "output_tokens")
    if model == HAIKU:
        cached = tokens(usage, "cache_read_input_tokens")
        writes = tokens(usage, "cache_creation_input_tokens")
        detail = usage.get("cache_creation")
        long = tokens(detail, "ephemeral_1h_input_tokens") if detail else 0
        short = tokens(detail, "ephemeral_5m_input_tokens") if detail else 0
    else:
        detail = usage.get("input_tokens_details")
        require(isinstance(detail, dict), "missing cache read/write counts")
        cached = tokens(detail, "cached_tokens")
        writes = tokens(detail, "cache_write_tokens")
        normal -= cached + writes
        split = detail.get("cache_write_tokens_details")
        # This client requests no extended lifetime. The default is 30 minutes.
        long = tokens(split, "ttl_12h_tokens") if split else 0
        short = tokens(split, "ttl_30m_tokens") if split else writes
    total = normal + cached + writes
    require(normal >= 0 and short + long == writes and total <= MAX_INPUT and output <= OUTPUT,
            "usage outside reservation")
    return total, output, normal * 100 + cached * 10 + short * 125 + long * WRITE[model] + output * 500


def request(model, prompt):
    if model == HAIKU:
        return dict(model=model, max_tokens=OUTPUT, service_tier="standard_only", thinking={"type": "disabled"},
                    messages=[dict(role="user", content=prompt)])
    require(model == LUNA, "unexpected model")
    return dict(model=model, max_output_tokens=OUTPUT, service_tier="default",
                reasoning={"effort": "none"}, store=False, input=prompt)


def provider(model, body, *, native=False):
    """One direct request. Only the native batch retains a screened schema rejection."""
    headers = {"Content-Type": "application/json"}
    if model == HAIKU:
        host, path = "api.anthropic.com", "/v1/messages"
        headers.update({"x-api-key": os.environ["ANTHROPIC_API_KEY"], "anthropic-version": "2023-06-01"})
    else:
        host, path = "api.openai.com", "/v1/responses"
        headers["Authorization"] = "Bearer " + os.environ["OPENAI_API_KEY"]
    conn = HTTPSConnection(host, timeout=120)
    try:
        conn.request("POST", path, compact(body).encode(), headers)
        response = conn.getresponse()
        if native:
            data = response.read(2**20 + 1)
            require(len(data) <= 2**20, "oversize native reply")
            if response.length:
                raise TransportStop("incomplete HTTP body")
            text = data.decode()
            key = headers.get("x-api-key") or headers["Authorization"].removeprefix("Bearer ")
            require(key and key not in text, "credential in provider reply")
            try:
                reply = strict_json(text)
            except ValueError:
                require(response.status != 200, "invalid provider reply")
                reply = {"message": text}
            require(key not in compact(reply), "credential in provider reply")
            if response.status not in (200, 400):
                error = reply.get("error", {}) if isinstance(reply, dict) else {}
                reply = {k: error[k] for k in ("type", "code") if isinstance(error, dict) and k in error}
            return response.status, reply
        if response.status in (429, 500, 502, 503, 504, 529):
            raise TransportStop(f"provider HTTP {response.status}")
        require(response.status == 200, f"provider HTTP {response.status}, stop and review")
        data = response.read(2**20 + 1)
        require(len(data) <= 2**20, "oversize provider reply")
        if response.length:
            raise TransportStop("incomplete HTTP body")
        return strict_json(data.decode())
    except (OSError, HTTPException) as error:
        raise TransportStop(type(error).__name__) from None
    finally:
        conn.close()


def output_text(model, data):
    require(data["model"] == model or (model == LUNA and
            re.fullmatch(r"gpt-6-luna-\d{4}-\d{2}-\d{2}", data["model"])), "model changed")
    if model == HAIKU:
        require(data["stop_reason"] in ("end_turn", "max_tokens") and
                data["usage"].get("service_tier", "standard")
                == "standard", "provider stopped or changed tier")
        if data["stop_reason"] == "max_tokens":
            return ""
        blocks = [b for b in data["content"] if b["type"] not in ("thinking", "redacted_thinking")]
        require(all(b["type"] == "text" for b in blocks), "unexpected response block")
    else:
        if (data["status"] == "incomplete" and data["incomplete_details"]["reason"] == "max_output_tokens"
                and data["service_tier"] == "default"):
            return ""
        require(data["status"] == "completed" and data["service_tier"] == "default",
                "provider stopped or changed tier")
        require(all(item["type"] in ("message", "reasoning") for item in data["output"]),
                "unexpected tool")
        blocks = [b for item in data["output"] if item["type"] == "message" for b in item["content"]]
        require(all(b["type"] == "output_text" for b in blocks), "provider refusal or unexpected block")
    text = "".join(b["text"] for b in blocks)
    return text


def allowance(body):
    # Count every UTF-8 byte as a token and leave room for API framing.
    return len(compact(body).encode()) + 4096


class Wallet:
    def __init__(self, limit, record):
        require(type(limit) is int and 0 <= limit <= LIMIT, "invalid reservation")
        self.limit, self.record = limit, record
        self.spent = 0
        self.pending = False

    def call(self, model, prompt, post, remaining=INPUT):
        body = request(model, prompt)
        bound = allowance(body)
        require(not self.pending and bound <= min(remaining, MAX_INPUT), "request not permitted")
        reserve = bound * WRITE[model] + OUTPUT * 500
        require(self.spent + reserve <= self.limit, "reservation exhausted")
        self.pending = True
        self.spent += reserve
        self.record(dict(request_body=body, reserved_nusd=reserve, input_bound=bound))
        started = time.monotonic()
        data = post(model, body)
        self.record(dict(response=data, elapsed_ms=round((time.monotonic() - started) * 1000)))
        counts = bill(model, data["usage"])
        require(counts[0] <= bound and counts[2] <= reserve, "charge exceeds bound")
        self.record(dict(input_tokens=counts[0], output_tokens=counts[1], cost_nusd=counts[2]))
        self.spent -= reserve - counts[2]
        self.pending = False
        return output_text(model, data), counts
