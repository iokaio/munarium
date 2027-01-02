# SPDX-License-Identifier: Apache-2.0
"""Check the gRPC guidance a client developer sees after regeneration."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class GrpcSurfaceTests(unittest.TestCase):
    def test_service_notices_and_methods(self):
        reference = (ROOT / "server/docs/api/grpc-reference.md").read_text("utf-8")
        for proto in (ROOT / "server/proto/mmp/v1").glob("*.proto"):
            text = proto.read_text("utf-8")
            for service in re.findall(r"^service (\w+)", text, re.M):
                with self.subTest(service=service):
                    notice = "canonical" if service == "ServerApiService" else "frozen"
                    section = reference.partition(f"### service {service}\n")[2]
                    header, _, rows = section.split("\n### ", 1)[0].partition("| RPC |")
                    self.assertIn(notice, header.lower())
                    methods = rows.split("\n\n", 1)[0]
                    for method in re.findall(r"^  rpc (\w+)", text, re.M):
                        self.assertIn(f"| {method} |", methods)

    def test_client_entry_points(self):
        for page in ("clients/README.md", "server/docs/api/grpc.md"):
            with self.subTest(page=page):
                text = (ROOT / page).read_text("utf-8")
                self.assertIn("ServerApiService", text)
                self.assertIn("canonical gRPC surface", text)
