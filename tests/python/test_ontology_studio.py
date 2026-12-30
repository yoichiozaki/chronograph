"""The Ontology Studio's bundled data (site/demo/ontology/data, written by
scripts/ontology_studio_data.py) read by the installed package, independently of the page's
JavaScript: the deliberate modelling errors make exactly their classes unsatisfiable, the exact
repair removes exactly their correspondences, the validator finds exactly the injected case errors
once the alignment connects the registry's codes, the curators' scenario merges with one
conflict and one semantic conflict, and SPARQL agrees with SHACL. Other seeds of the generator
keep the same story.
"""

from __future__ import annotations

import importlib.util
import json
import re
import sys
import unittest
from pathlib import Path
from typing import Any

import chronograph as cg
from chronograph import ontology, rdf, shacl, sparql

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / "site" / "demo" / "ontology" / "data"
SH = shacl.SH
DIAGNOSIS = "http://cases.example/ns#diagnosis"
SOURCE = "http://cases.example/ns#source"
ONSET = "http://cases.example/ns#onset"
EQ = rdf.OWL + "equivalentClass"


def generator() -> Any:
    """The data generator, loaded from the checkout's scripts directory."""
    name = "ontology_studio_data"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "ontology_studio_data.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module  # dataclasses look their module up while the file runs
    spec.loader.exec_module(module)
    return module


class Bundle:
    """One generated bundle read with the Python API, as the studio reads it in the browser."""

    def __init__(self, files: dict[str, str]) -> None:
        self.m = json.loads(files["bundle.json"])
        text = {name: files[file] for name, file in self.m["files"].items()}
        self.clinic = rdf.parse(text["clinic"], "turtle", message="clinic")
        self.registry = rdf.parse(text["registry"], "turtle", message="registry")
        self.shapes = shacl.Shapes(text["shapes"])
        g = self.clinic.branch()
        rdf.load_into(g, text["clinic"] + "\n" + text["cases"], "turtle")
        self.cases = g.commit("case reports")
        self.found = ontology.align(self.clinic, self.registry)
        self.reference = [
            ontology.Correspondence(r["source"], r["target"], r["relation"], 1.0, r["kind"], "reference")
            for r in self.m["reference"]
        ]
        self.integrated = ontology.integrate(self.cases, self.registry, self.found, repair=False, provenance="aligner")
        self.errata = sorted(c for e in self.m["errata"] for c in (*e["classes"], *e["dependents"]))

    def violating(self, v: shacl.Validator) -> set[str]:
        return {r.focus_node for r in v.results if r.severity == shacl.VIOLATION}

    def injected(self, *, masked: bool) -> set[str]:
        return {e["focus"] for e in self.m["data_errors"] if masked or e["kind"] != "masked_anatomy_as_diagnosis"}


def check_story(test: unittest.TestCase, b: Bundle) -> None:
    """The claims of the studio's documentation that hold for every seed."""
    for sources in (b.clinic, b.registry):
        test.assertEqual(ontology.reasoner(sources).unsatisfiable_classes(), [])
    pairs = {(c.source, c.target) for c in b.found}
    reference = {(r.source, r.target) for r in b.reference}
    homonym = next(tuple(e["classes"]) for e in b.m["errata"] if e["id"] == "shock-homonym")
    test.assertIn(homonym, pairs)
    test.assertLessEqual(len(pairs - reference), 3, sorted(pairs - reference))
    scores = ontology.evaluate(b.found, b.reference)
    test.assertGreater(scores.precision, 0.98)
    test.assertGreater(scores.recall, 0.9)
    r = ontology.reasoner(b.integrated.snapshot)
    test.assertEqual(r.unsatisfiable_classes(), b.errata)
    invalid = {e["focus"] for e in b.m["data_errors"] if e["kind"] == "invalid_date"}
    dates = {o for s, p, o in rdf.triples(b.cases) if s in invalid and p == ONSET}
    test.assertEqual(r.inconsistencies(), [("dt-not-type", (d, rdf.XSD + "date")) for d in sorted(dates)])
    fix = ontology.repair(b.clinic, b.registry, b.found)
    test.assertEqual((fix.method, fix.optimal), ("exact", True))
    removed = sorted((x.correspondence.source, x.correspondence.target) for x in fix.removed)
    test.assertEqual(removed, sorted(tuple(e["classes"]) for e in b.m["errata"]))
    v = shacl.validator(b.integrated.snapshot, b.shapes)
    test.assertEqual(b.violating(v), b.injected(masked=False))


class BundledData(unittest.TestCase):
    b: Bundle

    @classmethod
    def setUpClass(cls) -> None:
        files = {p.name: p.read_text(encoding="utf-8") for p in DATA.iterdir()}
        cls.b = Bundle(files)

    def test_the_committed_bundle_tells_the_documented_story(self) -> None:
        check_story(self, self.b)

    def test_derivations_name_the_wrong_axioms_and_the_correspondences(self) -> None:
        r = ontology.reasoner(self.b.integrated.snapshot)
        for erratum in self.b.m["errata"]:
            for cls in (*erratum["classes"], *erratum["dependents"]):
                steps = r.explain_unsatisfiable(cls)
                self.assertIsNotNone(steps)
                assert steps is not None
                asserted = {s.fact for s in steps if s.kind == "asserted"}
                for wrong in erratum["wrong"]:
                    self.assertIn(tuple(wrong), asserted)
                self.assertTrue(any(f[1] == EQ for f in asserted if len(f) == 3), cls)

    def test_registry_codes_need_the_alignment(self) -> None:
        b = self.b
        before = shacl.validator(b.cases, b.shapes, policy="dynamic")
        registry_cases = {s for s, p, o in rdf.triples(b.cases) if p == SOURCE and rdf.value(o) == "registry"}
        self.assertEqual(b.violating(before), registry_cases | b.injected(masked=False))
        after = before.at(b.integrated.snapshot)
        self.assertEqual(after.results, shacl.validator(b.integrated.snapshot, b.shapes).results)
        unlabeled = {s for s, p, o in rdf.triples(b.registry) if p == rdf.RDF + "type" and o == rdf.OWL + "Class"} - {
            s for s, p, _ in rdf.triples(b.registry) if p in (rdf.RDFS + "label", ontology.SKOS + "prefLabel")
        }
        warnings = {x.focus_node for x in after.results if x.severity == shacl.WARNING}
        self.assertEqual(warnings, unlabeled)

    def test_entailed_subclasses_spare_the_shapes_the_walk_over_the_alignment(self) -> None:
        b = self.b
        walk = (
            r"\[ sh:zeroOrMorePath \[ sh:alternativePath \(\s*"
            r"rdfs:subClassOf owl:equivalentClass \[ sh:inversePath owl:equivalentClass \] \) \] \]"
        )
        text = (DATA / b.m["files"]["shapes"]).read_text(encoding="utf-8")
        direct, count = re.subn(walk, "rdfs:subClassOf", text)
        self.assertEqual(count, 3)
        v = shacl.validator(ontology.reasoner(b.cases), shacl.Shapes(direct))
        for snapshot in (b.cases, b.integrated.snapshot):
            v = v.at(snapshot)
            self.assertEqual(b.violating(v), b.violating(shacl.validator(snapshot, b.shapes)))

    def test_the_curators_scenario(self) -> None:
        b = self.b
        fix = ontology.repair(b.clinic, b.registry, b.found)
        g = b.integrated.snapshot.branch()
        for x in fix.removed:
            g.remove_parallel_edge(x.correspondence.source, x.correspondence.target, EQ)
        repaired = g.commit("repair")
        r0 = ontology.reasoner(repaired, policy="dynamic")
        v0 = shacl.validator(repaired, b.shapes, policy="dynamic")
        heads: dict[str, cg.Snapshot] = {}
        reverted_later: cg.Snapshot | None = None
        for who in b.m["scenario"]["branches"]:
            head = repaired
            for step in b.m["scenario"][who]:
                w = head.branch()
                for s, p, o in step.get("remove", []):
                    w.remove_parallel_edge(s, o, p)
                for s, p, o in step.get("add", []):
                    w.add_parallel_edge(s, o, key=p)
                for c in step.get("accept", []):
                    attrs = {"confidence": float(c["confidence"]), "matcher": "curator", "provenance": c["curator"]}
                    w.add_parallel_edge(c["source"], c["target"], key=EQ, attrs=attrs)
                head = w.commit(f"{who}: {step['message']}")
                self.assertEqual(r0.at(head).unsatisfiable_classes(), [], step["message"])
                if step.get("revert_after_merge"):
                    reverted_later = head
            heads[who] = head
        first = cg.merge(repaired, heads["alice"], "merge alice")
        with self.assertRaises(cg.MergeConflictError) as raised:
            cg.merge(first, heads["bob"], "merge bob")
        (conflict,) = raised.exception.conflicts
        tb = next(e["classes"] for e in b.m["errata"] if e["id"] == "tuberculosis")
        self.assertEqual(
            (conflict.kind, conflict.edge, conflict.key, conflict.base), ("attribute", tuple(tb), EQ, None)
        )
        w = heads["bob"].branch()
        ours = conflict.ours
        assert isinstance(ours, dict) and isinstance(ours["attrs"], dict)
        w.set_parallel_edge(tb[0], tb[1], EQ, attrs={k: v for k, v in ours["attrs"].items() if v is not None})
        merged = cg.merge(first, w.commit("resolve"), "merge bob")
        r1 = r0.at(merged)
        self.assertEqual(r1.mode, "incremental")
        disjoint = next(t for s in b.m["scenario"]["bob"] for t in s.get("add", []) if t[1] == rdf.OWL + "disjointWith")
        twin = next(c.source for c in b.found if c.target == disjoint[0])
        self.assertEqual(r1.unsatisfiable_classes(), sorted([twin, disjoint[0]]))
        axiom = next(s for s in b.m["scenario"]["alice"] if s.get("revert_after_merge"))
        w = merged.branch()
        w.remove_parallel_edge(axiom["add"][0][0], axiom["add"][0][2], axiom["add"][0][1])
        coherent = w.commit("undo")
        # Alice's commit came in through the first merge; revert undoes it the same way.
        assert reverted_later is not None
        undone = cg.revert(merged, reverted_later.version_id, "undo")
        self.assertEqual(undone.content_digest(), coherent.content_digest())
        r2 = r1.at(coherent)
        self.assertEqual((r2.mode, r2.unsatisfiable_classes()), ("incremental", []))
        self.assertEqual(r2.triples(), ontology.reasoner(coherent).triples())
        v2 = v0.at(merged).at(coherent)
        self.assertEqual(b.violating(v2), b.injected(masked=True))

    def test_sparql_finds_the_diagnoses_shacl_rejects(self) -> None:
        b = self.b
        query = f"""PREFIX rdfs: <{rdf.RDFS}> PREFIX owl: <{rdf.OWL}>
        SELECT ?case ?code WHERE {{
          ?case <{DIAGNOSIS}> ?code .
          FILTER NOT EXISTS {{
            ?code (rdfs:subClassOf|owl:equivalentClass|^owl:equivalentClass)* ?root .
            VALUES ?root {{ <{b.m["roots"]["disease"]}> <{b.m["roots"]["injury"]}> }}
          }}
        }}"""
        result = sparql.query(b.integrated.snapshot, query)
        assert isinstance(result, sparql.Solutions)
        rows = set(result.rows)
        v = shacl.validator(b.integrated.snapshot, b.shapes)
        rejected = {
            (r.focus_node, r.value)
            for r in v.results
            if r.path == DIAGNOSIS and r.constraint_component == SH + "NodeConstraintComponent"
        }
        self.assertEqual(rows, rejected)
        self.assertTrue(rows)


class OtherSeeds(unittest.TestCase):
    def test_the_story_does_not_depend_on_the_seed(self) -> None:
        gen = generator()
        for seed in (1, 2, 3):
            with self.subTest(seed=seed):
                check_story(self, Bundle(gen.generate(seed)))


if __name__ == "__main__":
    unittest.main()
