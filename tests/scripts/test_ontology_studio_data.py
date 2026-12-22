"""Tests of the Ontology Studio's data generator (scripts/ontology_studio_data.py), standard
library only: the bundle is reproducible from its seed, the committed copy is up to date, and the
generated documents hold what the manifest says (the reference alignment's entities, the
deliberate modelling errors, the injected case errors and the curators' scenario). The engine's
reading of the same data is tested against the installed wheel in tests/python/test_ontology_studio.py
and through the WebAssembly module in tests/wasm/ontology_studio.mjs.
"""

from __future__ import annotations

import contextlib
import io
import json
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import ontology_studio_data as gen

ROOT = gen.ROOT

SUBJECT = re.compile(r"^(\S+)\n    a owl:Class", re.MULTILINE)


def expand(curie: str, prefixes: dict[str, str]) -> str:
    if curie.startswith("<"):
        return curie[1:-1]
    prefix, _, local = curie.partition(":")
    return prefixes[prefix] + local


class Generator(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.files = gen.generate()
        cls.manifest = json.loads(cls.files["bundle.json"])

    def test_the_committed_bundle_is_the_generators_output(self) -> None:
        self.assertEqual(gen.check(self.files, gen.OUT), [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(gen.main(["--check"]), 0)

    def test_a_seed_gives_the_same_bytes_and_another_seed_other_data(self) -> None:
        self.assertEqual(gen.generate(), self.files)
        other = gen.generate(seed=3)
        self.assertNotEqual(other["registry.ttl"], self.files["registry.ttl"])
        self.assertNotEqual(other["cases.ttl"], self.files["cases.ttl"])
        # The clinic's classes are the inventory's; the seed varies synonyms, the registry and the cases.
        self.assertEqual(SUBJECT.findall(other["clinic.ttl"]), SUBJECT.findall(self.files["clinic.ttl"]))

    def test_the_prng_is_splitmix64(self) -> None:
        # The first outputs of SplitMix64 for seed 0 (Vigna's reference implementation).
        r = gen.SplitMix64(0)
        self.assertEqual([r.next() for _ in range(3)], [0xE220A8397B1DCDAF, 0x6E789E6AA1B965F4, 0x06C45D188009454F])
        self.assertTrue(all(0 <= gen.SplitMix64(5).below(7) < 7 for _ in range(50)))

    def test_check_reports_changed_missing_and_extra_files(self) -> None:
        (ROOT / "build").mkdir(exist_ok=True)
        tmp = Path(tempfile.mkdtemp(prefix="test-studio-data-", dir=ROOT / "build"))
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        gen.write(self.files, tmp)
        self.assertEqual(gen.check(self.files, tmp), [])
        (tmp / "cases.ttl").write_text("changed", encoding="utf-8")
        (tmp / "shapes.ttl").unlink()
        (tmp / "notes.txt").write_text("extra", encoding="utf-8")
        problems = gen.check(self.files, tmp)
        self.assertEqual(len(problems), 3, problems)
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(gen.main(["--check", "--out", str(tmp)]), 1)

    def test_the_manifest_describes_the_files(self) -> None:
        m = self.manifest
        self.assertEqual((m["seed"], m["generator_version"]), (gen.DEFAULT_SEED, gen.GENERATOR_VERSION))
        self.assertEqual(sorted(m["files"].values()), sorted(n for n in self.files if n != "bundle.json"))
        import hashlib

        for name, digest in m["sha256"].items():
            self.assertEqual(hashlib.sha256(self.files[name].encode()).hexdigest(), digest, name)

    def test_the_reference_pairs_classes_of_both_ontologies(self) -> None:
        prefixes = self.manifest["prefixes"]
        clinic = {expand(s, prefixes) for s in SUBJECT.findall(self.files["clinic.ttl"])}
        registry = {expand(s, prefixes) for s in SUBJECT.findall(self.files["registry.ttl"])}
        classes = [r for r in self.manifest["reference"] if r["kind"] == "class"]
        self.assertGreater(len(classes), 250)
        for r in classes:
            self.assertIn(r["source"], clinic)
            self.assertIn(r["target"], registry)
        self.assertEqual(len({r["source"] for r in classes}), len(classes), "one-to-one")
        self.assertEqual(len({r["target"] for r in classes}), len(classes), "one-to-one")
        # Opaque registry codes: the alignment cannot read the answer off the IRIs.
        self.assertTrue(all(re.fullmatch(r"R\d{5}", r["target"].rsplit("/", 1)[1]) for r in classes))

    def test_the_errata_are_in_the_registry(self) -> None:
        text = self.files["registry.ttl"]
        prefixes = self.manifest["prefixes"]
        for erratum in self.manifest["errata"]:
            for s, _, o in erratum["wrong"]:
                block = text.split(gen.Turtle(prefixes).iri(s) + "\n", 1)[1].split("\n\n", 1)[0]
                self.assertIn(f"rdfs:subClassOf {gen.Turtle(prefixes).iri(o)}", block, erratum["id"])
        ids = sorted(e["id"] for e in self.manifest["errata"])
        self.assertEqual(ids, ["appendix", "shock-homonym", "tuberculosis"])
        # The homonym is no reference pair: the registry's "Shock" is an injury.
        shock = next(e for e in self.manifest["errata"] if e["id"] == "shock-homonym")
        self.assertNotIn(tuple(shock["classes"]), {(r["source"], r["target"]) for r in self.manifest["reference"]})

    def test_the_injected_case_errors_are_in_the_cases(self) -> None:
        cases = self.files["cases.ttl"]
        errors = self.manifest["data_errors"]
        kinds = {e["kind"] for e in errors}
        self.assertEqual(kinds, {k for k, _ in gen.CASE_ERRORS} | {"masked_anatomy_as_diagnosis"})
        blocks = {b.split("\n", 1)[0]: b for b in cases.split("\n\n")}
        for e in errors:
            block = blocks["c:" + e["case"].rsplit("/", 1)[1]]
            if e["kind"] == "missing_onset":
                self.assertNotIn("case:onset", block)
            elif e["kind"] == "bad_case_id":
                self.assertNotRegex(block, r'case:caseId "C-\d{4}"')
            elif e["kind"] == "invalid_date":
                self.assertRegex(block, r'"\d{4}-02-30"\^\^xsd:date')
            elif e["kind"] == "two_diagnoses":
                self.assertEqual(block.count("case:diagnosis"), 2)
            elif e["kind"] == "missing_patient":
                self.assertNotIn("case:patient", block)
            elif e["kind"] == "unknown_code":
                self.assertIn("case:diagnosis rd:R99999", block)
        self.assertEqual(cases.count("a case:Case"), gen.DEFAULT_CASES)

    def test_the_scenario_names_registry_triples(self) -> None:
        s = self.manifest["scenario"]
        registry = self.manifest["ontologies"]["registry"]["namespace"]
        for who in s["branches"]:
            for step in s[who]:
                for triple in step.get("remove", []) + step.get("add", []):
                    self.assertTrue(triple[0].startswith(registry) and triple[2].startswith(registry), triple)
                for c in step.get("accept", []):
                    self.assertEqual(c["curator"], who)
        self.assertEqual(sum(1 for who in s["branches"] for step in s[who] if step.get("revert_after_merge")), 1)

    def test_too_few_cases_are_refused(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            gen.main(["--cases", "10", "--out", str(ROOT / "build" / "never-written")])
        self.assertFalse((ROOT / "build" / "never-written").exists())


if __name__ == "__main__":
    unittest.main()
