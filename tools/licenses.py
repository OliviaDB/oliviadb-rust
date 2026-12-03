#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Third-party licence check of the SDK: every crate it depends on (all features, every
target) must carry a licence that may be distributed with an Apache-2.0 library, a
permissive one (or an SPDX expression that can be met with those).

  python3 tools/licenses.py
"""
import json, re, subprocess, sys, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
OK = {
    "MIT", "MIT-0", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
    "ISC", "Zlib", "0BSD", "CC0-1.0", "Unlicense", "Unicode-3.0", "Unicode-DFS-2016", "BSL-1.0",
    "CDLA-Permissive-2.0",
}


def satisfiable(expr):
    """Whether an SPDX expression (AND, OR, WITH, parentheses, '/' as OR) can be met with OK."""
    toks = re.findall(r"\(|\)|[A-Za-z0-9.+-]+(?: WITH [A-Za-z0-9.+-]+)?", expr.replace("/", " OR "))
    pos = 0

    def atom():
        nonlocal pos
        t = toks[pos]
        pos += 1
        if t == "(":
            v = orx()
            pos += 1
            return v
        return t in OK

    def andx():
        nonlocal pos
        v = atom()
        while pos < len(toks) and toks[pos] == "AND":
            pos += 1
            v = atom() and v
        return v

    def orx():
        nonlocal pos
        v = andx()
        while pos < len(toks) and toks[pos] == "OR":
            pos += 1
            v = andx() or v
        return v

    return orx()


def main():
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"], cwd=ROOT))
    bad, n = [], 0
    for p in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        if p["source"] is None:
            continue
        n += 1
        lic = p.get("license") or "NONE"
        if lic == "NONE" or not satisfiable(lic):
            bad.append(f"crate {p['name']} {p['version']}: {lic}")
    if bad:
        print("licence check FAILED:\n  " + "\n  ".join(bad))
        sys.exit(1)
    print(f"licence check ok: {n} crates")


if __name__ == "__main__":
    main()
