"""Self-tests of the scripts that refresh the vendored W3C test suites (scripts/vendor_w3c_*.py with
scripts/vendoring.py): a complete clone replaces its suites and nothing else, and after any other source
or an interruption at any point the vendored suites are as they were. Needs git, no network."""

from __future__ import annotations

import contextlib
import functools
import io
import os
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import vendor_w3c_jsonld
import vendor_w3c_rdf
import vendor_w3c_shacl
import vendor_w3c_sparql
import vendoring

REAL_ROOT = Path(__file__).resolve().parents[2]
CRLF = b"<s> <p> <o> .\r\n"


def test_list(*names: str) -> bytes:
    """A manifest in the style of the RDF and SPARQL suites with a test for every file."""
    text = "# <commented-out.nt>\n"
    for name in names:
        text += f'<#{name}> mf:name "{name}" ; rdfs:comment "Like <other.nt>, but shorter" ; mf:action <{name}> .\n'
    return text.encode()


# What a clone of each source repository holds: a small suite in every directory that is copied, and
# files that are not.
RDF_TESTS = {
    f"{suite}/{file}": data
    for repo, suite in vendor_w3c_rdf.SUITES
    if repo == "rdf-tests"
    for file, data in {
        "manifest.ttl": b"<> mf:include ( <eval/manifest.ttl> ) .\n" + test_list("a.nt"),
        "a.nt": CRLF,
        "eval/manifest.ttl": test_list("b.nt"),
        "eval/b.nt": b"<s> <p> <b> .\n",
    }.items()
}
RDF_CANON = {"tests/manifest.ttl": test_list("c.nq"), "tests/c.nq": b"<s> <p> <c> <g> .\n"}
JSONLD = {
    "tests/LICENSE.md": b"license\n",
    "tests/context.jsonld": b"{}",
    "tests/toRdf-manifest.jsonld": b'{"sequence":[{"input":"toRdf/a.jsonld","expect":"toRdf/a.nq"}]}',
    "tests/toRdf/a.jsonld": b'{"@context":"a-context.jsonld"}',
    "tests/toRdf/a-context.jsonld": b'{"@context":{}}',
    "tests/toRdf/a.nq": CRLF,
    "tests/fromRdf-manifest.jsonld": b'{"sequence":[{"input":"fromRdf/a.nq"}]}',
    "tests/fromRdf/a.nq": CRLF,
    "tests/compact-manifest.jsonld": b'{"sequence":[{"input":"compact/a.jsonld","context":"compact/c.jsonld"}]}',
    "tests/compact/a.jsonld": b"{}",
    "tests/compact/c.jsonld": b'{"@context":{}}',
}
SPARQL_SUITES = {
    "sparql10": vendor_w3c_sparql.SUITES_10,
    "sparql11": vendor_w3c_sparql.SUITES,
    "sparql12": vendor_w3c_sparql.SUITES_12,
}
SPARQL = {
    f"sparql/{version}/{suite}/{file}": data
    for version, suites in SPARQL_SUITES.items()
    for suite in suites
    for file, data in {
        "manifest.ttl": test_list("q.rq"),
        "q.rq": f"SELECT * {{ ?{suite.replace('-', '_')} ?p ?o }}\n".encode(),
    }.items()
}
for version in ("sparql10", "sparql12"):
    includes = "".join(f"  <{suite}/manifest.ttl>\n" for suite in SPARQL_SUITES[version])
    SPARQL[f"sparql/{version}/manifest.ttl"] = f"<> mf:include (\n{includes}) .\n".encode()
SPARQL["sparql/sparql10/LICENSE"] = b"license\n"
CORE = "data-shapes-test-suite/tests/core"
SHACL_SPARQL = "data-shapes-test-suite/tests/sparql"
SHACL = {
    f"{CORE}/manifest.ttl": b"<> mf:include <node/manifest.ttl> .\n",
    f"{CORE}/node/manifest.ttl": b"<> mf:include <and-001.ttl> .\n",
    f"{CORE}/node/and-001.ttl": b"<and-001> sht:dataGraph <and-001-data.ttl> ; sht:shapesGraph <> .\r\n",
    f"{CORE}/node/and-001-data.ttl": b"<s> a <C> .\n",
    f"{SHACL_SPARQL}/manifest.ttl": b"<> mf:include <node/manifest.ttl> .\n",
    f"{SHACL_SPARQL}/node/manifest.ttl": b"<> mf:include <sparql-001.ttl> .\n",
    f"{SHACL_SPARQL}/node/sparql-001.ttl": b"<sparql-001> sht:dataGraph <> ; sht:shapesGraph <> .\n",
}


class Refresh(unittest.TestCase):
    """Every script with a clone made here and a destination that holds old suites."""

    # Script, clones, and for every directory that it replaces where that is in which clone.
    SCRIPTS: tuple[tuple[ModuleType, list[dict[str, bytes]], dict[str, tuple[int, str]]], ...] = (
        (vendor_w3c_jsonld, [JSONLD], {"json-ld-api": (0, "tests/")}),
        (vendor_w3c_rdf, [RDF_TESTS, RDF_CANON], {"rdf-tests": (0, ""), "rdf-canon": (1, "")}),
        (
            vendor_w3c_sparql,
            [SPARQL],
            {version: (0, f"sparql/{version}/") for version in SPARQL_SUITES},
        ),
        (vendor_w3c_shacl, [SHACL], {"core": (0, f"{CORE}/"), "sparql": (0, f"{SHACL_SPARQL}/")}),
    )

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)  # git's objects are read-only
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        # Reading a clone starts git twice; the runs with one clone share what it said.
        patcher = mock.patch.object(vendoring, "Clone", functools.cache(vendoring.Clone))
        patcher.start()
        self.addCleanup(patcher.stop)

    def clone(self, name: str, files: dict[str, bytes]) -> Path:
        root = self.tmp / name
        for file, data in {**files, "README.md": b"not copied\n", "reports/index.html": b"nor this\n"}.items():
            (root / file).parent.mkdir(parents=True, exist_ok=True)
            (root / file).write_bytes(data)
        env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}
        identity = ["-c", "user.name=test", "-c", "user.email=test@example.org"]
        for command in (["init", "-q"], ["add", "-A"], [*identity, "commit", "-q", "-m", "tests"]):
            subprocess.run(["git", "-C", str(root), *command], env=env, check=True, capture_output=True)
        return root

    def destination(self, module: ModuleType, suites: list[str]) -> dict[str, bytes]:
        """Fills the script's destination with old suites and what lies beside them."""
        self.dest = self.tmp / f"{module.__name__}-data"
        old = {"LICENSE.md": b"license\n", ".gitattributes": b"* -text\n", "other/kept.ttl": b"other\n"}
        old |= {f"{suite}/{file}": b"previous\n" for suite in suites for file in ("fixture", "node/and-001.ttl")}
        for file, data in old.items():
            (self.dest / file).parent.mkdir(parents=True, exist_ok=True)
            (self.dest / file).write_bytes(data)
        patcher = mock.patch.object(module, "DEST", self.dest)
        patcher.start()
        self.addCleanup(patcher.stop)
        return old

    def content(self) -> dict[str, bytes]:
        return {f.relative_to(self.dest).as_posix(): f.read_bytes() for f in self.dest.rglob("*") if f.is_file()}

    def run_script(self, module: ModuleType, *sources: Path) -> str:
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(module.main([str(source) for source in sources]), 0)
        return out.getvalue()

    def test_a_complete_clone_replaces_its_suites_only(self) -> None:
        for module, clones, suites in self.SCRIPTS:
            with self.subTest(module.__name__):
                old = self.destination(module, list(suites))
                roots = [self.clone(f"{module.__name__}-{i}", files) for i, files in enumerate(clones)]
                out = self.run_script(module, *roots)
                new = {
                    f"{suite}/{file.removeprefix(below)}": data
                    for suite, (i, below) in suites.items()
                    for file, data in clones[i].items()
                    if file.startswith(below)
                }
                kept = {file: data for file, data in old.items() if file.split("/")[0] not in suites}
                self.assertEqual(self.content(), {**kept, **new})
                self.assertFalse((self.dest / vendoring.STAGING).exists())
                self.assertIn(f"copied {len(new)} files ({sum(map(len, new.values()))} bytes)", out)
                for root in roots:
                    head = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True)
                    self.assertIn(head.stdout.strip(), out)

    def test_another_or_an_incomplete_source_changes_nothing(self) -> None:
        for module, clones, suites in self.SCRIPTS:
            old = self.destination(module, list(suites))
            suffix, empty, first = "manifest.ttl", b"# nothing\n<> a mf:Manifest .\n", "manifest.ttl"
            # Which missing file is named depends on the system: one sorts capital letters first.
            if module is vendor_w3c_jsonld:
                suffix, empty = "-manifest.jsonld", b'{"sequence":[]}'
                first = r"(?:LICENSE\.md|compact-manifest\.jsonld)"
            elif module is vendor_w3c_sparql:
                first = r"(?:LICENSE|manifest\.ttl)"
            # A valid checkout of something else: this repository.
            with self.subTest(module.__name__, source="another repository"):
                with self.assertRaisesRegex(SystemExit, f"{first} is missing.*Nothing was changed"):
                    self.run_script(module, *[REAL_ROOT] * len(clones))
                self.assertEqual(self.content(), old)
            roots = [self.clone(f"{module.__name__}-{i}", files) for i, files in enumerate(clones)]
            below = [file for file in clones[-1] if file.count("/") == min(f.count("/") for f in clones[-1])]
            manifest = roots[-1] / next(file for file in below if file.endswith(suffix))
            tests = sorted(file for file in clones[-1] if not file.endswith(suffix))
            named = roots[-1] / tests[0]
            for what, file, data, reason in (
                ("no manifest", manifest, None, f"{manifest.name} is missing"),
                ("a manifest without tests", manifest, empty, "names no test"),
                ("a file that a manifest names is missing", named, None, f"{named.name} is missing"),
                ("an edited file", named, b"edited\n", f"{named.name} differs from commit"),
                ("other line endings", named, named.read_bytes().replace(b"\n", b"\r\n"), "converted by core.autocrlf"),
            ):
                with self.subTest(module.__name__, source=what):
                    before = file.read_bytes()
                    file.unlink()
                    if data is not None:
                        file.write_bytes(data)
                    with self.assertRaisesRegex(SystemExit, f"{reason}.*Nothing was changed"):
                        self.run_script(module, *roots)
                    file.write_bytes(before)
                    self.assertEqual(self.content(), old)

    def test_the_source_must_be_the_top_of_a_clone(self) -> None:
        old = self.destination(vendor_w3c_shacl, ["core", "sparql"])
        root = self.clone("data-shapes", SHACL)
        plain = self.tmp / "plain"
        plain.mkdir()
        environment = mock.patch.dict(os.environ, {"GIT_CEILING_DIRECTORIES": str(self.tmp)})
        for source, reason in ((plain, "is not a git clone"), (root / CORE, "a part of"), (root / "x", "not a git")):
            with self.subTest(source=source), environment, self.assertRaisesRegex(SystemExit, reason):
                self.run_script(vendor_w3c_shacl, source)
            self.assertEqual(self.content(), old)

    def test_an_interruption_at_any_point_changes_nothing(self) -> None:
        old = self.destination(vendor_w3c_rdf, ["rdf-tests", "rdf-canon"])
        roots = [self.clone("rdf-tests", RDF_TESTS), self.clone("rdf-canon", RDF_CANON)]
        copyfile, rename = vendoring.shutil.copyfile, Path.rename

        def failing_once(call: Callable[..., object], after: int, error: BaseException) -> Callable[..., object]:
            effects = iter([None] * after + [error])

            def effect(*args: object) -> object:
                if (problem := next(effects, None)) is not None:
                    raise problem
                return call(*args)

            return effect

        files = len(RDF_TESTS) + len(RDF_CANON)
        for calls in (0, 1, files // 2, files - 1):
            for error in (OSError("no space left"), KeyboardInterrupt()):
                with self.subTest(copied=calls, error=error):
                    copying = failing_once(copyfile, calls, error)
                    with mock.patch.object(vendoring.shutil, "copyfile", copying), self.assertRaises(type(error)):
                        self.run_script(vendor_w3c_rdf, *roots)
                    self.assertEqual(self.content(), old)
        # Two old suites move away and two new ones to their places: whichever move fails is undone.
        for calls in range(4):
            with self.subTest(moved=calls):
                moving = failing_once(rename, calls, PermissionError("in use"))
                with mock.patch.object(Path, "rename", moving), self.assertRaises(PermissionError):
                    self.run_script(vendor_w3c_rdf, *roots)
                self.assertEqual(self.content(), old)
        self.run_script(vendor_w3c_rdf, *roots)
        self.assertNotEqual(self.content(), old)

    def test_old_suites_that_cannot_be_moved_back_are_kept(self) -> None:
        old = self.destination(vendor_w3c_shacl, ["core"])
        root = self.clone("data-shapes", SHACL)
        rename = Path.rename

        def stuck(source: Path, target: Path) -> Path:
            if target.parent == self.dest:
                raise PermissionError("in use")
            return rename(source, target)

        with mock.patch.object(Path, "rename", stuck), self.assertRaises(PermissionError):
            self.run_script(vendor_w3c_shacl, root)
        kept = self.dest / vendoring.STAGING / "old" / "core"
        self.assertEqual((kept / "fixture").read_bytes(), old["core/fixture"])
        with self.assertRaisesRegex(SystemExit, "left from a run that was killed"):
            self.run_script(vendor_w3c_shacl, root)
        self.assertTrue(kept.is_dir())


class VendoredSuites(unittest.TestCase):
    def test_the_vendored_suites_are_complete(self) -> None:
        # The manifests in the repository name exactly the files that are there.
        def files(directory: Path) -> set[Path]:
            return {file for file in directory.rglob("*") if file.is_file()}

        jsonld = vendor_w3c_jsonld.DEST / "json-ld-api"
        self.assertEqual(vendor_w3c_jsonld.inventory(jsonld), files(jsonld))
        rdf = {name: vendor_w3c_rdf.DEST / name for name in ("rdf-tests", "rdf-canon")}
        self.assertEqual(vendor_w3c_rdf.inventory(rdf), {name: files(path) for name, path in rdf.items()})
        sparql = vendor_w3c_sparql.DEST / "sparql11"
        self.assertEqual(vendor_w3c_sparql.inventory(sparql), files(sparql))
        sparql = vendor_w3c_sparql.DEST / "sparql10"
        self.assertEqual(vendor_w3c_sparql.inventory_10(sparql), files(sparql))
        sparql = vendor_w3c_sparql.DEST / "sparql12"
        self.assertEqual(vendor_w3c_sparql.inventory_all(sparql, vendor_w3c_sparql.SUITES_12), files(sparql))
        shacl = vendor_w3c_shacl.DEST
        named = {
            file for part in vendor_w3c_shacl.PARTS for file in vendor_w3c_shacl.files_of(shacl / part / "manifest.ttl")
        }
        self.assertEqual(
            named | {shacl / vendor_w3c_shacl.UNLISTED},
            {f for part in vendor_w3c_shacl.PARTS for f in files(shacl / part)},
        )


if __name__ == "__main__":
    unittest.main()
