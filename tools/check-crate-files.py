#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Every crate that can be published packs LICENSE and NOTICE, the repository's own
(Apache-2.0 section 4(a) and 4(d); OliviaDB/oliviadb#953). Reads the list `cargo package` packs."""

import json
import pathlib
import subprocess
import sys

root = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(
    subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"], cwd=root)
)
bad = []
crates = [p for p in meta["packages"] if p["publish"] != []]
for p in crates:
    packed = subprocess.check_output(
        ["cargo", "package", "--list", "--allow-dirty", "--locked", "-p", p["name"]], cwd=root, text=True
    ).split("\n")
    for f in ("LICENSE", "NOTICE"):
        copy = pathlib.Path(p["manifest_path"]).parent / f
        if f not in packed:
            bad.append(f"{p['name']}: the crate lacks {f}")
        elif copy.read_bytes() != (root / f).read_bytes():
            bad.append(f"{p['name']}: {f} differs from the repository's")
if bad or not crates:
    sys.exit("\n".join(bad) or "no publishable crate found")
print(f"{len(crates)} crates pack LICENSE and NOTICE")
