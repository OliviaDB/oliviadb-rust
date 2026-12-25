# SPDX-License-Identifier: Apache-2.0
import contextlib
import io
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import check_skips

LOG = """test_live (test_a.Live.test_live) ... skipped 'OLIVIADB_IMAGE not set'
test_ok (test_a.Live.test_ok) ... ok
OK (skipped=1)
﹣ live: ready (0.11ms) # OLIVIADB_IMAGE not set
\u2139 skipped 1
test writes_seeds ... ignored, by name
"""
XML = """<testsuite><testcase classname="a.B" name="c"><skipped/></testcase>
<testcase classname="a.B" name="d"/></testsuite>"""


class Skips(unittest.TestCase):
    def run_on(self, log, allowed):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            (root / "tools").mkdir()
            (root / "tools/allowed-skips.txt").write_text(allowed)
            (root / "m/target/surefire-reports").mkdir(parents=True)
            (root / "m/target/surefire-reports/TEST-a.B.xml").write_text(XML)
            (root / "log").write_text(log)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = check_skips.main(str(root / "log"), d)
            return rc, out.getvalue()

    def test_every_form_of_skip_is_red_unless_allowed(self):
        rc, out = self.run_on(LOG, "")
        self.assertEqual(rc, 1)
        for name in ["test_a.Live.test_live", "live: ready", "writes_seeds", "a.B.c"]:
            self.assertIn(name, out)
        self.assertNotIn("test_ok", out)

    def test_allowed_skips_pass(self):
        allowed = ["test_a.*  # no image", "live: ready  # no image", "writes_*  # writes", "a.B.c  # no reference"]
        rc, out = self.run_on(LOG, "\n".join(allowed))
        self.assertEqual(rc, 0, out)

    def test_a_skip_without_a_name_is_red(self):
        rc, out = self.run_on("OK (skipped=2)\n", "a.B.c  # x\n")
        self.assertEqual(rc, 1)
        self.assertIn("2 tests skipped, 0 named", out)

    def test_a_reason_is_required(self):
        with self.assertRaises(SystemExit):
            self.run_on(LOG, "a.B.c\n")


if __name__ == "__main__":
    unittest.main()
