"""The evaluation of the ontology matcher on public data (scripts/alignment_eval.py), on a small pair."""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from typing import Any
from unittest import mock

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


def ontology(base: str, classes: dict[str, str]) -> bytes:
    body = "".join(
        f'<owl:Class rdf:about="http://{base}.example/{name}"><rdfs:label>{label}</rdfs:label></owl:Class>'
        for name, label in classes.items()
    )
    return ONTOLOGY.format(body).encode()


def reference(*cells: tuple[str, str, str]) -> bytes:
    return REFERENCE.format("".join(CELL.format(*cell) for cell in cells)).encode()


def archive(files: dict[str, bytes]) -> bytes:
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as z:
        for name, content in files.items():
            z.writestr(name, content)
    return data.getvalue()


@unittest.skipUnless(importlib.util.find_spec("rdflib"), "rdflib is not installed")
class AlignmentEvaluation(unittest.TestCase):
    def test_a_small_pair_gets_the_figures_counted_by_hand(self) -> None:
        e = evaluation()

        a = ontology("a", {"1": "Heart", "2": "Left lung", "3": "Aorta"})
        b = ontology("b", {"x": "heart", "y": "lung, left", "z": "kidney"})
        pairs = e.read_reference(reference(("1", "x", "="), ("3", "z", "="), ("2", "y", "&lt;")))
        self.assertEqual(
            pairs, {("http://a.example/1", "http://b.example/x"), ("http://a.example/3", "http://b.example/z")}
        )
        rows = e.evaluate([e.Task("small", e.load(a), e.load(b), pairs)])
        # The names give heart = heart, which is right, and left lung = lung, left, which the reference lacks.
        names = rows[0]
        self.assertEqual((names["found"], names["right"], names["reference"]), (2, 1, 2))
        self.assertEqual((names["precision"], names["recall"], names["f1"]), (0.5, 0.5, 0.5))
        self.assertEqual([row.get("removed") for row in rows], [None, None, 0, 0])

    def test_a_report_is_about_the_archives_that_it_names(self) -> None:
        e = evaluation()
        a, b = ontology("a", {"1": "Heart", "2": "Aorta"}), ontology("b", {"x": "heart", "y": "aorta"})
        archives = {
            "anatomy.zip": archive(
                {"set/mouse.owl": a, "set/human.owl": b, "set/reference.rdf": reference(("1", "x", "="))}
            ),
            "conference.zip": archive({"One.owl": a, "two.owl": b, "three.owl": b, "__MACOSX/._One.owl": b"\0"}),
            "conference-reference.zip": archive({"one-two.rdf": reference(("1", "x", "="), ("2", "y", "="))}),
        }
        expected = {name: (f"https://e.org/{name}", hashlib.sha256(x).hexdigest()) for name, x in archives.items()}
        served = dict(archives)

        def download(url: str, timeout: float) -> io.BytesIO:
            return io.BytesIO(served[url.rpartition("/")[2]])

        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(e, "ARCHIVES", expected),
            mock.patch.object(e.urllib.request, "urlopen", download),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(io.StringIO()) as err,
        ):
            data = Path(tmp) / "data"

            def report() -> dict[str, Any]:
                e.main(["--data", str(data), "--out", str(Path(tmp) / "out.json")])
                made: dict[str, Any] = json.loads((Path(tmp) / "out.json").read_text(encoding="utf-8"))
                for track in made["tracks"].values():
                    for row in track["scores"]:
                        del row["seconds"], row["median_seconds"]
                return made

            # What is not the expected archive is neither used nor kept.
            served["conference.zip"] = archives["conference.zip"][:-1]
            with self.assertRaisesRegex(SystemExit, "https://e.org/conference.zip has SHA-256 .* the data changed"):
                report()
            self.assertEqual([p.name for p in data.iterdir()], ["anatomy.zip"])
            served = dict(archives)
            first = report()
            self.assertEqual(err.getvalue().count("downloading"), 4)
            self.assertEqual({p.name: p.read_bytes() for p in data.iterdir()}, archives)

            # Counted by hand: both pairs of names are found, and the reference of the large pair has one of them.
            figures = {
                track: [(row["found"], row["right"], row["reference"]) for row in made["scores"]]
                for track, made in first["tracks"].items()
            }
            self.assertEqual(figures, {"Anatomy": [(2, 1, 1)] * 4, "Conference": [(2, 2, 2)] * 4})
            self.assertEqual(first["archives"], {name: digest for name, (_, digest) in expected.items()})
            [pair] = first["tracks"]["Conference"]["pairs"]
            self.assertEqual(pair, {"name": "one-two", "content": [e.load(x).content_digest() for x in (a, b)]})

            # Files that an earlier version unpacked and converted, and others: none of them counts.
            for name, content in {
                "anatomy/mouse.owl": ontology("a", {"9": "Liver"}),
                "anatomy/mouse.nt": b"<urn:x> <urn:y> <urn:z> .\n",
                "anatomy/reference.rdf": reference(("2", "x", "=")),
                "conference/one.nt": b"<urn:x> <urn:y> <urn:z> .\n",
                "conference-reference/one-two.rdf": reference(("2", "x", "=")),
                "conference-reference/one-three.rdf": reference(("1", "x", "=")),
            }.items():
                (data / name).parent.mkdir(exist_ok=True)
                (data / name).write_bytes(content)
            self.assertEqual(report(), first)

            (data / "anatomy.zip").write_bytes(archives["anatomy.zip"][:-1])
            with self.assertRaisesRegex(SystemExit, "anatomy.zip has SHA-256 .* the data changed"):
                report()

    def test_measures(self) -> None:
        e = evaluation()

        self.assertEqual(e.measure(10, 5, 20), (0.5, 0.25, 1 / 3))
        self.assertEqual(e.measure(0, 0, 3), (1.0, 0.0, 0.0))


if __name__ == "__main__":
    unittest.main()
