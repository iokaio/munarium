# SPDX-License-Identifier: Apache-2.0
"""Safety checks for the fictional DynamoDB Local fixture."""

import contextlib
import io
import unittest
from unittest.mock import patch

import change
from seed import local_endpoint


class EndpointTests(unittest.TestCase):
    def test_only_literal_loopback_http_origin_is_accepted(self):
        self.assertEqual(local_endpoint("http://127.0.0.1:18085"), "http://127.0.0.1:18085/")
        for endpoint in (
            "http://localhost:18085/", "http://127.1:18085/", "http://192.0.2.1:18085/",
            "https://127.0.0.1:18085/", "http://127.0.0.1/", "http://127.0.0.1:18085/path",
            "http://127.0.0.1:18085/?x=y", "http://127.0.0.1:18085/#fragment",
            "http://user@127.0.0.1:18085/", "http://127.0.0.1:notaport/",
        ):
            with self.subTest(endpoint=endpoint), self.assertRaises(ValueError):
                local_endpoint(endpoint)

    def test_change_rejects_nonloopback_before_making_a_request(self):
        with patch("sys.argv", ["change.py", "--endpoint", "http://192.0.2.1:8000/"]):
            with patch.object(change, "call") as call, contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    change.main()
                call.assert_not_called()

    def test_change_targets_the_disposable_fixture(self):
        with patch("sys.argv", ["change.py", "--endpoint", "http://127.0.0.1:8000/"]):
            with patch.object(change, "call") as call, contextlib.redirect_stdout(io.StringIO()):
                change.main()
        endpoint, target, body = call.call_args.args
        self.assertEqual(endpoint, "http://127.0.0.1:8000/")
        self.assertEqual(target, "DynamoDB_20120810.PutItem")
        self.assertEqual(body["TableName"], "Inventory")
        self.assertEqual(body["Item"]["id"], {"S": "customer-1"})


if __name__ == "__main__":
    unittest.main()
