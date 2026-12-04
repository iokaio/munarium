# SPDX-License-Identifier: Apache-2.0
"""Validate live analyses against retained raw outcomes and frozen workloads."""

import math
from pathlib import Path

import frozen_eval as ev
import p13_cases as cases
import p13_live as live


def validate_measurements(manifest, measured):
    definitions = manifest["latency_workloads"]
    ev.require(set(measured) == set(definitions), "missing_latency_path")
    for name, definition in definitions.items():
        runs = measured[name]
        ev.require(
            len(runs) == manifest["runner_settings"]["repetitions"],
            "missing_latency_repetition",
        )
        for number, run in enumerate(runs):
            ev.require(run["repetition"] == number, "repetition_identity_mismatch")
            ev.require(
                run["workload_id"] == ev.digest(definition),
                "workload_identity_mismatch",
            )
            samples = run["samples"]
            ev.require(
                ev.ids(samples) == [str(i) for i in range(definition["sample_count"])],
                "latency_sample_identity",
            )
            elapsed = run["elapsed_ms"]
            ev.require(
                elapsed is None
                or (
                    type(elapsed) in (float, int)
                    and math.isfinite(elapsed)
                    and elapsed > 0
                ),
                "invalid_elapsed_time",
            )
            for sample in samples:
                ev.require(
                    sample["outcome"]
                    in ("passed", "failed", "harness_error", "unavailable"),
                    "invalid_latency_outcome",
                )
                duration = sample["duration_ms"]
                ev.require(
                    duration is None
                    or (
                        type(duration) in (int, float)
                        and math.isfinite(duration)
                        and duration >= 0
                    ),
                    "invalid_duration",
                )
                ev.require(
                    sample["outcome"] != "passed" or duration is not None,
                    "missing_duration",
                )
                for field in ("stages_ms", "memory_bytes", "candidate_work", "reason"):
                    ev.require(field in sample, "missing_sample_" + field)
                if sample["outcome"] == "passed":
                    evidence = sample["evidence"]
                    index = int(sample["id"])
                    if name == "retrieval":
                        ev.require(
                            bool(evidence.get("envelope", {}).get("index_version"))
                            and any(
                                hit["source_path"] == f"latency/{index % 200}"
                                for hit in evidence["hits"]
                            ),
                            "false_retrieval_success",
                        )
                    elif name == "ledger_append":
                        ev.require(
                            evidence["claim"]["status"] == "accepted"
                            and evidence["claim"]["value"] == str(index),
                            "false_append_success",
                        )
                    else:
                        ev.require(
                            evidence["polls"] > 0
                            and evidence["duration_ms"] == duration,
                            "false_readiness_success",
                        )


def validate_report(report, manifest, raw, grading):
    ev.envelope(report, "live_analysis")
    ev.require(
        report["manifest_id"] == raw["manifest_id"] == manifest["id"]
        and report["raw_id"] == grading["raw_id"] == raw["id"]
        and report["grading_id"] == grading["id"],
        "analysis_reference_mismatch",
    )
    ev.require(
        report["source"] == manifest["source"] == raw["source"],
        "analysis_source_mismatch",
    )
    validate_measurements(manifest, raw["latency_repetitions"])
    live_source_matches = manifest["source"].get(
        "scripts/p13_live.py"
    ) == ev.source_identity(Path(live.__file__))
    if manifest["campaign"] == cases.LEDGER_CAMPAIGN:
        ev.validate_raw(manifest, raw)
        ev.envelope(grading, "grading")
        ev.require(
            grading["manifest_id"] == manifest["id"]
            and grading["source"] == manifest["source"]
            and ev.ids(grading["scores"]) == ev.ids(manifest["cases"]),
            "diagnostic_grading_reference_mismatch",
        )
        ev.require(
            isinstance(report.get("ledger_diagnostic"), dict),
            "invalid_ledger_diagnostic_block",
        )
        ev.require(
            report["governance"]["d6_verdict"] == "diagnostic_only",
            "ledger_diagnostic_claims_qualification",
        )
        if live_source_matches and manifest["source"].get(
            "scripts/p13_cases.py"
        ) == ev.source_identity(Path(cases.__file__)):
            ev.require(
                report["ledger_diagnostic"]
                == live.ledger_summary(manifest, raw, grading),
                "ledger_diagnostic_analysis_mismatch",
            )
    else:
        ev.require("ledger_diagnostic" not in report, "unrecognized_ledger_diagnostic")
    if live_source_matches:
        ev.require(
            report["governance"] == live.paired_summary(manifest, raw, grading),
            "governance_analysis_mismatch",
        )
        ev.require(
            report["calibration"]
            == live.calibration(manifest, raw["latency_repetitions"]),
            "latency_analysis_mismatch",
        )


def check_reports(root, directory=None):
    explicit_directory = directory is not None
    directory = (
        Path(directory)
        if directory is not None
        else Path(root) / "server/conformance/results"
    )
    analyses = sorted(directory.glob("analysis-*.json"))
    if explicit_directory and not analyses:
        return ["no live analyses found"]
    findings = []
    records = {
        record["id"]: record
        for record in (ev.read(p) for p in directory.glob("sha256-*.json"))
    }
    for path in analyses:
        try:
            report = ev.read(path)
            manifest, raw, grading = [
                records[report[field]]
                for field in ("manifest_id", "raw_id", "grading_id")
            ]
            validate_report(report, manifest, raw, grading)
        except (
            AttributeError,
            IndexError,
            ValueError,
            TypeError,
            KeyError,
            OSError,
        ) as exc:
            findings.append(f"{path.name}: {exc}")
    return findings


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", nargs="?", type=Path)
    args = parser.parse_args()
    errors = check_reports(ev.ROOT, args.directory)
    for error in errors:
        print(error)
    print(f"Live analysis validation: {len(errors)} finding(s)")
    raise SystemExit(bool(errors))
