# SPDX-License-Identifier: Apache-2.0
"""A CHANGELOG entry of the next release can be carried into a patch release by a commit that was
brought over, without the change it describes. At release preparation this lists every entry of the
section being released that is also under "Unreleased" of the newest ``origin/next-*`` branch, and fails until
each one is confirmed as shipped.

Usage: check_carried_entries.py [--changelog FILE] [--repo DIR] [VERSION]
VERSION: the section to check, by default the newest dated one. Confirm an entry, after you have seen
its change in the release, by copying its line into tools/carried-entries-confirmed.txt.
"""

import argparse
import difflib
import re
import subprocess
import sys
from pathlib import Path

CONFIRMED = "tools/carried-entries-confirmed.txt"


def section(text: str, title: str) -> str:
    """The lines under ``## [title]``."""
    found = re.search(rf"^## \[{re.escape(title)}\].*?$(.*?)(?=^## \[|\Z)", text, re.M | re.S)
    return found.group(1) if found else ""


def entries(body: str) -> list[str]:
    """The list entries of a section, each on one line."""
    out: list[str] = []
    inside = False
    for line in body.splitlines():
        if line.startswith("- "):
            out.append(line[2:].strip())
            inside = True
        elif inside and line.startswith("  "):
            out[-1] += " " + line.strip()
        else:
            inside = False
    return [" ".join(e.split()) for e in out]


def same(a: str, b: str) -> bool:
    """The same entry, also when it was brought over with its version numbers or a few words changed."""
    x, y = (re.sub(r"\d+\.\d+(\.\d+)?", "N", e) for e in (a, b))
    return x == y or difflib.SequenceMatcher(None, x, y, autojunk=False).ratio() > 0.9


def git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, check=True).stdout


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, default=Path())
    parser.add_argument("--changelog", default="CHANGELOG.md")
    parser.add_argument("version", nargs="?")
    args = parser.parse_args(argv)
    text = (args.repo / args.changelog).read_text()
    dated = re.findall(r"^## \[(\d+\.\d+\.\d+)\]", text, re.M)
    version = args.version or (dated[0] if dated else "")
    released = entries(section(text, version))
    if not released:
        print(f"no entries under [{version}] in {args.changelog}: nothing to compare")
        return 2
    refs = git(args.repo, "for-each-ref", "--format=%(refname:short)", "refs/remotes/origin/next-*").split()
    if not refs:
        print("no origin/next-* branch: fetch it first (git fetch origin), the comparison needs it")
        return 2
    ref = max(refs)
    ahead = set(entries(section(git(args.repo, "show", f"{ref}:{args.changelog}"), "Unreleased")))
    file = args.repo / CONFIRMED
    confirmed = {" ".join(line.split()) for line in file.read_text().splitlines()} if file.exists() else set()
    open_entries = [e for e in released if e not in confirmed and any(same(e, other) for other in ahead)]
    for entry in open_entries:
        print(f"[{version}] also under Unreleased of {ref}; is its change in this release?\n{entry}\n")
    if open_entries:
        print(f"{len(open_entries)} entries to confirm: remove what was not shipped, list the rest in {CONFIRMED}")
        return 1
    print(f"[{version}]: no unconfirmed entry is also under Unreleased of {ref}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
