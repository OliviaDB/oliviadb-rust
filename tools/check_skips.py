#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Fails when a test was skipped that tools/allowed-skips.txt does not name (OLIVIADB_REQUIRE_LIVE=1).

A live test that skips for want of a server, an image or a library looks like a passing run: the run
that is meant to have them must say so. Usage: check_skips.py LOG [REPO]. LOG is the output of
check.sh (python unittest -v, node's test runner, vitest, cargo test); the JUnit XML reports under
REPO/**/target/surefire-reports are read too.

allowed-skips.txt: one `pattern  # reason` per line, the pattern a shell pattern over the test's name.
"""

import fnmatch
import pathlib
import re
import sys
import xml.etree.ElementTree as ET

ANSI = re.compile(r"\x1b\[[0-9;]*m")
PY = re.compile(r"^(test\w*) \(([\w.]+)\).*?\.\.\. skipped ")
PY_CLASS = re.compile(r"^(setUpClass|setUpModule) \(([\w.]+)\) \.\.\. skipped ")
PY_TOTAL = re.compile(r"^(?:OK|FAILED) \(.*?\bskipped=(\d+)")
NODE = re.compile(r"^\s*﹣ (.*?) \([\d.]+ms\)")
NODE_TOTAL = re.compile(r"^\u2139 skipped (\d+)")
VITEST = re.compile(r"^\s*↓ (.*?)(?: \d+ms)?$")
VITEST_TOTAL = re.compile(r"^\s*Tests +.*?\b(\d+) skipped")
CARGO = re.compile(r"^test (.*?) \.\.\. ignored")


def unittest_name(method: str, where: str) -> str:
    """module.Class.method: since Python 3.11 unittest names the method in the parentheses too."""
    return where if where.endswith("." + method) else f"{where}.{method}"


def skipped(log: str, repo: pathlib.Path) -> tuple[list[str], list[str]]:
    """The names of the skipped tests, and what says that some are not named."""
    names, unnamed = [], []
    counted = {"unittest": [0, 0], "node": [0, 0], "vitest": [0, 0]}  # named, totals
    for line in ANSI.sub("", log).splitlines():
        for kind, rx in (("unittest", PY), ("unittest", PY_CLASS), ("node", NODE), ("vitest", VITEST)):
            if m := rx.match(line):
                names.append(unittest_name(m[1], m[2]) if kind == "unittest" else m[1])
                counted[kind][0] += 1
        for kind, rx in (("unittest", PY_TOTAL), ("node", NODE_TOTAL), ("vitest", VITEST_TOTAL)):
            if m := rx.match(line):
                counted[kind][1] += int(m[1])
        if m := CARGO.match(line):
            names.append(m[1])
    for kind, (named, total) in counted.items():
        if total > named:
            unnamed.append(f"{kind}: {total} tests skipped, {named} named in the output (run them verbose)")
    for report in sorted(repo.glob("**/target/surefire-reports/TEST-*.xml")):
        for case in ET.parse(report).getroot().iter("testcase"):
            if case.find("skipped") is not None:
                names.append(f"{case.get('classname')}.{case.get('name')}")
    return names, unnamed


def allowed(path: pathlib.Path) -> list[str]:
    patterns = []
    for line in path.read_text(encoding="utf-8").splitlines() if path.exists() else []:
        if not line.strip() or line.startswith("#"):
            continue
        pattern, sep, reason = line.partition("  # ")
        if not sep or not reason.strip():
            sys.exit(f"{path.name}: no reason for {line!r} (pattern, two spaces, # reason)")
        patterns.append(pattern.strip())
    return patterns


def main(log: str, repo: str = ".") -> int:
    root = pathlib.Path(repo)
    patterns = allowed(root / "tools" / "allowed-skips.txt")
    names, unnamed = skipped(pathlib.Path(log).read_text(encoding="utf-8", errors="replace"), root)
    red = sorted({n for n in names if not any(fnmatch.fnmatchcase(n, p) for p in patterns)})
    for n in red:
        print(f"skipped, not in tools/allowed-skips.txt: {n}")
    for u in unnamed:
        print(u)
    print(f"check_skips: {len(names)} skipped, {len(red)} of them not allowed")
    return 1 if red or unnamed else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:3]))
