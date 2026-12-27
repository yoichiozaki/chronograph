#!/usr/bin/env python3
"""Scores the ontology matcher on two tracks of the Ontology Alignment Evaluation Initiative (OAEI).

    python scripts/alignment_eval.py [--data build/oaei] [--out build/alignment-eval.json]

Needs the installed library, and rdflib to read RDF/XML. The archives are downloaded once from
https://oaei.ontologymatching.org/ into the data directory. Every run checks them against their
SHA-256 and reads the documents from the bytes that it has checked: nothing else in the directory
takes part. The report names the archives, the libraries, and each pair with the content digests of
its graphs. The data are not part of this repository, because they come without a license to
redistribute them. (The organizers of the conference track ask to be told about uses outside the
OAEI.)

- **Anatomy**: the Adult Mouse Anatomy (2,744 classes) against the human anatomy of the NCI
  Thesaurus (3,304 classes), with a reference of 1,516 equivalences.
- **Conference**: the 21 pairs of 7 small ontologies about conferences, with the public reference
  ra1 (305 correspondences).

Each pair is aligned without and with the structural matchers at the default threshold; the second
alignment is also repaired. Only equivalences count. The figures of several pairs are computed from
the sums of their counts.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import platform
import statistics
import sys
import time
import urllib.request
import xml.etree.ElementTree as ET
import zipfile
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import chronograph as cg
import rdflib
from chronograph import ontology, rdf

ROOT = Path(__file__).resolve().parents[1]
SITE = "https://oaei.ontologymatching.org"
ARCHIVES = {
    "anatomy.zip": (
        f"{SITE}/2019/anatomy/anatomy-dataset.zip",
        "29b3203b6f6ac7a9992d99eee14cadf903f05e114bd0a9272bf15187bd47015a",
    ),
    "conference.zip": (
        f"{SITE}/2023/conference/data/conference.zip",
        "78688cda05857b594be188db6831abc5d890d2e38d6602e0cd8d3c82ecb24546",
    ),
    "conference-reference.zip": (
        f"{SITE}/2023/conference/data/reference-alignment.zip",
        "782e0175253d817288e1f7ed29f738a7fa9e57a8b9c77bb3b11c12b80405d4bf",
    ),
}
RESOURCE = "{http://www.w3.org/1999/02/22-rdf-syntax-ns#}resource"

Pairs = set[tuple[str, str]]


@dataclass
class Task:
    """Two ontologies and the pairs of entities that are the same."""

    name: str
    a: cg.Snapshot
    b: cg.Snapshot
    reference: Pairs


def documents(directory: Path, name: str) -> dict[str, bytes]:
    """The RDF documents of an archive by file name, read from the bytes whose digest was checked. An archive that is
    not in the directory is downloaded, and stored if it is the expected one."""
    url, digest = ARCHIVES[name]
    file = directory / name
    stored = file.exists()
    if stored:
        data = file.read_bytes()
    else:
        print(f"downloading {url}", file=sys.stderr)
        with urllib.request.urlopen(url, timeout=120) as response:
            data = response.read()
    found = hashlib.sha256(data).hexdigest()
    if found != digest:
        raise SystemExit(f"error: {file if stored else url} has SHA-256 {found}, expected {digest}: the data changed")
    if not stored:
        directory.mkdir(parents=True, exist_ok=True)
        part = file.with_suffix(".part")
        part.write_bytes(data)
        part.replace(file)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        members = [m for m in archive.namelist() if m.endswith((".owl", ".rdf")) and "__MACOSX" not in m]
        return {Path(member).name: archive.read(member) for member in sorted(members)}


def load(document: bytes) -> cg.Snapshot:
    """An RDF/XML document as a snapshot."""
    graph = rdflib.Graph()
    graph.parse(data=document, format="xml", publicID=SITE)
    return rdf.from_rdflib(graph)


def read_reference(document: bytes) -> Pairs:
    """The equivalences of a document in the Alignment API's format."""
    out = set()
    for cell in ET.fromstring(document).iter():
        if cell.tag.endswith("}Cell"):
            parts = {x.tag.rpartition("}")[2]: x for x in cell}
            if (parts["relation"].text or "").strip() == "=":
                one, two = parts["entity1"].get(RESOURCE), parts["entity2"].get(RESOURCE)
                if one is None or two is None:
                    raise ValueError("a cell without two entities")
                out.add((one, two))
    return out


def tasks(directory: Path) -> dict[str, list[Task]]:
    """The pairs of both tracks: those that the archives have a reference for."""
    anatomy, conference, references = (documents(directory, name) for name in ARCHIVES)
    ontologies = {Path(name).stem.lower(): load(document) for name, document in conference.items()}
    small = []
    for name, document in references.items():
        one, two = Path(name).stem.lower().split("-")
        small.append(Task(Path(name).stem, ontologies[one], ontologies[two], read_reference(document)))
    mouse, human = load(anatomy["mouse.owl"]), load(anatomy["human.owl"])
    large = Task("mouse-human", mouse, human, read_reference(anatomy["reference.rdf"]))
    return {"Anatomy": [large], "Conference": small}


def equivalences(alignment: Iterable[ontology.Correspondence]) -> Pairs:
    return {(c.source, c.target) for c in alignment if c.relation == "="}


def measure(found: int, right: int, expected: int) -> tuple[float, float, float]:
    """Precision, recall and F1 of ``found`` pairs of which ``right`` are among the ``expected``."""
    precision = right / found if found else 1.0
    recall = right / expected if expected else 1.0
    both = precision + recall
    return precision, recall, 2 * precision * recall / both if both else 0.0


def score(name: str, found: list[Pairs], some: list[Task], seconds: list[float], **more: Any) -> dict[str, Any]:
    counts = [len(f) for f in found]
    right = [len(f & t.reference) for f, t in zip(found, some, strict=True)]
    expected = [len(t.reference) for t in some]
    precision, recall, f1 = measure(sum(counts), sum(right), sum(expected))
    row = {"matchers": name, "precision": precision, "recall": recall, "f1": f1}
    row |= {"found": sum(counts), "right": sum(right), "reference": sum(expected)}
    return row | {"seconds": sum(seconds), "median_seconds": statistics.median(seconds)} | more


def evaluate(some: list[Task]) -> list[dict[str, Any]]:
    rows = []
    for name, structural in (("names", False), ("names and structure", True)):
        found, seconds = [], []
        alignments = []
        for t in some:
            start = time.perf_counter()
            alignments.append(ontology.align(t.a, t.b, structural=structural))
            seconds.append(time.perf_counter() - start)
            found.append(equivalences(alignments[-1]))
        rows.append(score(name, found, some, seconds))
    for method in ("greedy", "auto"):
        found, seconds, unsatisfiable, removed, exact = [], [], 0, 0, 0
        for t, alignment in zip(some, alignments, strict=True):
            start = time.perf_counter()
            repair = ontology.repair(t.a, t.b, alignment, method=method)
            seconds.append(time.perf_counter() - start)
            found.append(equivalences(repair.kept))
            unsatisfiable += len(repair.unsatisfiable)
            removed += len(repair.removed)
            exact += repair.method == "exact"
        name = f"… repaired ({'greedy' if method == 'greedy' else 'exact where it can be'})"
        rows.append(score(name, found, some, seconds, unsatisfiable=unsatisfiable, removed=removed, exact=exact))
    return rows


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--data", type=Path, default=ROOT / "build" / "oaei")
    ap.add_argument("--out", type=Path, default=ROOT / "build" / "alignment-eval.json")
    args = ap.parse_args(argv)
    report: dict[str, Any] = {
        "versions": {"chronograph": cg.__version__, "rdflib": rdflib.__version__, "python": platform.python_version()},
        "archives": {n: d for n, (_, d) in ARCHIVES.items()},
        "tracks": {},
    }
    for track, some in tasks(args.data).items():
        rows = evaluate(some)
        pairs = [{"name": t.name, "content": [t.a.content_digest(), t.b.content_digest()]} for t in some]
        report["tracks"][track] = {"pairs": pairs, "scores": rows}
        print(
            f"\n{track} ({len(some)} pair{'s' if len(some) > 1 else ''}, {rows[0]['reference']:,} in the reference)\n"
        )
        print("| Matchers | Precision | Recall | F1 | Found | Right | Unsatisfiable classes | Removed | Seconds |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
        for r in rows:
            figures = f"{r['precision']:.3f} | {r['recall']:.3f} | {r['f1']:.3f} | {r['found']:,} | {r['right']:,}"
            repaired = f"{r['unsatisfiable']:,} | {r['removed']:,}" if "removed" in r else " | "
            print(f"| {r['matchers']} | {figures} | {repaired} | {r['seconds']:.2f} |")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=1), encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
