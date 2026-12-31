# SPDX-License-Identifier: Apache-2.0
"""Check the original JSON request bodies of one audit destination, one per line."""

import hashlib
import json
import re
import sys

ZERO = "0" * 64


def unique(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate member")
    return fields


def envelope(raw):
    doc = json.loads(raw, object_pairs_hook=unique)
    if "resourceLogs" in doc:
        resource, = doc["resourceLogs"]
        scope, = resource["scopeLogs"]
        attributes = unique([(a["key"], a["value"]) for a in scope["scope"]["attributes"]])
        number = int(attributes["audit.number"]["intValue"])
        previous = attributes["audit.previous"]["stringValue"]
        digest = attributes["audit.hash"]["stringValue"]
    else:
        number, previous, digest = doc["number"], doc["previous"], doc["hash"]
    if type(number) is not int or number < 1:
        raise ValueError("invalid batch number")
    return number, previous, digest


def check(stream):
    last, head = 0, ZERO
    for line, raw in enumerate(stream, 1):
        raw = raw.removesuffix(b"\n").removesuffix(b"\r")
        try:
            number, previous, digest = envelope(raw)
        except (ValueError, TypeError, KeyError, RecursionError):
            return f"invalid document at line {line}"
        if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
            return f"changed batch {number}"
        # Only the digest itself is replaced. Whitespace, field order and all
        # OTLP attributes remain covered, even if a JSON library would drop them.
        value = digest.encode()
        if raw.count(value) != 1 or hashlib.sha256(raw.replace(value, ZERO.encode())).hexdigest() != digest:
            return f"changed batch {number}"
        if number == last and digest == head:
            continue
        if number <= last:
            return f"batch {number} changed or out of order"
        if number > last + 1:
            return f"missing batch {last + 1} before batch {number}"
        if previous != head:
            return f"broken link before batch {number}"
        last, head = number, digest
    if not last:
        return "no batches"
    print(f"complete through batch {last}, head {head}")
    return None


if __name__ == "__main__":
    error = check(sys.stdin.buffer)
    if error:
        print(error)
        sys.exit(1)
