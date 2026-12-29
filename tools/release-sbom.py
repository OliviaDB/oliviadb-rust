#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""The release SBOM: an SPDX 2.3 JSON document of what the release's packages are
(OliviaDB/oliviadb#1123). It is read from the built packages in dist/, never from the checkout:
for each wheel, sdist, npm tarball, crate, jar and plugin zip

* the package with its file name and the SHA-256 and SHA-1 of the file,
* the runtime dependencies its own metadata declares (METADATA, package.json, pom.xml,
  Cargo.toml); test and development dependencies are not listed,
* the native libraries inside it, with their checksums, and the crates linked into them, as the
  package's own list of them says (THIRD_PARTY*),
* the jars inside a plugin zip.

  python3 tools/release-sbom.py --dist dist --name oliviadb-python --tag v0.7.1 --output FILE

The same file in the four client repositories. Needs Python 3.11 and nothing else.
"""

import argparse
import datetime
import email.parser
import hashlib
import io
import json
import pathlib
import re
import sys
import tarfile
import uuid
import xml.etree.ElementTree as ET
import zipfile

import tomllib

# The SPDX licence and exception identifiers a licence may name. Another one stops the release
# until it is looked up on https://spdx.org/licenses/ and added here.
LICENSES = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "BUSL-1.1",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "OpenSSL",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Unlicense",
    "Zlib",
}
EXCEPTIONS = {"LLVM-exception"}
TOKEN = re.compile(r"\s*(\(|\)|[A-Za-z0-9.+-]+)")
# The names a pom gives its licence.
POM_LICENSES = {"apache license, version 2.0": "Apache-2.0", "apache-2.0": "Apache-2.0"}
NATIVE = re.compile(r"\.(so|dylib|dll|node|jnilib)$")
THIRD_PARTY = re.compile(r"(^|/)THIRD_PARTY[^/]*\.(md|txt)$", re.I)
CRATE_LINE = re.compile(r"^([A-Za-z0-9_-]+) (\d[^ ]*) -- (.+?) -- https://crates\.io/crates/\S+$", re.M)


def is_spdx(text):
    """Whether `text` is an SPDX licence expression (SPDX 2.3, annex D) over the identifiers above."""
    tokens, at = [], 0
    while at < len(text):
        m = TOKEN.match(text, at)
        if not m:
            return False
        tokens.append(m.group(1))
        at = m.end()

    def expr(i):
        i = factor(i)
        while i is not None and i < len(tokens) and tokens[i] in ("AND", "OR"):
            i = factor(i + 1)
        return i

    def factor(i):
        if i >= len(tokens):
            return None
        if tokens[i] == "(":
            i = expr(i + 1)
            return i + 1 if i is not None and i < len(tokens) and tokens[i] == ")" else None
        if tokens[i].removesuffix("+") not in LICENSES:
            return None
        if i + 1 < len(tokens) and tokens[i + 1] == "WITH":
            return i + 3 if i + 2 < len(tokens) and tokens[i + 2] in EXCEPTIONS else None
        return i + 1

    return expr(0) == len(tokens)


def digests(data):
    return [
        {"algorithm": "SHA256", "checksumValue": hashlib.sha256(data).hexdigest()},
        {"algorithm": "SHA1", "checksumValue": hashlib.sha1(data).hexdigest()},
    ]


# ---- reading the packages ----


def members(path, data):
    """{name: bytes} of an archive's regular files."""
    if path.name.endswith((".tar.gz", ".tgz", ".crate")):
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as t:
            return {m.name: t.extractfile(m).read() for m in t.getmembers() if m.isfile()}
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        return {n: z.read(n) for n in z.namelist() if not n.endswith("/")}


def dep(name, requirement, kind, purl):
    """kind: runtime, optional or provided."""
    return {"name": name, "requirement": requirement, "kind": kind, "purl": purl}


def python_metadata(text):
    m = email.parser.Parser().parsestr(text)
    deps = []
    for line in m.get_all("Requires-Dist") or []:
        spec, _, marker = line.partition(";")
        found = re.match(r"\s*([A-Za-z0-9._-]+)\s*(\[[^\]]*\])?\s*(.*)", spec)
        name = found.group(1)
        requirement = found.group(3).strip().strip("()")
        kind = "optional" if "extra ==" in marker else "runtime"
        deps.append(dep(name, requirement, kind, f"pkg:pypi/{name.lower().replace('_', '-')}"))
    return {
        "name": m["Name"],
        "version": m["Version"],
        "license": m.get("License-Expression") or m.get("License") or "",
        "purl": f"pkg:pypi/{m['Name'].lower()}@{m['Version']}",
        "dependencies": deps,
    }


def npm_metadata(text):
    p = json.loads(text)
    deps = []
    optional_peers = {n for n, v in p.get("peerDependenciesMeta", {}).items() if v.get("optional")}
    for field, kind in (
        ("dependencies", "runtime"),
        ("optionalDependencies", "optional"),
        ("peerDependencies", "provided"),
    ):
        for name, requirement in p.get(field, {}).items():
            k = "optional" if field == "peerDependencies" and name in optional_peers else kind
            deps.append(dep(name, requirement, k, f"pkg:npm/{name.replace('@', '%40')}"))
    return {
        "name": p["name"],
        "version": p["version"],
        "license": p.get("license", ""),
        "purl": f"pkg:npm/{p['name'].replace('@', '%40')}@{p['version']}",
        "dependencies": deps,
    }


def crate_metadata(text):
    c = tomllib.loads(text)
    p = c["package"]
    deps = []
    tables = [c, *c.get("target", {}).values()]
    for table in tables:
        for field in ("dependencies", "build-dependencies"):
            for key, v in table.get(field, {}).items():
                v = {"version": v} if isinstance(v, str) else v
                name = v.get("package", key)
                kind = "optional" if v.get("optional") else "runtime"
                deps.append(dep(name, v.get("version", ""), kind, f"pkg:cargo/{name}"))
    return {
        "name": p["name"],
        "version": p["version"],
        "license": p.get("license", ""),
        "purl": f"pkg:cargo/{p['name']}@{p['version']}",
        "dependencies": deps,
    }


def pom_tree(text):
    root = ET.fromstring(text)
    for e in root.iter():
        e.tag = e.tag.rsplit("}", 1)[-1]
    return root


def pom_context(root_pom):
    """(properties, {group:artifact: version} of dependencyManagement) of the repository's parent
    pom: a jar carries its own pom, which leaves versions to the parent."""
    if not root_pom.is_file():
        return {}, {}
    r = pom_tree(root_pom.read_bytes())
    properties = {e.tag: (e.text or "").strip() for e in r.findall("properties/*")}
    properties["project.version"] = r.findtext("version", "").strip()
    managed = {
        f"{d.findtext('groupId')}:{d.findtext('artifactId')}": d.findtext("version", "")
        for d in r.findall("dependencyManagement/dependencies/dependency")
    }
    return properties, managed


def pom_contexts(root):
    """pom_context of the root pom and of each parent pom one level below it, by artifact id; "" is
    the root's."""
    contexts = {"": pom_context(root / "pom.xml")}
    for pom in [root / "pom.xml", *sorted(root.glob("*/pom.xml"))]:
        if pom.is_file():
            r = pom_tree(pom.read_bytes())
            if r.findtext("packaging") == "pom":
                contexts[r.findtext("artifactId")] = pom_context(pom)
    return contexts


def pom_metadata(text, contexts):
    r = pom_tree(text)
    context = contexts.get(r.findtext("parent/artifactId", ""), contexts[""])
    properties, managed = dict(context[0]), dict(context[1])
    group = r.findtext("groupId") or r.findtext("parent/groupId")
    artifact = r.findtext("artifactId")
    version = r.findtext("version") or r.findtext("parent/version")
    properties.update({e.tag: (e.text or "").strip() for e in r.findall("properties/*")})
    properties["project.version"] = version
    properties["project.groupId"] = group

    def resolve(s):
        for _ in range(5):
            s = re.sub(r"\$\{([^}]+)\}", lambda m: properties.get(m.group(1), m.group(0)), s)
        return s.strip()

    for d in r.findall("dependencyManagement/dependencies/dependency"):
        managed[f"{d.findtext('groupId')}:{d.findtext('artifactId')}"] = d.findtext("version", "")
    deps = []
    for d in r.findall("dependencies/dependency"):
        scope = d.findtext("scope", "compile").strip()
        if scope in ("test", "system", "import"):
            continue
        g, a = resolve(d.findtext("groupId")), resolve(d.findtext("artifactId"))
        requirement = resolve(d.findtext("version") or managed.get(f"{g}:{a}", ""))
        kind = (
            "optional"
            if d.findtext("optional", "").strip() == "true"
            else "provided"
            if scope == "provided"
            else "runtime"
        )
        deps.append(dep(f"{g}:{a}", "" if "${" in requirement else requirement, kind, f"pkg:maven/{g}/{a}"))
    licence = (r.findtext("licenses/license/name") or "Apache License, Version 2.0").strip()
    return {
        "name": f"{group}:{artifact}",
        "version": version,
        "license": POM_LICENSES.get(licence.lower(), licence),
        "purl": f"pkg:maven/{group}/{artifact}@{version}",
        "dependencies": deps,
    }


def pom_of_jar(files, file_name):
    """The pom.xml a Maven jar carries for itself (META-INF/maven/G/A/pom.xml)."""
    poms = [n for n in files if re.fullmatch(r"META-INF/maven/[^/]+/[^/]+/pom\.xml", n)]
    own = [n for n in poms if file_name.startswith(n.split("/")[-2] + "-")]
    # A shaded jar carries the poms of what it holds: the longest artifact id that fits the name.
    return files[max(own, key=len)] if own else None


def read(path, context, jars):
    """One file of dist/ as {metadata..., file, data, natives, crates, contains}. A sources or
    javadoc jar takes the metadata of its jar, without dependencies."""
    data = path.read_bytes()
    files = members(path, data)
    name = path.name
    inner = []
    if name.endswith(".whl"):
        meta = python_metadata(
            next(v for n, v in files.items() if re.fullmatch(r"[^/]+\.dist-info/METADATA", n)).decode()
        )
    elif name.endswith(".tar.gz"):
        meta = python_metadata(next(v for n, v in files.items() if re.fullmatch(r"[^/]+/PKG-INFO", n)).decode())
    elif name.endswith(".tgz"):
        meta = npm_metadata(files["package/package.json"])
    elif name.endswith(".crate"):
        meta = crate_metadata(next(v for n, v in files.items() if re.fullmatch(r"[^/]+/Cargo\.toml", n)).decode())
    elif name.endswith(".jar"):
        classifier = re.search(r"-(sources|javadoc)\.jar$", name)
        base = name[: classifier.start()] + ".jar" if classifier else name
        if classifier and base in jars:
            meta = dict(jars[base], dependencies=[], comment=f"the {classifier.group(1)} jar")
            meta["purl"] = f"{meta['purl']}?classifier={classifier.group(1)}"
        else:
            pom = pom_of_jar(files, name)
            if pom is None:
                sys.exit(f"release-sbom: {name} carries no META-INF/maven/.../pom.xml of its own")
            meta = pom_metadata(pom, context)
            jars[name] = meta
            # A platform or slim jar: the same pom as the main jar, a package URL of its own.
            stem, main_stem = name[: -len(".jar")], f"{meta['name'].split(':')[1]}-{meta['version']}"
            if stem.startswith(main_stem + "-"):
                meta = dict(meta, purl=f"{meta['purl']}?classifier={stem[len(main_stem) + 1 :]}")
    elif name.endswith(".zip"):
        for n, v in sorted(files.items()):
            if n.endswith(".jar"):
                part = members(pathlib.Path(n), v)
                props = [w for m, w in part.items() if re.fullmatch(r"META-INF/maven/[^/]+/[^/]+/pom\.properties", m)]
                p = (
                    dict(line.split("=", 1) for line in props[0].decode().splitlines() if "=" in line)
                    if len(props) == 1
                    else {}
                )
                coordinates = f"{p['groupId']}:{p['artifactId']}" if p else pathlib.PurePosixPath(n).name
                inner.append(
                    {
                        "name": coordinates,
                        "version": p.get("version", ""),
                        "file": n,
                        "data": v,
                        "purl": f"pkg:maven/{p['groupId']}/{p['artifactId']}@{p['version']}" if p else "",
                    }
                )
        stem = re.fullmatch(r"(.+?)-(\d[^-]*(?:-SNAPSHOT)?)-plugin\.zip", name)
        meta = {
            "name": name,
            "version": stem.group(2) if stem else "",
            "license": "",
            "purl": "",
            "dependencies": [],
            "comment": "a plugin archive: the jars it holds",
        }
    else:
        sys.exit(f"release-sbom: {name}: not a wheel, sdist, npm tarball, crate, jar or plugin zip")
    natives = {n: v for n, v in files.items() if NATIVE.search(n)}
    crates = {}
    for n, v in files.items():
        if THIRD_PARTY.search(n):
            for crate, version, licence in CRATE_LINE.findall(v.decode("utf-8", "replace")):
                crates[(crate, version)] = licence.replace("/", " OR ")
    return {**meta, "file": name, "data": data, "natives": natives, "crates": crates, "contains": inner}


# ---- the document ----


def build(packages_read, name, tag):
    packages, rels, describes = [], [], []
    ids = {}

    def package(key, body):
        if key not in ids:
            ids[key] = f"SPDXRef-Package-{len(ids) + 1}"
            p = {
                "SPDXID": ids[key],
                "downloadLocation": "NOASSERTION",
                "filesAnalyzed": False,
                "licenseConcluded": "NOASSERTION",
                "licenseDeclared": "NOASSERTION",
                "copyrightText": "NOASSERTION",
            }
            p.update({k: v for k, v in body.items() if v != ""})
            packages.append(p)
        return ids[key]

    def external(purl):
        return (
            [{"referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl", "referenceLocator": purl}]
            if purl
            else ""
        )

    def relate(a, kind, b):
        r = {"spdxElementId": a, "relationshipType": kind, "relatedSpdxElement": b}
        if r not in rels:
            rels.append(r)

    for a in packages_read:
        me = package(
            ("artifact", a["file"]),
            {
                "name": a["name"],
                "versionInfo": a["version"],
                "packageFileName": a["file"],
                "checksums": digests(a["data"]),
                "licenseDeclared": a["license"] or "NOASSERTION",
                "externalRefs": external(a["purl"]),
                "comment": a.get("comment", ""),
            },
        )
        describes.append(me)
        for d in a["dependencies"]:
            said = f"declared: {d['requirement']}" if d["requirement"] else ""
            other = package(
                ("dependency", d["name"], d["requirement"]),
                {
                    "name": d["name"],
                    "comment": said,
                    "externalRefs": external(d["purl"]),
                },
            )
            if d["kind"] == "runtime":
                relate(me, "DEPENDS_ON", other)
            else:
                relate(other, "OPTIONAL_DEPENDENCY_OF" if d["kind"] == "optional" else "PROVIDED_DEPENDENCY_OF", me)
        for part in a["contains"]:
            other = package(
                ("contained", part["file"], part["version"]),
                {
                    "name": part["name"],
                    "versionInfo": part["version"],
                    "packageFileName": part["file"],
                    "checksums": digests(part["data"]),
                    "externalRefs": external(part["purl"]),
                },
            )
            relate(me, "CONTAINS", other)
        libraries = []
        for member, data in sorted(a["natives"].items()):
            # A package of its own, not a file: SPDX lets a package list files only when all
            # its files are analyzed.
            library = package(
                ("native", a["file"], member),
                {
                    "name": member.rsplit("/", 1)[-1],
                    "packageFileName": f"{a['file']}/{member}",
                    "checksums": digests(data),
                    "licenseDeclared": "Apache-2.0",
                    "comment": "a native library built by the OliviaDB release of the same version",
                },
            )
            relate(me, "CONTAINS", library)
            libraries.append(library)
        for (crate, version), licence in sorted(a["crates"].items()):
            other = package(
                ("crate", crate, version),
                {
                    "name": crate,
                    "versionInfo": version,
                    "licenseDeclared": licence,
                    "downloadLocation": f"https://crates.io/api/v1/crates/{crate}/{version}/download",
                    "externalRefs": external(f"pkg:cargo/{crate}@{version}"),
                },
            )
            for library in libraries:
                relate(library, "STATIC_LINK", other)
    version = tag.removeprefix("v")
    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": f"{name} {version}",
        "documentNamespace": f"https://olivia-db.com/spdx/{name}-{version}-{uuid.uuid4()}",
        "creationInfo": {
            "created": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "creators": [f"Tool: oliviadb-client-sbom-{version}"],
        },
        "documentDescribes": describes,
        "packages": packages,
        "relationships": rels,
    }


def check(doc, packages_read):
    """What must hold of a release's document."""
    bad = []
    if not packages_read:
        bad.append("no packages")
    for a in packages_read:
        if a["natives"] and not a["crates"]:
            bad.append(f"{a['file']} carries native libraries and no list of the crates linked into them")
        if a["contains"] == [] and a["file"].endswith(".zip"):
            bad.append(f"{a['file']} holds no jar")
    for p in doc["packages"]:
        if p["licenseDeclared"] != "NOASSERTION" and not is_spdx(p["licenseDeclared"]):
            bad.append(f"{p['name']}: licenseDeclared {p['licenseDeclared']!r} is not an SPDX expression")
    if "\x1b" in json.dumps(doc) or "\\u001b" in json.dumps(doc):
        bad.append("a terminal colour code is in the document")
    return bad


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dist", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--output", required=True)
    a = ap.parse_args()
    paths = sorted(
        p
        for p in pathlib.Path(a.dist).iterdir()
        if p.name.endswith((".whl", ".tar.gz", ".tgz", ".crate", ".jar", ".zip"))
    )
    context = pom_contexts(pathlib.Path(__file__).resolve().parent.parent)
    jars = {}
    # A jar before its -sources and -javadoc jars.
    paths.sort(key=lambda p: (bool(re.search(r"-(sources|javadoc)\.jar$", p.name)), p.name))
    packages_read = [read(p, context, jars) for p in paths]
    doc = build(packages_read, a.name, a.tag)
    bad = check(doc, packages_read)
    if bad:
        sys.exit("release-sbom: " + "; ".join(bad))
    pathlib.Path(a.output).write_text(json.dumps(doc, indent=1) + "\n")
    print(
        f"release-sbom: {a.output}: {len(doc['documentDescribes'])} packages of the release, "
        f"{len(doc['packages'])} entries, {sum(len(p['natives']) for p in packages_read)} native libraries"
    )


if __name__ == "__main__":
    main()
