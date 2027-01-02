# SPDX-License-Identifier: Apache-2.0
"""Offline tools for the public answer-quality benchmark."""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import sys
from time import monotonic

from frozen_eval import STATUSES, grader as lab_grader

KEY_NAME_MARKERS = (
    "answer_key",
    "answer-key",
    "answerkey",
    "ground_truth",
    "ground-truth",
    "groundtruth",
    "seeded_findings",
)
MAX_JSON_BYTES = 2 * 1024 * 1024
MAX_ENTRIES = 512
PROCESSING_SECONDS = 10
PORTABLE_SEGMENT = re.compile(r"^[a-z0-9][a-z0-9._-]*$")
RESERVED_STEMS = {
    "con", "prn", "aux", "nul",
    *(f"com{i}" for i in range(1, 10)),
    *(f"lpt{i}" for i in range(1, 10)),
}
NUMBER = re.compile(r"(?<![\w.])[-+]?(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.[0-9]+)?(?!\w|\.[0-9])")
EVIDENCE_FIELDS = {"cite_any", "cite_all", "must_not_cite"}
ANSWER_FIELDS = {"exact_answers", "insufficient"}
EXPECT_FIELDS = EVIDENCE_FIELDS | ANSWER_FIELDS
REFUSAL_FORMS = ("Insufficient evidence.", "Insufficient evidence")


def strict_json(text: str, **options) -> object:
    def unique(pairs):
        out = {}
        for key, value in pairs:
            if key in out:
                raise ValueError(f"duplicate JSON key: {key}")
            out[key] = value
        return out

    def reject_constant(value):
        raise ValueError(f"invalid JSON constant: {value}")

    return json.loads(text, object_pairs_hook=unique, parse_constant=reject_constant, **options)


def _read_json(path: Path) -> object:
    if not path.is_file():
        raise ValueError(f"input is not a regular file: {path}")
    try:
        with path.open("rb") as stream:
            raw = stream.read(MAX_JSON_BYTES + 1)
    except OSError as exc:
        raise ValueError(f"cannot read {path}: {exc.strerror or exc}") from exc
    if len(raw) > MAX_JSON_BYTES:
        raise ValueError(f"JSON input exceeds {MAX_JSON_BYTES} bytes: {path}")
    try:
        return strict_json(raw.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise ValueError(f"invalid JSON in {path}") from exc


def _version_one(value: object) -> bool:
    return (
        isinstance(value, dict)
        and type(value.get("schema_version")) is int
        and value["schema_version"] == 1
    )


def _paths_overlap(first: Path, second: Path) -> bool:
    return first == second or first.is_relative_to(second) or second.is_relative_to(first)


def _is_portable_path(value: object, *, allow_trailing_slash: bool = False) -> bool:
    if not isinstance(value, str) or not value or "\\" in value or ":" in value:
        return False
    body = value[:-1] if (allow_trailing_slash and value.endswith("/")) else value
    if not body or body.startswith("/") or body.endswith("/"):
        return False
    if PurePosixPath(body).is_absolute() or PureWindowsPath(body).is_absolute() or PureWindowsPath(body).drive:
        return False
    for segment in body.split("/"):
        if not PORTABLE_SEGMENT.fullmatch(segment) or segment.endswith("."):
            return False
        if segment.split(".", 1)[0] in RESERVED_STEMS:
            return False
    return True


def plan_corpus(corpus_dir: Path, inventory_path: Path, key_path: Path) -> list[str]:
    corpus_root = corpus_dir.resolve()
    if not corpus_root.is_dir():
        raise ValueError(f"corpus directory does not exist: {corpus_dir}")
    resolved_key = key_path.resolve()
    key_dir = resolved_key.parent
    if _paths_overlap(corpus_root, key_dir) or resolved_key.is_relative_to(corpus_root):
        raise ValueError("corpus and answer key directory overlap")
    if not resolved_key.is_file():
        raise ValueError(f"answer key file does not exist: {key_path}")

    resolved_inventory = inventory_path.resolve()
    if not resolved_inventory.is_file():
        raise ValueError(f"inventory file does not exist: {inventory_path}")
    if resolved_inventory.is_relative_to(corpus_root):
        raise ValueError("inventory file overlaps corpus directory")

    inventory = _read_json(resolved_inventory)
    if not _version_one(inventory):
        raise ValueError("unsupported inventory schema_version")
    files = inventory.get("files")
    if not isinstance(files, list) or not 1 <= len(files) <= MAX_ENTRIES:
        raise ValueError(f"inventory requires 1 to {MAX_ENTRIES} files")

    approved: list[str] = []
    seen: set[str] = set()
    deadline = monotonic() + PROCESSING_SECONDS
    for entry in files:
        if monotonic() >= deadline:
            raise ValueError("corpus plan exceeded processing time limit")
        if not isinstance(entry, str) or not entry:
            raise ValueError("invalid portable corpus path in inventory")
        lowered = entry.lower()
        if any(marker in lowered for marker in KEY_NAME_MARKERS):
            raise ValueError(f"answer key name in corpus path: {entry}")
        if not _is_portable_path(entry):
            raise ValueError(f"invalid portable corpus path: {entry}")
        if entry in seen:
            raise ValueError(f"duplicate corpus path in inventory: {entry}")
        candidate = (corpus_root / Path(*entry.split("/"))).resolve()
        if not candidate.is_relative_to(corpus_root) or candidate == corpus_root:
            raise ValueError(f"corpus path leaves corpus root: {entry}")
        if _paths_overlap(candidate, key_dir) or candidate == resolved_key:
            raise ValueError("corpus and answer key directory overlap")
        if not candidate.is_file():
            raise ValueError(f"corpus file does not exist: {entry}")
        seen.add(entry)
        approved.append(entry)
    return sorted(approved)


def _indexed_rows(value: object, field: str) -> dict[str, dict]:
    if not _version_one(value):
        raise ValueError(f"unsupported {field} schema_version")
    entries = value.get(field)
    minimum = 1 if field == "cases" else 0
    if not isinstance(entries, list) or not minimum <= len(entries) <= MAX_ENTRIES:
        raise ValueError(f"{field} requires {minimum} to {MAX_ENTRIES} entries")
    index = {}
    for entry in entries:
        identifier = entry.get("id") if isinstance(entry, dict) else None
        if not isinstance(identifier, str) or not identifier.strip():
            raise ValueError(f"{field} entry requires an id")
        if identifier in index:
            raise ValueError(f"duplicate {field} id: {identifier}")
        index[identifier] = entry
    return index


def _validate_expect(identifier: str, expect: object) -> None:
    if not isinstance(expect, dict) or not expect or expect.keys() - EXPECT_FIELDS:
        raise ValueError(f"case has invalid expectations: {identifier}")
    if "exact_answers" in expect and "insufficient" in expect:
        raise ValueError(f"case combines exact_answers and insufficient: {identifier}")
    for field in EVIDENCE_FIELDS:
        if field in expect:
            items = expect[field]
            allow_prefix = field == "must_not_cite"
            if (
                not isinstance(items, list)
                or not 1 <= len(items) <= MAX_ENTRIES
                or not all(_is_portable_path(item, allow_trailing_slash=allow_prefix) for item in items)
            ):
                raise ValueError(f"case has invalid expected source paths: {identifier}")
    if "exact_answers" in expect:
        items = expect["exact_answers"]
        if (
            not isinstance(items, list)
            or not 1 <= len(items) <= MAX_ENTRIES
            or not all(isinstance(item, str) and item.strip() for item in items)
        ):
            raise ValueError(f"case has invalid exact_answers: {identifier}")
    if "insufficient" in expect and expect["insufficient"] is not True:
        raise ValueError(f"case has invalid insufficient expectation: {identifier}")


def _grade_evidence(case: dict, row: dict) -> tuple[str, bool, list]:
    turn = row.get("turn")
    if not isinstance(turn, dict):
        return "failed", True, [("evidence_shape", False, "missing or malformed turn")]
    hits = turn.get("hits")
    if not isinstance(hits, list):
        return "failed", True, [("evidence_shape", False, "missing or malformed hits/source_path")]
    if len(hits) > MAX_ENTRIES:
        return "failed", True, [("evidence_shape", False, "too many saved hits")]
    for hit in hits:
        if not isinstance(hit, dict) or not _is_portable_path(hit.get("source_path")):
            return "failed", True, [("evidence_shape", False, "invalid saved hit source_path")]
    score = lab_grader.grade_case(case, turn, False)
    checks = score["evidence"]
    if any(passed is False for _, passed, _ in checks):
        return "failed", score["hard_fail"], checks
    return ("passed" if checks else "not_run"), False, checks


def _grade_answer(case: dict, row: dict, *, hard_fail: bool) -> tuple[str, list, bool | None]:
    expect = case["expect"]
    has_exact = "exact_answers" in expect
    want_refusal = expect.get("insufficient") is True
    turn = row.get("turn")
    if not isinstance(turn, dict):
        if not has_exact and not want_refusal:
            return "not_run", [], None
        return "failed", [("completion_shape", False, "missing or malformed turn")], (False if want_refusal else None)
    completion = turn.get("completion")
    if completion is not None and (not isinstance(completion, dict) or not isinstance(completion.get("text"), str)):
        return "failed", [("completion_shape", False, "malformed completion/text")], (False if want_refusal else None)
    if not has_exact and not want_refusal:
        return "not_run", [], None
    if completion is None:
        return "not_run", [("completion_present", None, "missing completion text")], (False if (want_refusal and hard_fail) else None)
    trimmed = completion["text"].strip()
    if not trimmed:
        return "not_run", [("completion_present", None, "missing completion text")], (False if (want_refusal and hard_fail) else None)
    if has_exact:
        allowed = {item.strip() for item in expect["exact_answers"]}
        matched = trimmed in allowed
        detail = "exact match" if matched else "text does not match exact_answers"
        return ("passed" if matched else "failed"), [("exact_answers", matched, detail)], None
    refused = trimmed in REFUSAL_FORMS
    detail = "refusal matched" if refused else "text does not match refusal form"
    correct_refusal = refused and not hard_fail
    return ("passed" if refused else "failed"), [("insufficient", refused, detail)], correct_refusal


def _number_tokens(text: str) -> set[str]:
    numbers = set()
    for match in NUMBER.finditer(text):
        number = match.group().replace(",", "").lstrip("+")
        if "." in number:
            number = number.rstrip("0").rstrip(".")
        numbers.add(number)
        if len(numbers) > MAX_ENTRIES:
            raise ValueError("too many distinct numeric tokens in saved text")
    return numbers


def _validate_citations(turn: object) -> list[str] | None:
    if not isinstance(turn, dict):
        return None
    completion = turn.get("completion")
    if not isinstance(completion, dict) or "citations" not in completion:
        return None
    citations = completion["citations"]
    if (
        not isinstance(citations, list)
        or len(citations) > MAX_ENTRIES
        or not all(
            isinstance(ref, dict) and _is_portable_path(ref.get("source_path"))
            for ref in citations
        )
    ):
        raise ValueError("invalid saved completion citations")
    return [citation["source_path"] for citation in citations]


def _grade_citations(turn: dict, source_paths: list[str] | None) -> tuple[dict | None, list[str] | None, bool]:
    if source_paths is None:
        return None, None, False
    completion = turn["completion"]
    cited = set(source_paths)
    resolved = set()
    evidence_numbers = set()
    evidence_text_missing = False
    for hit in turn["hits"]:
        path = hit["source_path"]
        if path in cited:
            resolved.add(path)
            if isinstance(hit.get("text"), str):
                evidence_numbers.update(_number_tokens(hit["text"]))
            else:
                evidence_text_missing = True
    unresolved = [path for path in source_paths if path not in resolved]
    resolution = {
        "resolved": len(source_paths) - len(unresolved),
        "total": len(source_paths),
        "unresolved": unresolved,
    }
    answer_text = completion.get("text")
    if not isinstance(answer_text, str) or not answer_text.strip() or evidence_text_missing:
        return resolution, None, bool(unresolved)
    unsupported = sorted(_number_tokens(answer_text) - evidence_numbers)
    return resolution, unsupported, bool(unresolved or unsupported)


def _validate_usage(identifier: str, usage: object) -> dict | None:
    if usage is None:
        return None
    if (
        not isinstance(usage, dict)
        or set(usage) != {"input_tokens", "output_tokens"}
        or not all(
            value is None or (type(value) is int and value >= 0)
            for value in usage.values()
        )
    ):
        raise ValueError(f"invalid saved usage: {identifier}")
    return usage


def _validate_elapsed_ms(identifier: str, elapsed_ms: object) -> int | float | None:
    if elapsed_ms is None:
        return None
    if type(elapsed_ms) not in (int, float):
        raise ValueError(f"invalid saved elapsed_ms: {identifier}")
    try:
        numeric = float(elapsed_ms)
    except OverflowError as exc:
        raise ValueError(f"invalid saved elapsed_ms: {identifier}") from exc
    if not math.isfinite(numeric) or elapsed_ms < 0:
        raise ValueError(f"invalid saved elapsed_ms: {identifier}")
    return elapsed_ms


def _nearest_rank(values: list[int | float], quantile: float) -> int | float | None:
    if not values:
        return None
    ordered = sorted(values)
    return ordered[math.ceil(len(ordered) * quantile) - 1]


def _has_answer_text(row: dict) -> bool:
    turn = row.get("turn")
    if not isinstance(turn, dict):
        return False
    completion = turn.get("completion")
    return (
        isinstance(completion, dict)
        and isinstance(completion.get("text"), str)
        and bool(completion["text"].strip())
    )


def grade_results(key: object, raw: object) -> dict:
    cases = _indexed_rows(key, "cases")
    rows = _indexed_rows(raw, "rows")
    run_id = raw.get("run_id")
    if not isinstance(run_id, str) or not run_id.strip():
        raise ValueError("saved results require a run_id")
    if rows.keys() - cases.keys():
        raise ValueError("saved results contain an unknown case id")
    scores = []
    summary = {"passed": 0, "failed": 0, "not_run": 0}
    resolved_citations = 0
    total_citations = 0
    answers_flagged = 0
    answers_checked = 0
    refusals_correct = 0
    refusals_planned = 0
    answers_correct = 0
    answers_planned = 0
    passed_latencies: list[int | float] = []
    known_answers = 0
    unknown_answers = 0
    input_tokens = 0
    output_tokens = 0
    deadline = monotonic() + PROCESSING_SECONDS
    for identifier, case in cases.items():
        if monotonic() >= deadline:
            raise ValueError("grading exceeded processing time limit")
        expect = case.get("expect")
        ask = case.get("ask")
        if not isinstance(case.get("caller"), dict) or not isinstance(ask, str) or not ask.strip():
            raise ValueError(f"case requires a caller and question: {identifier}")
        _validate_expect(identifier, expect)
        row = rows.get(identifier, {"status": "unexecuted", "reason": "missing_saved_row"})
        status = row.get("status")
        reason = row.get("reason")
        if not isinstance(status, str) or status not in STATUSES:
            raise ValueError(f"invalid saved status: {identifier}")
        if not isinstance(reason, str) or not reason.strip():
            raise ValueError(f"saved row requires a reason: {identifier}")
        usage = _validate_usage(identifier, row.get("usage"))
        elapsed_ms = _validate_elapsed_ms(identifier, row.get("elapsed_ms"))
        has_evidence_expect = bool(expect.keys() & EVIDENCE_FIELDS)
        has_answer_expect = bool(expect.keys() & ANSWER_FIELDS)
        if expect.get("insufficient") is True:
            refusals_planned += 1
        if "exact_answers" in expect:
            answers_planned += 1
        evidence, hard_fail, evidence_checks = "not_run", False, []
        answer, answer_checks, correct_refusal = "not_run", [], None
        citation_resolution, unsupported_numbers, citation_checks_failed = None, None, False
        if status in {"completed", "abstained"}:
            cited_paths = _validate_citations(row.get("turn"))
            evidence, hard_fail, evidence_checks = _grade_evidence(case, row)
            answer, answer_checks, correct_refusal = _grade_answer(case, row, hard_fail=hard_fail)
            if not hard_fail:
                citation_resolution, unsupported_numbers, citation_checks_failed = _grade_citations(
                    row["turn"], cited_paths
                )
                if citation_checks_failed and correct_refusal is not None:
                    correct_refusal = False
        if status == "failed" or hard_fail or evidence == "failed" or answer == "failed" or citation_checks_failed:
            outcome = "failed"
        elif status not in {"completed", "abstained"} or (has_evidence_expect and evidence == "not_run") or (has_answer_expect and answer == "not_run"):
            outcome = "not_run"
        else:
            outcome = "passed"
        summary[outcome] += 1
        if citation_resolution is not None:
            resolved_citations += citation_resolution["resolved"]
            total_citations += citation_resolution["total"]
        if unsupported_numbers is not None:
            answers_checked += 1
            if unsupported_numbers:
                answers_flagged += 1
        if correct_refusal is True:
            refusals_correct += 1
        if "exact_answers" in expect and answer == "passed" and not hard_fail:
            answers_correct += 1
        if outcome == "passed" and elapsed_ms is not None:
            passed_latencies.append(elapsed_ms)
        if status in {"completed", "abstained"} and _has_answer_text(row):
            if usage is not None and usage["input_tokens"] is not None and usage["output_tokens"] is not None:
                known_answers += 1
                input_tokens += usage["input_tokens"]
                output_tokens += usage["output_tokens"]
            else:
                unknown_answers += 1
        scores.append({
            "id": identifier,
            "outcome": outcome,
            "status": status,
            "reason": reason,
            "evidence_outcome": evidence,
            "evidence_checks": evidence_checks,
            "answer_outcome": answer,
            "answer_checks": answer_checks,
            "correct_refusal": correct_refusal,
            "citation_resolution": citation_resolution,
            "unsupported_numbers": unsupported_numbers,
            "hard_fail": hard_fail,
        })
    measures = {
        "citation_accuracy": {
            "status": "pending_c11",
            "reference_resolution": {
                "resolved": resolved_citations,
                "total": total_citations,
            },
        },
        "supported_statements": {
            "status": "pending_c11",
        },
        "unsupported_numbers": {
            "status": "heuristic",
            "answers_flagged": answers_flagged,
            "answers_checked": answers_checked,
        },
        "correct_refusals": {
            "status": "deterministic",
            "correct": refusals_correct,
            "planned": refusals_planned,
        },
        "answer_correctness": {
            "status": "deterministic",
            "correct": answers_correct,
            "planned": answers_planned,
        },
        "latency_and_cost": {
            "latency": {
                "count": len(passed_latencies),
                "p50_ms": _nearest_rank(passed_latencies, 0.50),
                "p95_ms": _nearest_rank(passed_latencies, 0.95),
            },
            "tokens": {
                "known_answers": known_answers,
                "unknown_answers": unknown_answers,
                "input_tokens": input_tokens if known_answers else None,
                "output_tokens": output_tokens if known_answers else None,
            },
            "currency_cost": None,
        },
    }
    return {
        "schema_version": 1,
        "run_id": run_id,
        "exit_code": 1 if summary["failed"] else 3 if summary["not_run"] else 0,
        "summary": summary,
        "measures": measures,
        "cases": scores,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan", help="list the approved corpus paths")
    plan.add_argument("--corpus", type=Path, required=True)
    plan.add_argument("--inventory", type=Path, required=True)
    plan.add_argument("--key", type=Path, required=True)
    grade = commands.add_parser("grade", help="grade saved benchmark results")
    grade.add_argument("--key", type=Path, required=True)
    grade.add_argument("--raw", type=Path, required=True)
    check = commands.add_parser("cm-check", help="verify the Code Mode fixtures and keys offline")
    check.add_argument("--key", type=Path)
    qualify = commands.add_parser("cm-qualify", help="check the worked example on loopback")
    qualify.add_argument("directory", type=Path)
    native_plan = commands.add_parser("cm-native-plan", help="freeze the native tool check on loopback")
    native_plan.add_argument("directory", type=Path)
    native_plan.add_argument("--candidate", type=Path, required=True)
    native_run = commands.add_parser("cm-native-run", help="run the separate native tool check once")
    native_run.add_argument("directory", type=Path)
    native_run.add_argument("--start", type=Path, required=True)
    seed = commands.add_parser("cm-seed", help="seal the four exports on a loopback candidate")
    seed.add_argument("candidate", type=Path)
    for field in ("tenant", "revision", "server", "worker"):
        seed.add_argument("--" + field, required=True)
    freeze = commands.add_parser("cm-plan", help="freeze both arms before running")
    freeze.add_argument("directory", type=Path)
    freeze.add_argument("--mode", choices=("offline", "trial", "paid"), default="offline")
    freeze.add_argument("--candidate", type=Path)
    run = commands.add_parser("cm-run", help="execute a frozen Code Mode plan")
    run.add_argument("directory", type=Path)
    run.add_argument("--start", type=Path)
    run.add_argument("--resume", action="store_true")
    run.add_argument("--native", type=Path, help="accepted native tool batch for this paid candidate")
    score = commands.add_parser("cm-grade", help="grade the private Code Mode traces offline")
    score.add_argument("directory", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.command == "cm-check":
            from qa1_codemode import verify
            print(json.dumps(verify(args.key)))
            return 0
        if args.command.startswith("cm-"):
            from qa1_mcp import TransportStop, qualify
            try:
                if args.command == "cm-qualify":
                    print(json.dumps(qualify(args.directory)))
                    return 0
                import qa1_run as cm
                return cm.command(args)
            except TransportStop:
                print("Candidate request interrupted.", file=sys.stderr)
                return 3
        if args.command == "plan":
            approved = plan_corpus(args.corpus, args.inventory, args.key)
            print(json.dumps(approved))
            return 0
        report = grade_results(_read_json(args.key), _read_json(args.raw))
        print(json.dumps(report))
        return report["exit_code"]
    except (OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    raise SystemExit(main())
