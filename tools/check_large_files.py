#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Fail when any git-tracked file exceeds the size limit (default 2 MiB), except a short allow list."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

MAX_BYTES = 2 * 1024 * 1024

# Justified tracked files larger than MAX_BYTES (repo-relative POSIX paths). Keep short.
ALLOW: frozenset[str] = frozenset()


def tracked_files(root: Path) -> list[str]:
    out = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z"])
    return [p.decode("utf-8", errors="surrogateescape") for p in out.split(b"\0") if p]


def check_repo(
    root: Path,
    max_bytes: int = MAX_BYTES,
    allow: frozenset[str] = ALLOW,
) -> tuple[list[tuple[str, int]], list[str]]:
    oversized: list[tuple[str, int]] = []
    seen_allowed: set[str] = set()
    for rel in tracked_files(root):
        path = root / rel
        if path.is_symlink() or not path.is_file():
            continue
        size = os.path.getsize(path)
        if size > max_bytes:
            if rel in allow:
                seen_allowed.add(rel)
            else:
                oversized.append((rel, size))
    stale = sorted(allow - seen_allowed)
    oversized.sort(key=lambda item: (-item[1], item[0]))
    return oversized, stale


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="git repository root (default: parent of tools/)",
    )
    parser.add_argument(
        "--max-bytes",
        type=int,
        default=MAX_BYTES,
        help=f"maximum allowed tracked file size in bytes (default: {MAX_BYTES})",
    )
    parser.add_argument(
        "--allow",
        action="append",
        default=[],
        help="additional repo-relative path to allow (repeatable)",
    )
    args = parser.parse_args(argv)
    allow = ALLOW | frozenset(args.allow)
    oversized, stale = check_repo(args.root, args.max_bytes, allow)
    if oversized:
        print(
            f"tracked files above {args.max_bytes} bytes ({args.max_bytes / (1024 * 1024):.1f} MiB):",
            file=sys.stderr,
        )
        for rel, size in oversized:
            print(f"  {rel}: {size} bytes ({size / (1024 * 1024):.2f} MiB)", file=sys.stderr)
        print("remove the file or add it to ALLOW in tools/check_large_files.py if justified", file=sys.stderr)
    if stale:
        print("stale ALLOW entries in tools/check_large_files.py (missing or within limit):", file=sys.stderr)
        for rel in stale:
            print(f"  {rel}", file=sys.stderr)
    if oversized or stale:
        return 1
    print(f"large files: ok (all tracked files <= {args.max_bytes} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
