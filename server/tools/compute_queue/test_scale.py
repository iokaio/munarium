# SPDX-License-Identifier: Apache-2.0
"""Driver accounting checks without a running database."""

import unittest
from types import SimpleNamespace

from scale import (
    Failure,
    acceptable_losses,
    backlog,
    combine,
    expired_claim,
    fairness,
    percentiles,
    recovery,
    required_places,
    valid_delay,
)


def share(index, finish, delays):
    # Each process completes the other process's admission.
    job = f"run-{1 - index}"
    history = [(1, f"run-{index}", "admit")]
    history.extend(
        (2, job, event) for event in ("seal", "send", "receive", "start", "release")
    )
    return {
        "events": [(finish, job)],
        "history": history,
        "timeline": {"issued": [0.1], "busy": [0.2], "held": [1.5]},
        "latencies": {"finish": delays},
    }


class ScaleTest(unittest.TestCase):
    def setUp(self):
        self.args = SimpleNamespace(
            mode="scale",
            depth=0,
            processes=2,
            workers=2,
            places=2,
            tenants="mixed",
            offer_rate=315,
            expected_ms=61,
        )
        self.parts = [share(0, 4, [0.001] * 20), share(1, 3, [0.1])]

    def test_backlog_windows_and_pause(self):
        samples = [{"pending": 8}] * 30 + [{"pending": 310}] * 60
        steady = backlog(samples + [{"pending": 9}] * 30)
        self.assertEqual(steady["window_seconds"], 30)
        self.assertEqual(steady["peak_sample"], 310)
        self.assertFalse(steady["growing"])
        self.assertTrue(backlog(samples + [{"pending": 10}] * 30)["growing"])

        def sample(t):
            return {"pending": 310 if 45 <= t < 56 else 8}

        result = recovery(sample, 0, 120, (45, 45, 46, 46.1))
        self.assertEqual(result["recovery_seconds"], 10)
        self.assertTrue(result["within_ten_seconds"])
        self.assertFalse(
            recovery(sample, 0, 120, (45, 45, 45.9, 46))["within_ten_seconds"]
        )

    def test_shared_window(self):
        labels, events, raw, _, samples, _ = combine(self.args, self.parts, [(0, 3.5)])
        self.assertEqual(
            samples,
            [
                {
                    "second": 0,
                    "pending": 1,
                    "done": 1,
                    "unsent": 0,
                    "free_places": 3,
                    "unreserved_places": 3,
                }
            ],
        )
        self.assertEqual(percentiles(raw["finish"])["p95"], 1)
        measured = [(t, labels[job]) for t, job in events if 2 <= t < 4]
        self.assertEqual(fairness(measured, 2, 2, "mixed")["completions"], {"t0": 1})

    def test_duplicate_cleanup(self):
        self.parts[0]["events"] = self.parts[1]["events"]
        with self.assertRaisesRegex(Failure, "duplicate cleanup"):
            combine(self.args, self.parts, [])

    def test_missing_release(self):
        self.parts[0]["history"].pop()
        with self.assertRaisesRegex(Failure, "missing or extra events"):
            combine(self.args, self.parts, [])

    def test_idle_has_no_admissions(self):
        self.args.mode = "idle"
        self.args.depth = 128
        labels, events, _, trace, _, _ = combine(self.args, [], [])
        self.assertEqual((labels, events, trace.counts()), ({}, [], {}))

    def test_recover_only_an_expired_matching_claim(self):
        detail = {
            "state": "claimed",
            "selected_owner": "a",
            "asking_owner": "a",
            "row_owner": "a",
            "uncapped": True,
            "past_end_ms": 0,
        }
        self.assertTrue(expired_claim(detail))
        for change in (
            {"state": None},
            {"state": "waiting"},
            {"row_owner": "b"},
            {"asking_owner": "b"},
            {"uncapped": False},
            {"past_end_ms": -0.001},
        ):
            self.assertFalse(expired_claim(detail | change))

    def test_loss_budget(self):
        self.assertTrue(acceptable_losses(0, 0))
        self.assertTrue(acceptable_losses(1, 1001))
        self.assertFalse(acceptable_losses(1, 1000))
        self.assertFalse(acceptable_losses(2, 1500))

    def test_delay_floor(self):
        self.assertFalse(valid_delay(1, {}))
        samples = [0.0009999] * 6 + [0.002] * 94
        measured = percentiles(samples, exact=True)
        self.assertEqual(measured["p50"], 2)
        self.assertFalse(valid_delay(1, measured))
        self.assertTrue(
            valid_delay(1, percentiles([0.001] * 90 + [0.010] * 10, exact=True))
        )
        self.assertTrue(valid_delay(2, percentiles([0.004], exact=True)))

    def test_occupancy_rounds_up(self):
        self.assertEqual(required_places(self.args), 29)
        self.assertEqual(required_places(self.args, 2), 15)
