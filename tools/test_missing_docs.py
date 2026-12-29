#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Verify that rustc's missing_docs lint rejects undocumented public items and accepts #[doc(hidden)]."""

from __future__ import annotations

import pathlib
import subprocess
import tempfile
import unittest


class MissingDocsLintTest(unittest.TestCase):
    def _compile(self, code: str) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp)
            src = p / "lib.rs"
            src.write_text(code, encoding="utf-8")
            return subprocess.run(
                ["rustc", "--crate-type", "lib", "--edition", "2021", "-D", "missing-docs", str(src), "-o", str(p / "out.rlib")],
                capture_output=True,
                text=True,
                check=False,
            )

    def test_undocumented_public_item_fails(self) -> None:
        r = self._compile("//! Crate docs.\npub fn bare() -> i32 { 1 }\n")
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("missing documentation", r.stderr)

    def test_documented_and_hidden_items_pass(self) -> None:
        r = self._compile(
            "//! Crate docs.\n"
            "/// Public helper.\n"
            "pub fn ok() -> i32 { 1 }\n"
            "#[doc(hidden)]\n"
            "pub fn internal_hook() -> i32 { 2 }\n"
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
