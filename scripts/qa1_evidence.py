# SPDX-License-Identifier: Apache-2.0
"""Check the public QA1 corpus and grade citations in saved short answers offline."""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import sys

from frozen_eval import digest, require
import qa1_benchmark as qa1
import qa2_baseline as baseline


def words(text):
    return " ".join(text.split())


def corpus_files(root):
    # A folder mount includes unlisted files. Do not follow links or junctions.
    require(root.is_dir() and root.resolve() == root and not root.is_symlink(), "invalid corpus root")
    for path in root.iterdir():
        require(path.resolve() == path and not path.is_symlink(), "aliased corpus entry")
        if path.is_dir():
            yield from corpus_files(path)
        else:
            require(path.is_file() and path.stat().st_nlink == 1, "invalid corpus file")
            yield path


def check_key_markers(documents, cases, cm_questions):
    # Independent of the source hashes, which can change during fixture edits.
    require(isinstance(cm_questions, list) and cm_questions, "missing Code Mode questions")
    markers = qa1.EXPECT_FIELDS | {"wrong_answers", "source_sha256", "reviewed_cases_sha256",
                                    '"expect"', '"tolerance"', '"mistake"', '"answer"'}
    for case in [*cases, *cm_questions]:
        for field in ("ask", "id"):
            value = case.get(field) if isinstance(case, dict) else None
            require(isinstance(value, str) and value.strip(), "invalid benchmark question")
            markers.add(words(value).casefold())
    for path, data in documents.items():
        text = re.sub(r"\\[uU]([0-9a-fA-F]{4})", lambda m: chr(int(m[1], 16)), data.decode())
        folded = words(text.replace(r'\"', '"')).casefold()
        require(not any(marker in folded for marker in markers), f"key marker in {path}")


def load_bundle(bundle):
    bundle = bundle.resolve()
    keys = bundle / "answer-keys"
    corpus = bundle / "corpus"
    require(keys.resolve() == keys and keys.is_dir(), "invalid key directory")
    key_path = keys / "answer-key.json"
    support = qa1._read_json(keys / "citation-support.json")
    rules = qa1._indexed_rows(support, "cases")
    key = qa1._read_json(key_path)
    cases = qa1._indexed_rows(key, "cases")
    require(sha256(key_path.read_bytes()).hexdigest() == support.get("reviewed_cases_sha256"),
            "answer key differs from reviewed cases")
    paths = {p.relative_to(corpus).as_posix() for p in corpus_files(corpus)}
    approved = support.get("source_sha256")
    require(isinstance(approved, dict) and paths == approved.keys(), "unexpected corpus files")
    # Check the very bytes that will go to retrieve(), before running any queries.
    documents, recipe, recipe_id, inputs = baseline.load_inputs(bundle)
    require(documents.keys() == paths, "inventory differs from corpus")
    require({p: sha256(data).hexdigest() for p, data in documents.items()} == approved,
            "source differs from reviewed corpus")
    check_key_markers(documents, cases.values(), qa1._read_json(bundle / "codemode/questions.json"))
    source_hashes = set(approved.values())
    for path in keys.iterdir():
        require(path.resolve() == path and path.is_file() and path.stat().st_nlink == 1,
                "invalid key file")
        require(sha256(path.read_bytes()).hexdigest() not in source_hashes,
                "key content in corpus")
    questions = [{k: c[k] for k in ("id", "ask", "caller")} for c in cases.values()]
    require(digest(questions) == digest(inputs["cases"]), "question or caller mismatch")
    require(rules.keys() == {i for i, c in cases.items() if "exact_answers" in c["expect"]},
            "incomplete support key")
    for identifier, rule in rules.items():
        expect = cases[identifier]["expect"]
        path, = expect["cite_all"]
        source = words(documents[path].decode())
        for field in ("passages", "wrong_answers"):
            items = rule.get(field)
            require(isinstance(items, list) and items and
                    all(isinstance(x, str) and words(x) == x and x for x in items),
                    f"invalid {field} for {identifier}")
        require(all(p in source for p in rule["passages"]), f"missing passage for {identifier}")
        require(not set(rule["wrong_answers"]).intersection(expect["exact_answers"]),
                f"contradictory answers for {identifier}")
    return documents, recipe, recipe_id, inputs, key, rules


def check_hits(case, hits, documents, recipe):
    identifier = case["id"]
    require(isinstance(hits, list) and len(hits) <= qa1.MAX_ENTRIES, f"{identifier}: invalid hits")
    for hit in hits:
        require(isinstance(hit, dict), f"{identifier}: invalid hit")
        path, text = hit.get("source_path"), hit.get("text")
        require(isinstance(path, str) and path in documents, f"{identifier}: unknown hit source")
        policy = baseline.collection(path, recipe)
        caller = case["caller"]
        require(caller["level"] >= policy["level"] and
                set(policy["compartments"]) <= set(caller["compartments"]),
                f"{identifier}: {path}: hit outside caller scope")
        require(isinstance(text, str) and text.strip() and text in documents[path].decode(),
                f"{identifier}: {path}: hit is not a source excerpt")
        if "source_content_hash" in hit:
            require(hit["source_content_hash"] == sha256(documents[path]).hexdigest(),
                    f"{identifier}: {path}: source content hash mismatch")
    return len(hits)


def judge(score, turn, expect, rule):
    # The public key has one short answer per question. A path may name several hits.
    if score["status"] not in ("completed", "abstained") or score["hard_fail"]:
        return "not_judged", {}, "unavailable_turn"
    completion = turn.get("completion")
    answer = completion.get("text") if isinstance(completion, dict) else None
    if not isinstance(answer, str) or not answer.strip():
        return "not_judged", {}, "missing_answer"
    paths = qa1._validate_citations(turn)
    if answer.strip() in qa1.REFUSAL_FORMS:
        return "refusal", dict.fromkeys(paths or [], "not_judged"), "no_statement"
    if paths is None:
        return "not_judged", {}, "missing_references"
    verdicts = dict.fromkeys(paths, "not_judged")
    if rule is None or answer.strip() not in expect["exact_answers"] + rule["wrong_answers"]:
        return "not_judged", verdicts, "unlisted_answer"
    if answer.strip() in rule["wrong_answers"]:
        return "unsupported", dict.fromkeys(paths, "unsupported"), "listed_wrong_answer"
    source, = expect["cite_all"]
    excerpts = [words(h["text"]) for h in turn["hits"] if h["source_path"] == source]
    complete = all(any(p in text for text in excerpts) for p in rule["passages"])
    for path in verdicts:
        verdicts[path] = "supported" if path == source and complete else "unsupported"
    if "supported" in verdicts.values():
        return "supported", verdicts, "cited_passages_present"
    return "unsupported", verdicts, "no_supporting_citation"


def measure(verdicts):
    counts = Counter(verdicts)
    judged = counts["supported"] + counts["unsupported"]
    return {
        "supported": counts["supported"], "unsupported": counts["unsupported"],
        "not_judged": counts["not_judged"], "judged": judged,
        "total": judged + counts["not_judged"],
        "share": counts["supported"] / judged if judged else None,
    }


def evaluate(bundle, raw=None):
    documents, recipe, recipe_id, inputs, key, rules = load_bundle(bundle)
    search_hits = 0
    for case in inputs["cases"]:
        hits = baseline.retrieve(documents, case["ask"], case["caller"], recipe)
        require(hits, f"empty search for {case['id']}")
        search_hits += check_hits(case, hits, documents, recipe)
    isolation = {
        "sources": len(documents), "corpus": inputs["corpus"], "recipe": recipe_id,
        "queries": len(inputs["cases"]), "search_hits": search_hits, "saved_hits": None,
    }
    report = {"schema_version": 1, "exit_code": 0, "isolation": isolation,
              "answer_key": digest(key), "support_rules": digest(rules)}
    if raw is None:
        return report

    grade = qa1.grade_results(key, raw)
    rows = qa1._indexed_rows(raw, "rows")
    saved_hits = 0
    results = []
    for case, score in zip(key["cases"], grade["cases"], strict=True):
        identifier = case["id"]
        row = rows.get(identifier, {})
        turn = row.get("turn")
        if turn is None:
            turn = {}
        require(isinstance(turn, dict), f"{identifier}: invalid turn")
        saved_hits += check_hits(case, turn.get("hits", []), documents, recipe)
        verdict, citations, reason = judge(score, turn, case["expect"], rules.get(identifier))
        results.append({"id": identifier, "statement": verdict, "reason": reason,
                        "citations": citations})
    isolation["saved_hits"] = saved_hits
    accuracy = measure(v for r in results for v in r["citations"].values())
    statements = measure(r["statement"] for r in results)
    code = grade["exit_code"]
    if accuracy["unsupported"] or statements["unsupported"]:
        code = 1
    elif not code and (accuracy["not_judged"] or statements["not_judged"]):
        code = 3
    return dict(report, exit_code=code, qa1=grade, cases=results, raw=digest(raw),
                citation_accuracy=accuracy, supported_statements=statements)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, default=baseline.BUNDLE)
    parser.add_argument("--raw", type=Path, help="also grade saved QA1 results")
    args = parser.parse_args()
    try:
        raw = qa1._read_json(args.raw) if args.raw else None
        if args.raw:
            require(isinstance(raw, dict), "saved results must be an object")
        report = evaluate(args.bundle, raw)
    except (OSError, ValueError, RuntimeError, KeyError) as exc:
        parser.error(f"invalid benchmark input: {exc}")
    print(json.dumps(report, sort_keys=True))
    return report["exit_code"]


if __name__ == "__main__":
    sys.exit(main())
