#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""tools/release-sbom.py on small packages made here: what each package declares and holds is in the
document, and nothing of the checkout or of a test (OliviaDB/oliviadb#1123)."""

import importlib.util
import io
import json
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

SCRIPT = pathlib.Path(__file__).with_name("release-sbom.py")
spec = importlib.util.spec_from_file_location("release_sbom", SCRIPT)
sbom = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sbom)

NOTICES = """Components (1):

bitflags 2.13.2 -- MIT/Apache-2.0 -- https://crates.io/crates/bitflags/2.13.2
    [1] LICENSE
"""
POM = """<project xmlns="http://maven.apache.org/POM/4.0.0"><groupId>g</groupId><artifactId>a</artifactId>
<version>1.0.0</version><dependencies>
<dependency><groupId>g</groupId><artifactId>run</artifactId><version>${project.version}</version></dependency>
<dependency><groupId>g</groupId><artifactId>tested</artifactId><version>2</version><scope>test</scope></dependency>
</dependencies></project>"""


def zipped(files):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for name, text in files.items():
            z.writestr(name, text)
    return out.getvalue()


def tarred(files):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as t:
        for name, text in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(text.encode())
            t.addfile(info, io.BytesIO(text.encode()))
    return out.getvalue()


def wheel(third_party=True):
    files = {
        "x-1.0.0.dist-info/METADATA": "Metadata-Version: 2.4\nName: x\nVersion: 1.0.0\nLicense-Expression: Apache-2.0\n"
        "Requires-Dist: httpx>=0.27\nRequires-Dist: pytest; extra == 'test'\n",
        "x/lib/libx.so": "elf",
    }
    if third_party:
        files["x-1.0.0.dist-info/licenses/THIRD_PARTY-native.md"] = NOTICES
    return zipped(files)


class ReleaseSbom(unittest.TestCase):
    def run_on(self, packages):
        with tempfile.TemporaryDirectory() as d:
            dist = pathlib.Path(d, "dist")
            dist.mkdir()
            for name, data in packages.items():
                (dist / name).write_bytes(data)
            out = pathlib.Path(d, "out.json")
            r = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(SCRIPT),
                    "--dist",
                    str(dist),
                    "--name",
                    "n",
                    "--tag",
                    "v1.0.0",
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            return r, json.loads(out.read_text()) if r.returncode == 0 else None

    def test_what_the_packages_declare_and_hold(self):
        npm = {
            "name": "@o/c",
            "version": "1.0.0",
            "license": "Apache-2.0",
            "dependencies": {"tslib": "^2"},
            "devDependencies": {"eslint": "10"},
        }
        crate = """[package]
name = "c"
version = "1.0.0"
license = "Apache-2.0"
[dependencies.serde]
version = "1"
[dev-dependencies.trybuild]
version = "1"
"""
        r, doc = self.run_on(
            {
                "x-1.0.0-py3-none-any.whl": wheel(),
                "o-c-1.0.0.tgz": tarred({"package/package.json": json.dumps(npm)}),
                "c-1.0.0.crate": tarred({"c-1.0.0/Cargo.toml": crate}),
                "a-1.0.0.jar": zipped({"META-INF/maven/g/a/pom.xml": POM}),
                "a-1.0.0-sources.jar": zipped({"A.java": "class A {}"}),
            }
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        names = {p["name"] for p in doc["packages"]}
        self.assertTrue(
            {"x", "@o/c", "c", "g:a", "httpx", "tslib", "serde", "g:run", "bitflags", "libx.so"} <= names, names
        )
        self.assertFalse(names & {"eslint", "trybuild", "g:tested"}, names)
        self.assertEqual(len(doc["documentDescribes"]), 5)
        by_id = {p["SPDXID"]: p for p in doc["packages"]}
        triples = {
            (by_id[r["spdxElementId"]]["name"], r["relationshipType"], by_id[r["relatedSpdxElement"]]["name"])
            for r in doc["relationships"]
        }
        for want in [
            ("x", "DEPENDS_ON", "httpx"),
            ("pytest", "OPTIONAL_DEPENDENCY_OF", "x"),
            ("x", "CONTAINS", "libx.so"),
            ("libx.so", "STATIC_LINK", "bitflags"),
        ]:
            self.assertIn(want, triples)
        run = next(p for p in doc["packages"] if p["name"] == "g:run")
        self.assertEqual(run["comment"], "declared: 1.0.0")

    def test_classifier_jars_have_package_urls_of_their_own(self):
        jar = zipped({"META-INF/maven/g/a/pom.xml": POM})
        r, doc = self.run_on(
            {"a-1.0.0.jar": jar, "a-1.0.0-slim.jar": jar, "a-1.0.0-linux-x86_64.jar": jar, "a-1.0.0-sources.jar": jar}
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        purls = [ref["referenceLocator"] for p in doc["packages"] if p["name"] == "g:a" for ref in p["externalRefs"]]
        base = "pkg:maven/g/a@1.0.0"
        self.assertEqual(
            sorted(purls),
            sorted([base, *(f"{base}?classifier={c}" for c in ("slim", "linux-x86_64", "sources"))]),
        )

    def test_versions_come_from_the_parent_the_pom_names(self):
        def parent(artifact, version):
            return (
                f"<project><artifactId>{artifact}</artifactId><version>1.0.0</version><packaging>pom</packaging>"
                "<dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>m</artifactId>"
                f"<version>{version}</version></dependency></dependencies></dependencyManagement></project>"
            )

        def child(parent_artifact):
            return (
                f"<project><parent><groupId>g</groupId><artifactId>{parent_artifact}</artifactId>"
                "<version>1.0.0</version></parent><artifactId>a</artifactId><dependencies><dependency>"
                "<groupId>g</groupId><artifactId>m</artifactId></dependency></dependencies></project>"
            )

        with tempfile.TemporaryDirectory() as d:
            pathlib.Path(d, "dli").mkdir()
            pathlib.Path(d, "pom.xml").write_text(parent("root", "1"))
            pathlib.Path(d, "dli", "pom.xml").write_text(parent("dli-parent", "2"))
            contexts = sbom.pom_contexts(pathlib.Path(d))
            for name, version in (("root", "1"), ("dli-parent", "2")):
                (dep,) = sbom.pom_metadata(child(name), contexts)["dependencies"]
                self.assertEqual(dep["requirement"], version)

    def test_a_native_library_without_its_list_of_crates_stops_the_release(self):
        r, _ = self.run_on({"x-1.0.0-py3-none-any.whl": wheel(third_party=False)})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no list of the crates", r.stderr)

    def test_licence_expressions(self):
        self.assertTrue(sbom.is_spdx("MIT OR (Apache-2.0 WITH LLVM-exception)"))
        for bad in ("MIT/Apache-2.0", "Proprietary", "\x1b[0mMIT"):
            self.assertFalse(sbom.is_spdx(bad))


if __name__ == "__main__":
    unittest.main()
