# SPDX-License-Identifier: Apache-2.0
import copy
import io
import json
import unittest
import urllib.error
from unittest.mock import mock_open, patch
from release_plan import REQUIRED, fetch_checks, main, validate


class PlanTest(unittest.TestCase):
    def setUp(self):
        self.args = ["1.2.3", "true", "refs/heads/main", "a" * 40, "1.2.3",
                     "tag", "a" * 40, True, [{"check_runs": [
                         {"name": name, "id": index, "app": {"id": 15368},
                          "status": "completed", "conclusion": "success"}
                         for index, name in enumerate(REQUIRED)]}]]

    def test_valid(self):
        validate(*self.args)

    def test_check_run_request_uses_token_only_when_present(self):
        for token in (None, "", "synthetic-token"):
            with self.subTest(authenticated=bool(token)):
                response = io.BytesIO(b'{"check_runs": []}')
                with patch("release_plan.urllib.request.urlopen", return_value=response) as open_url:
                    self.assertEqual(fetch_checks("https://api.github.com/example", token), {"check_runs": []})
                request = open_url.call_args.args[0]
                expected = "Bearer " + token if token else None
                self.assertEqual(request.get_header("Authorization"), expected)
                self.assertEqual(open_url.call_args.kwargs["timeout"], 30)

    def test_rate_limit_errors_report_status_and_authentication_without_token(self):
        for code in (403, 429):
            for token in (None, "synthetic-secret-token"):
                with self.subTest(code=code, authenticated=bool(token)):
                    error = urllib.error.HTTPError("https://api.github.com/example", code,
                                                   "synthetic-secret-token", {}, None)
                    with patch("release_plan.urllib.request.urlopen", side_effect=error):
                        with self.assertRaises(ValueError) as raised:
                            fetch_checks("https://api.github.com/example", token)
                    expected = f"GitHub check-runs HTTP {code} (authenticated: {'yes' if token else 'no'})"
                    self.assertEqual(str(raised.exception), expected)
                    self.assertNotIn("synthetic-secret-token", str(raised.exception))
                    self.assertTrue(raised.exception.__suppress_context__)

    def test_negative_controls(self):
        changes = {0: "1.2.3;echo", 1: "invalid", 2: "refs/heads/other", 3: "bad",
                   4: "1.2.4", 5: "commit", 6: "b" * 40, 7: False, 8: []}
        for index, value in changes.items():
            args = copy.deepcopy(self.args)
            args[index] = value
            with self.subTest(index=index), self.assertRaises(ValueError):
                validate(*args)

    def test_rehearsal_without_tag_passes(self):
        self.args[1] = "false"
        self.args[5] = self.args[6] = None
        validate(*self.args)

    def test_rehearsal_still_requires_main_version_ancestry_and_checks(self):
        for index, value in ((0, "1.2.3;echo"), (2, "refs/heads/other"),
                             (4, "1.2.4"), (7, False), (8, [])):
            args = copy.deepcopy(self.args)
            args[1], args[5], args[6] = "false", None, None
            args[index] = value
            with self.subTest(index=index), self.assertRaises(ValueError):
                validate(*args)

    def test_publish_requires_annotated_tag_on_dispatch_commit(self):
        for tag_type, tag_commit in ((None, None), ("commit", "a" * 40),
                                     ("tag", "b" * 40)):
            args = copy.deepcopy(self.args)
            args[5], args[6] = tag_type, tag_commit
            with self.subTest(tag_type=tag_type, tag_commit=tag_commit):
                with self.assertRaises(ValueError):
                    validate(*args)

    def test_rehearsal_main_does_not_look_up_tag(self):
        env = {"VERSION": "0.0.0", "PUBLISH": "false", "GITHUB_REF": "refs/heads/main",
               "GITHUB_TOKEN": "synthetic-token",
               "GITHUB_SHA": "a" * 40, "GITHUB_OUTPUT": "synthetic-output"}
        response = io.BytesIO(json.dumps(self.args[8][0]).encode())
        with (patch.dict("os.environ", env), patch("builtins.open", mock_open()),
              patch("release_plan.tomllib.load", return_value={"package": {"version": "0.0.0"}}),
              patch("release_plan.command", side_effect=AssertionError("unexpected tag lookup")),
              patch("release_plan.subprocess.run") as run,
              patch("release_plan.urllib.request.urlopen", return_value=response) as open_url):
            run.return_value.returncode = 0
            main()
            self.assertEqual(open_url.call_args.args[0].get_header("Authorization"), "Bearer synthetic-token")

    def test_non_main_fails_before_network_or_tag_lookup(self):
        env = {"VERSION": "1.2.3", "PUBLISH": "false", "GITHUB_REF": "refs/heads/other",
               "GITHUB_SHA": "a" * 40}
        with (patch.dict("os.environ", env),
              patch("release_plan.urllib.request.urlopen", side_effect=AssertionError("network")),
              patch("release_plan.command", side_effect=AssertionError("tag lookup"))):
            with self.assertRaisesRegex(ValueError, "dispatch must use main"):
                main()

    def test_latest_failed_check_blocks(self):
        args = copy.deepcopy(self.args)
        bad = copy.deepcopy(args[8][0]["check_runs"][0])
        bad.update(id=1000, conclusion="failure")
        args[8][0]["check_runs"].append(bad)
        with self.assertRaises(ValueError):
            validate(*args)

    def test_untrusted_or_pending_checks_do_not_pass(self):
        for mutation in (lambda check: check.update(app={"id": 999}),
                         lambda check: check.update(status="in_progress")):
            args = copy.deepcopy(self.args)
            mutation(args[8][0]["check_runs"][0])
            with self.assertRaises(ValueError):
                validate(*args)

    def test_zero_version_rehearsal_only(self):
        self.args[0] = self.args[4] = "0.0.0"
        with self.assertRaises(ValueError):
            validate(*self.args)
        self.args[1] = "false"
        validate(*self.args)


if __name__ == "__main__":
    unittest.main()
