# SPDX-License-Identifier: Apache-2.0
"""Run the offline QA2 lexical baseline on the public benchmark."""

from __future__ import annotations

import argparse
from collections import Counter
from decimal import Context, Decimal, localcontext
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
from typing import NamedTuple, Protocol

from frozen_eval import digest, require, seal
import qa1_benchmark as qa1

BUNDLE = Path(__file__).resolve().parents[1] / "docs" / "benchmark"


class Hit(NamedTuple):
    score: Decimal
    path: str
    start: int
    text: str


def tokens(text):
    return [term.lower() for term in re.findall("[A-Za-z0-9]+", text)]


def collection(path, recipe):
    rules = [rule for prefix, rule in recipe["collections"].items() if path.startswith(prefix)]
    if len(rules) != 1:
        raise ValueError(f"expected one collection for {path}")
    return rules[0]


def rank(documents, question, caller, recipe):
    chunks = []
    df = Counter()
    size = recipe["chunk_chars"]
    for path, data in documents.items():
        rule = collection(path, recipe)
        if (caller["level"] < rule["level"]
                or not set(rule["compartments"]) <= set(caller["compartments"])):
            continue
        text = data.decode("utf-8")
        for start in range(0, len(text), size):
            chunk = text[start:start + size]
            counts = Counter(tokens(chunk))
            chunks.append((path, start, chunk, counts))
            df.update(counts.keys())

    with localcontext(Context(prec=recipe["precision"])):
        n = len(chunks)
        terms = sorted(set(tokens(question)) & df.keys())
        if not terms:
            return []
        k1, b = Decimal(recipe["k1"]), Decimal(recipe["b"])
        average = Decimal(sum(c.total() for _, _, _, c in chunks)) / n
        idf = {t: (Decimal(n + 1) / (df[t] + Decimal("0.5"))).ln() for t in terms}
        hits = []
        for path, start, text, counts in chunks:
            norm = k1 * (1 - b + b * counts.total() / average)
            score = sum(idf[t] * counts[t] * (k1 + 1) / (counts[t] + norm)
                        for t in terms if counts[t])
            if score:
                hits.append(Hit(score, path, start, text))
        hits.sort(key=lambda hit: (-hit.score, hit.path, hit.start))
        return hits[:recipe["top_k"]]


def retrieve(documents, question, caller, recipe):
    hits = []
    remaining = recipe["context_chars"]
    for hit in rank(documents, question, caller, recipe):
        text = hit.text[:remaining]
        hits.append({"source_path": hit.path, "text": text})
        remaining -= len(text)
        if not remaining:
            break
    return hits


def byte_id(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def source(path, key):
    # Refuse aliases before opening inputs, including the inventory QA1 reads.
    require(path.resolve() == path and path.stat().st_nlink == 1
            and not path.samefile(key), f"aliased input: {path.name}")
    return path


def validate_recipe(recipe):
    require(qa1._version_one(recipe), "invalid recipe version")
    fixed = {
        "representation": "utf8-markdown", "tokenizer": "ascii-alphanumeric-lower",
        "query_terms": "distinct-sorted", "ranker": "bm25-positive",
        "tie_order": ["source_path", "start"], "overlap_chars": 0,
    }
    sizes = {"chunk_chars", "top_k", "context_chars", "precision"}
    require(set(recipe) == set(fixed) | sizes | {"schema_version", "collections", "k1", "b"}
            and digest({k: recipe[k] for k in fixed}) == digest(fixed),
            "unsupported recipe")
    for key in sizes:
        require(type(recipe[key]) is int and recipe[key] > 0, f"invalid {key}")
    require(recipe["top_k"] <= qa1.MAX_ENTRIES and recipe["precision"] <= 100,
            "recipe limits exceeded")
    for field in ("k1", "b"):
        value = recipe[field]
        require(isinstance(value, str) and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value),
                f"invalid {field}")
    require(Decimal(recipe["k1"]) > 0 and Decimal(recipe["b"]) <= 1, "invalid BM25")
    # The collection policy is part of the benchmark and cannot be tuned.
    public = {"level": 0, "compartments": []}
    require(digest(recipe["collections"]) == digest({
        "manuals/": public, "tables/": public, "policy/public/": public,
        "policy/restricted/": {"level": 1, "compartments": ["maintenance-planning"]},
    }), "collection policy differs from the public benchmark")


def load_documents(root, inventory, key, recipe):
    documents = {}
    for path in qa1.plan_corpus(root, inventory, key):
        collection(path, recipe)
        documents[path] = source(root / path, key).read_bytes()
    return documents


def load_inputs(bundle):
    bundle = bundle.resolve()
    key = bundle / "answer-keys" / "answer-key.json"
    inventory = source(bundle / "inventory.json", key)
    recipe_path = source(bundle / "recipe.json", key)
    recipe = qa1._read_json(recipe_path)
    validate_recipe(recipe)
    questions = qa1._read_json(source(bundle / "questions.json", key))
    cases = list(qa1._indexed_rows(questions, "cases").values())
    for case in cases:
        caller = case.get("caller")
        require(set(case) == {"id", "ask", "caller"}
                and isinstance(case["ask"], str) and case["ask"].strip()
                and isinstance(caller, dict) and set(caller) == {"level", "compartments"}
                and type(caller["level"]) is int and caller["level"] >= 0
                and isinstance(caller["compartments"], list)
                and all(isinstance(c, str) and c.strip() for c in caller["compartments"]),
                f"invalid question or caller: {case['id']}")
    documents = load_documents(bundle / "corpus", inventory, key, recipe)
    inputs = {
        "corpus": digest({p: byte_id(data) for p, data in documents.items()}),
        "cases": cases, "collections": digest(recipe["collections"]),
    }
    return documents, recipe, byte_id(recipe_path.read_bytes()), inputs


class Responder(Protocol):
    def __call__(self, question: str, caller: dict, hits: list[dict]) -> dict: ...


def fixed_response(question, caller, hits):
    return {"text": "Offline fixture."}


def run_cases(documents, recipe, cases, responder: Responder | None):
    rows = [{"id": case["id"], "status": "unexecuted", "reason": "prior_interruption"}
            for case in cases]
    for row, case in zip(rows, cases):
        try:
            hits = retrieve(documents, case["ask"], case["caller"], recipe)
            turn = {"hits": hits}
            if responder is not None:
                turn["completion"] = responder(case["ask"], case["caller"], hits)
            row.update(status="completed", reason="saved_turn", turn=turn,
                       elapsed_ms=None, usage=None)
        except KeyboardInterrupt:
            row.update(status="interrupted", reason="keyboard_interrupt")
            break
        except Exception as exc:
            row.update(status="failed", reason=type(exc).__name__)
    return rows


def incomplete(cases, raw):
    rows = qa1._indexed_rows(raw, "rows")
    statuses = {c["id"]: rows.get(c["id"], {}).get("status", "unexecuted") for c in cases}
    return {
        "failed": [k for k, v in statuses.items() if v == "failed"],
        "unrun": [k for k, v in statuses.items() if v in ("unexecuted", "interrupted")],
    }


def save(path, data):
    encoded = (json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                          allow_nan=False) + "\n").encode()
    require(len(encoded) <= qa1.MAX_JSON_BYTES, "result too large")
    with path.open("xb") as stream:
        stream.write(encoded)


def run(bundle, output, fixed):
    documents, recipe, recipe_id, inputs = load_inputs(bundle)
    require(not output.resolve().is_relative_to(bundle.resolve()), "output inside benchmark")
    commit = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=BUNDLE.parents[1], text=True
    ).strip()
    mode = "fixed-v1" if fixed else "evidence"
    rows = run_cases(documents, recipe, inputs["cases"], fixed_response if fixed else None)
    raw = {"schema_version": 1, "run_id": digest([inputs, recipe_id, mode]), "rows": rows}
    record = seal(
        "qa2_run", arm="baseline", **inputs, recipe=recipe_id, commit=commit,
        runtime=f"{sys.implementation.name} {sys.version.split()[0]}",
        responder=mode, raw=digest(raw), **incomplete(inputs["cases"], raw),
    )
    output.mkdir(parents=True)
    save(output / "raw.json", raw)
    save(output / "record.json", record)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new results directory outside the benchmark")
    parser.add_argument("--bundle", type=Path, default=BUNDLE)
    parser.add_argument("--fixed", action="store_true", help="use the constant offline responder")
    args = parser.parse_args()
    try:
        run(args.bundle, args.output, args.fixed)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
