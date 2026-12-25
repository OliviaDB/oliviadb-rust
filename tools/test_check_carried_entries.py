# SPDX-License-Identifier: Apache-2.0
"""The check that stops a release whose CHANGELOG carries an entry of the next trunk."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_carried_entries as check

NEXT = "## [Unreleased]\n\n- A change of release 0.2.0, on\n  two lines.\n- Another one.\n\n## [0.1.0]\n\n- Old.\n"
PATCH = (
    "## [Unreleased]\n\n## [0.1.1] - 2026-01-01\n\n- A fix.\n- A change of release 0.1.1,\n  on two lines.\n\n"
    "## [0.1.0]\n\n- Old.\n"
)


class CarriedEntries(unittest.TestCase):
    def test_an_entry_of_the_next_trunk_stops_the_release_until_confirmed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)

            def git(*args: str) -> None:
                who = ["-c", "user.name=t", "-c", "user.email=t@example.org", "-c", "commit.gpgsign=false"]
                subprocess.run(["git", "-C", tmp, *who, *args], check=True, capture_output=True)

            git("init", "-q")
            (repo / "CHANGELOG.md").write_text(NEXT)
            git("add", "-A")
            git("commit", "-qm", "next")
            self.assertEqual(check.main(["--repo", tmp, "0.1.0"]), 2)  # no next branch: not a pass
            git("update-ref", "refs/remotes/origin/next-020", "HEAD")
            (repo / "CHANGELOG.md").write_text(PATCH)
            self.assertEqual(check.main(["--repo", tmp]), 1)
            (repo / "tools").mkdir()
            (repo / check.CONFIRMED).write_text("A change of release 0.1.1, on two lines.\n")
            self.assertEqual(check.main(["--repo", tmp]), 0)


if __name__ == "__main__":
    unittest.main()
