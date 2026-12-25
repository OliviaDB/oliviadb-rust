#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Tests for tools/check_large_files.py."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_large_files import check_repo, main


def _git(root: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(root), *args],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


class LargeFilesCheckTest(unittest.TestCase):
    def test_rejects_oversized_allows_allowlisted_and_flags_stale(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _git(root, "init")
            (root / "small.txt").write_bytes(b"ok\n")
            _git(root, "add", "small.txt")
            oversized, stale = check_repo(root, max_bytes=1024, allow=frozenset())
            self.assertEqual(oversized, [])
            self.assertEqual(stale, [])
            self.assertEqual(main(["--root", str(root), "--max-bytes", "1024"]), 0)

            (root / "big.bin").write_bytes(b"x" * 2048)
            _git(root, "add", "big.bin")
            oversized, stale = check_repo(root, max_bytes=1024, allow=frozenset())
            self.assertEqual(oversized, [("big.bin", 2048)])
            self.assertEqual(stale, [])
            self.assertEqual(main(["--root", str(root), "--max-bytes", "1024"]), 1)

            # Explicitly allow-listed large file passes.
            self.assertEqual(
                main(["--root", str(root), "--max-bytes", "1024", "--allow", "big.bin"]),
                0,
            )

            # Stale allow-list entry (small or absent file) fails.
            self.assertEqual(
                main(["--root", str(root), "--max-bytes", "1024", "--allow", "big.bin", "--allow", "small.txt"]),
                1,
            )


if __name__ == "__main__":
    unittest.main()
