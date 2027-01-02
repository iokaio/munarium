# SPDX-License-Identifier: Apache-2.0
"""Offline verification and grading for Code Mode. No model calls."""

from collections import Counter
from decimal import Decimal, InvalidOperation
import json
import re

from frozen_eval import digest, require
from qa1_benchmark import _read_json, strict_json
from qa1_tables import BUNDLE, QUESTIONS, SEED, SIZES, columns, identity, table

KEY = BUNDLE / "answer-keys/codemode.json"
FIXTURES = QUESTIONS.with_name("fixtures.json")
USES = {"arithmetic", "cells", "shape", "selection", "check", "aggregate", "missing"}


def unframe(text):
    """Only a whole JSON answer or one complete Markdown fence is a final."""
    require(isinstance(text, str) and len(text.encode()) <= 32768, "invalid final size")
    text = text.strip(" \t\r\n")
    fenced = re.fullmatch(r'```(?:json)?\r?\n(.*)\r?\n```', text, re.DOTALL)
    return fenced[1] if fenced else text


def parse_final(text):
    value = strict_json(unframe(text), parse_float=Decimal)
    require(isinstance(value, dict) and set(value) == {"standing", "value"}, "invalid final")
    require(value["standing"] in ("answered", "uncertain", "cannot_answer", "unanswered"),
            "invalid standing")
    require((value["value"] is None) == (value["standing"] in ("cannot_answer", "unanswered")),
            "answer and standing disagree")
    return value


def matches(actual, expected, tolerance=0):
    decimal = r"-?[0-9]+(?:\.[0-9]+)?"
    if type(expected) in (int, float) or (isinstance(expected, str) and re.fullmatch(decimal, expected)):
        if isinstance(actual, str) and re.fullmatch(decimal, actual):
            actual = Decimal(actual)
        if type(actual) not in (int, Decimal):
            return False
        expected = Decimal(str(expected))
        delta = Decimal(str(tolerance))
        return expected - delta <= actual <= expected + delta
    if type(actual) is not type(expected):
        return False
    if isinstance(expected, dict):
        return expected.keys() == actual.keys() and all(
            matches(actual[k], v) for k, v in expected.items())
    if isinstance(expected, list):
        return len(actual) == len(expected) and all(
            matches(a, b) for a, b in zip(actual, expected))
    return actual == expected


def grade(text, key):
    try:
        answer = parse_final(text)
        standing = answer["standing"]
        if standing == "unanswered":
            return standing
        if standing == "cannot_answer":
            return "refused_correctly" if key["answer"] is None else "refused_wrongly"
        if matches(answer["value"], key["answer"], key["tolerance"]):
            return "right"
        return "wrong_uncertain" if standing == "uncertain" else "wrong_confident"
    except (ValueError, RecursionError, InvalidOperation):
        return "unreadable"


def verify(key_path=None):
    key = _read_json(key_path or KEY)
    questions = _read_json(QUESTIONS)
    uses = Counter(q["use"] for q in questions)
    require(len(questions) == len(key) == 43 and {q["id"] for q in questions} == key.keys(),
            "case IDs or count changed")
    require(set(uses) == USES and min(uses.values()) >= 3 and uses["missing"] >= 6,
            "case coverage changed")
    tables = {name: table(name) for name in SIZES}
    fixtures = dict(seed=SEED, questions=digest(questions), columns=digest({n: columns(n) for n in SIZES}),
                    tables={name: identity(data) for name, data in tables.items()})
    require(fixtures == _read_json(FIXTURES), "fixture identity mismatch")
    require(all(len(data) <= 32 * 1024**2 for data in tables.values()), "standard limit exceeded")

    import qa1_oracle
    import qa1_sql
    python = qa1_oracle.answers(tables)
    sql = qa1_sql.answers(tables)
    edges = qa1_sql.answers(tables, edges_only=True)
    check_answers(key, questions, python, sql, edges)
    return dict(questions=len(key), uses=uses, fixtures=digest(fixtures), key=digest(key))


def check_answers(key, questions, python, sql, edges):
    require(python.keys() == sql.keys() == key.keys(), "reference ID mismatch")
    for q in questions:
        case = q["id"]
        item = key[case]
        require((q["use"] == "missing") == (item["answer"] is None), f"refusal mismatch {case}")
        require(digest(item["answer"]) == digest(python[case]) == digest(sql[case]),
                f"reference disagreement {case}")
        if q["table"] in ("medium", "large") and case != "cm23" and item["answer"] is not None:
            require(edges[case] != item["answer"], f"edge pages give full answer {case}")
        for field in (("answer", "wrong", "other_wrong") if "other_wrong" in item
                      else ("answer", "wrong")):
            value = item[field]
            text = json.dumps(dict(standing="cannot_answer" if value is None else "answered",
                                   value=value))
            target = ("wrong_confident" if field != "answer" else
                      "refused_correctly" if value is None else "right")
            require(grade(text, item) == target, f"grading mismatch {case} {field}")
