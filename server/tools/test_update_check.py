# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the update check. They need neither Docker nor Server."""

import unittest

import update_check as check


class Compare(unittest.TestCase):
    def test_a_lost_or_changed_field_fails_and_a_new_one_is_recorded(self):
        old = {"/facts?limit=2": {"facts": [{"key": "row", "value": "cedar"}], "next": None}}
        new = {"/facts?limit=2": {"facts": [{"key": "row", "value": "cedar", "valid_from": 1}]}}
        receipt = {}
        self.assertEqual(check.compare(old, new, "new", receipt), 1)
        self.assertEqual(receipt["new_fields"], [".facts[].valid_from"])
        for facts in (
            [{"key": "row", "value": "larch"}],
            [{"key": "row"}],
            [],
            [{"key": "row", "value": "cedar"}] * 2,
        ):
            with self.subTest(facts=facts), self.assertRaises(check.Failed):
                check.compare(old, {"/facts?limit=2": {"facts": facts}}, "new", {})
        with self.assertRaisesRegex(check.Failed, "/facts"):
            check.compare(old, {}, "new", {})

    def test_only_the_new_version_may_add_fields_and_none_may_add_an_answer(self):
        old, new = {"/head": {"seq": 1}}, {"/head": {"seq": 1, "parts": 2}}
        receipt = {}
        check.compare(old, new, "new", receipt)
        check.compare(old, new, "after the restart", receipt)
        later = {"/head": {**new["/head"], "next": 3}}
        for what, after, same in (
            ("old", new, True),
            ("after the restart", later, False),
            ("new", {**old, "audit page 1": {}}, False),
        ):
            with self.subTest(what=what), self.assertRaises(check.Failed):
                check.compare(old, after, what, dict(receipt), same_version=same)
        self.assertEqual(receipt["new_fields"], [".parts"])

    def test_an_empty_answer_of_the_old_server_is_no_base(self):
        facts = {"/facts": {"facts": [{"status": "disputed"}]}}
        check.filled({**facts, "/promises?as_of_seq=3": {"promises": []}})
        for seen in (
            {**facts, "/promises": {"promises": []}},
            {"/facts": {"facts": [{"status": "ok"}]}},
        ):
            with self.subTest(seen=seen), self.assertRaises(check.Failed):
                check.filled(seen)


class Requests(unittest.TestCase):
    def test_a_refused_request_during_the_update_fails(self):
        def refused():
            raise check.Failed("append answered 503")

        def unexpected():
            return {}["claim"]

        for request, fails in ((lambda: None, ""), (refused, "503"), (unexpected, "claim")):
            traffic = check.Traffic({"append": request})
            with traffic as seen:
                while not seen["append"]["requests"]:
                    pass
            with self.subTest(fails=fails):
                if fails:
                    with self.assertRaisesRegex(check.Failed, fails):
                        check.accepted(seen)
                else:
                    check.accepted(seen)
        with self.assertRaises(check.Failed):
            check.accepted({"append": {"requests": 0}})


if __name__ == "__main__":
    unittest.main()
