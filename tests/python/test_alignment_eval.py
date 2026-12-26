"""The evaluation of the ontology matcher on public data (scripts/alignment_eval.py), on a small pair."""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]

CELL = """<map><Cell><entity1 rdf:resource="http://a.example/{0}"/><entity2 rdf:resource="http://b.example/{1}"/>
<measure>1.0</measure><relation>{2}</relation></Cell></map>"""
REFERENCE = """<?xml version="1.0"?><rdf:RDF xmlns="http://knowledgeweb.semanticweb.org/heterogeneity/alignment"
xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><Alignment>{}</Alignment></rdf:RDF>"""
ONTOLOGY = """<?xml version="1.0"?><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#" xmlns:owl="http://www.w3.org/2002/07/owl#">{}</rdf:RDF>"""


def evaluation() -> Any:
    """The script, loaded from the checkout's scripts directory."""
    name = "chronograph_alignment_eval"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "alignment_eval.py")
        assert spec is not None and spec.loader is not None
        sys.modules[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules[name])
    return sys.modules[name]


def ontology(base: str, classes: dict[str, str]) -> str:
    body = "".join(
        f'<owl:Class rdf:about="http://{base}.example/{name}"><rdfs:label>{label}</rdfs:label></owl:Class>'
        for name, label in classes.items()
    )
    return ONTOLOGY.format(body)


@unittest.skipUnless(importlib.util.find_spec("rdflib"), "rdflib is not installed")
class AlignmentEvaluation(unittest.TestCase):
    def test_a_small_pair_gets_the_figures_counted_by_hand(self) -> None:
        e = evaluation()

        with tempfile.TemporaryDirectory() as directory:
            cells = (("1", "x", "="), ("3", "z", "="), ("2", "y", "&lt;"))
            files = {
                "a.owl": ontology("a", {"1": "Heart", "2": "Left lung", "3": "Aorta"}),
                "b.owl": ontology("b", {"x": "heart", "y": "lung, left", "z": "kidney"}),
                "r.rdf": REFERENCE.format("".join(CELL.format(*cell) for cell in cells)),
            }
            for name, text in files.items():
                (Path(directory) / name).write_text(text, encoding="utf-8")
            a, b, r = (Path(directory) / name for name in files)
            reference = e.read_reference(r)
            self.assertEqual(
                reference, {("http://a.example/1", "http://b.example/x"), ("http://a.example/3", "http://b.example/z")}
            )
            rows = e.evaluate([e.Task("small", e.load(a), e.load(b), reference)])
        # The names give heart = heart, which is right, and left lung = lung, left, which the reference lacks.
        names = rows[0]
        self.assertEqual((names["found"], names["right"], names["reference"]), (2, 1, 2))
        self.assertEqual((names["precision"], names["recall"], names["f1"]), (0.5, 0.5, 0.5))
        self.assertEqual([row.get("removed") for row in rows], [None, None, 0, 0])

    def test_measures(self) -> None:
        e = evaluation()

        self.assertEqual(e.measure(10, 5, 20), (0.5, 0.25, 1 / 3))
        self.assertEqual(e.measure(0, 0, 3), (1.0, 0.0, 0.0))


if __name__ == "__main__":
    unittest.main()
