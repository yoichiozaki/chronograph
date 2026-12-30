"""Graphs in files that a version control system such as Git keeps: what the commands ``text``, ``diff`` and
``merge`` of ``python -m chronograph`` do.

Version control compares and merges lines. The lines of a graph can come in any order, two that are next to
each other need not have anything to do with one another, and one that is fine on its own can need another one
that is gone. So these functions read the graphs, and compare and merge what they say. ``_layout.py`` finds the
text for a merge.
"""

from __future__ import annotations

import json
import sys
from collections import Counter, defaultdict
from collections.abc import Callable, Iterable, Iterator, Mapping
from pathlib import Path, PurePath
from typing import Any, Literal, NamedTuple

import chronograph as cg
from chronograph import _layout, rdf, shacl
from chronograph._layout import REIFIES, Document, jsonld, nquads, prefixes
from chronograph._native import _rdf_format
from chronograph.rdf import Quad

Favor = Literal["ours", "theirs", "union"]

#: The first bytes of every snapshot file, and the name of their format here.
_MAGIC, _SNAPSHOT = b"CHRGRAPH", "snapshot"
#: The formats of files, by the ends of their names.
_FORMATS = {**rdf._EXTENSIONS, ".chrono": _SNAPSHOT}
#: So many results of a validation are named when a server refuses a graph.
_NAMED_RESULTS = 3


class Merged(NamedTuple):
    data: bytes
    conflicts: list[str]


class NoGraphError(cg.InvalidValueError):
    """A document cannot be read as what its name says."""


def read(path: str, name: str | None = None, format: str | None = None) -> Document:
    """The file at ``path``. Its format is that of its content, if that is a snapshot, or of its ``name``."""
    data, name = Path(path).read_bytes(), name or path
    given = None if format is None else _rdf_format(format)
    if data.startswith(_MAGIC):
        return Document(name, data, _SNAPSHOT)
    found = given or _FORMATS.get(PurePath(name).suffix.lower())
    if found is None:
        known = ", ".join(_FORMATS)
        raise cg.InvalidValueError(f"cannot tell the format of {name!r}: it is no snapshot file, and none of {known}")
    return Document(name, data, found)


def pairs(option: str, key: str, given: Iterable[str]) -> Iterator[tuple[str, str]]:
    """The IRIs and the names of files in ``KEY=FILE``, as ``option`` was given them."""
    seen = set()
    for pair in given:
        iri, _, path = pair.rpartition("=")
        if not iri or not path:
            raise cg.InvalidValueError(f"{option} takes {key}=FILE, not {pair!r}")
        rdf.iri(iri)
        if iri in seen:
            raise cg.InvalidValueError(f"{option} has {iri} twice")
        seen.add(iri)
        yield iri, path


def jsonld_options(contexts: Iterable[str], expand_context: str | None, base: str | None) -> dict[str, Any]:
    """The options for JSON-LD of :func:`chronograph.rdf.parse`: ``contexts`` from ``URL=FILE``, and
    ``expand_context`` from the name of a file. What is wrong with them is an error here already, because a document
    that cannot be read is taken for one that is no graph."""

    def text(path: str) -> tuple[str, object]:
        try:
            content = Path(path).read_bytes().decode("utf-8-sig")
            return content, json.loads(content)
        except (ValueError, RecursionError) as exc:
            raise cg.InvalidValueError(f"{path}: {exc}") from exc

    found: dict[str, str] = {}
    for url, path in pairs("--contexts", "URL", contexts):
        found[url], value = text(path)
        if not isinstance(value, dict) or "@context" not in value:
            raise cg.InvalidValueError(f"{path}: a document with a JSON-LD context is an object with @context")
    options: dict[str, Any] = {"contexts": found}
    if expand_context is not None:
        options["expand_context"], _ = text(expand_context)
        try:
            rdf.parse_dataset("{}", "jsonld", base=base, **options)
        except cg.ChronographError as exc:
            raise cg.InvalidValueError(f"{expand_context}: {exc}") from exc
    return options


def _graph(
    document: Document,
    base: str | None,
    root: cg.Snapshot | None = None,
    *,
    for_git: bool = True,
    unread: list[dict[str, str | int]] | None = None,
    allow_empty: bool = True,
    message: str | None = None,
    timestamp: int | None = None,
) -> cg.Snapshot:
    """The graph in a document: a version of its own, or one that comes after ``root``, with which it can be
    compared and merged then. What RDF leaves out goes to ``unread``, or is a warning."""
    try:
        if document.format != _SNAPSHOT:
            work = cg.Graph(directed=True, multigraph=True) if root is None else root.branch()
            # Git gives an empty file for one that is not there, which is no document in XML and JSON.
            empty = for_git and not document.data.strip()
            reports: list[dict[str, str | int]] = []
            rdf.load_into(
                work,
                b"" if empty else document.data,
                "nquads" if empty else document.format,
                base=base,
                dropped=reports.append,
                **({} if empty else document.options),
            )
            if unread is not None:
                unread += reports
            elif reports:
                first = reports[0]
                noun = "statement" if first["count"] == 1 else "statements"
                print(
                    f"warning: {document.name}: dropped {first['count']} {noun}; "
                    f"first at {first['line']}:{first['column']}: {first['reason']} {first['value']!r}",
                    file=sys.stderr,
                )
        else:
            own = cg.Snapshot.from_bytes(document.data)
            if root is None:
                if message is None and timestamp is None:
                    return own
                work = cg.Graph(directed=own.directed, multigraph=own.multigraph)
                empty_graph = cg.Graph(directed=own.directed, multigraph=own.multigraph).commit()
                work.apply_diff(cg.diff_by_content(empty_graph, own))
            else:
                work = root.branch()
                work.apply_diff(cg.diff_by_content(root, own))
            if message is None:
                message = own.message
            if not for_git and timestamp is None:
                timestamp = own.timestamp
        if not allow_empty and root is not None and not work.uncommitted:
            return root
        return work.commit(message or "", timestamp=timestamp)
    except cg.ChronographError as exc:
        raise NoGraphError(f"{document.name}: {exc}") from exc


# --- statements -------------------------------------------------------------------------------------


def _shown(node: str, known: Mapping[str, str]) -> str:
    """A term as a line of text has it."""
    term = rdf.term(node)
    if term.kind == "iri":
        return rdf.compact(node, known) or f"<{node}>"
    if term.kind == "triple":
        parts = (_shown(part, known) for part in (term.subject, term.predicate, term.object) if part is not None)
        return f"<<( {' '.join(parts)} )>>"
    if term.datatype is not None and term.language is None and term.datatype != rdf.XSD + "string":
        return f"{node.rpartition('^^')[0]}^^{_shown(term.datatype, known)}"
    return node


def _line(quad: Quad, show: Callable[[str], str]) -> str:
    return " ".join(show(part) for part in quad if part is not None) + " ."


def _quads(graph: cg.Snapshot) -> list[Quad]:
    """All that an RDF graph says, annotations included."""
    return rdf.parse_dataset(rdf.serialize(graph, "nquads"), "nquads")


def _text(graph: cg.Snapshot, format: str, known: Mapping[str, str]) -> list[str]:
    if format != _SNAPSHOT:
        terms: dict[str, str] = {}

        def show(node: str) -> str:
            if node not in terms:
                terms[node] = _shown(node, known)
            return terms[node]

        return sorted(_line(quad, show) for quad in _quads(graph))

    def written(value: object) -> str:
        return json.dumps(value, ensure_ascii=False, sort_keys=True)

    def element(*parts: object, attrs: object) -> str:
        return " ".join(map(str, (*parts, *([written(attrs)] if attrs else []))))

    arrow = "->" if graph.directed else "--"
    lines = [f"{'directed' if graph.directed else 'undirected'} {'multigraph' if graph.multigraph else 'graph'}"]
    lines += [element("node", written(node), attrs=attrs) for node, attrs in graph.nodes(data=True)]
    if graph.multigraph:
        for u, v, key, weight, attrs in graph.parallel_edges(data=True):
            lines.append(element("edge", written(u), arrow, written(v), f"[{written(key)}]", weight, attrs=attrs))
    else:
        for u, v, weight, attrs in graph.edges(data=True):
            lines.append(element("edge", written(u), arrow, written(v), weight, attrs=attrs))
    return lines


def text(document: Document, *, base: str | None = None, compact: bool = False, context: bool = False) -> list[str]:
    """What the graph says, a line per statement or element in a fixed order: equal for equal graphs. If
    ``compact``, IRIs are written with the prefixes of the document, on which the lines depend then.
    ``context`` writes a JSON-LD document instead."""
    if context:
        if document.format != "jsonld":
            raise cg.InvalidValueError("--context is for JSON-LD files")
        return jsonld(_graph(document, base), document, base).removesuffix("\n").split("\n")
    known = prefixes(document, base=base) if compact else rdf.PREFIXES
    return _text(_graph(document, base), document.format, known)


def diff(old: Document, new: Document, *, base: str | None = None) -> list[str]:
    """The lines of :func:`text` that only one of the two has, after ``-`` or ``+``."""
    if (old.format == _SNAPSHOT) != (new.format == _SNAPSHOT):
        raise cg.InvalidValueError(f"{old.name} and {new.name} are different kinds of graphs: only one holds RDF")
    known = prefixes(new, old, base=base)
    before, after = (set(_text(_graph(d, base), d.format, known)) for d in (old, new))
    return _changes(before, after)


def snapshot_text(graph: cg.Snapshot) -> list[str]:
    return _text(graph, _SNAPSHOT, {})


def snapshot_diff(old: cg.Snapshot, new: cg.Snapshot) -> list[str]:
    return _changes(set(snapshot_text(old)), set(snapshot_text(new)))


def _changes(before: set[str], after: set[str]) -> list[str]:
    changes = [(line, "-") for line in before - after] + [(line, "+") for line in after - before]
    return [f"{sign} {line}" for line, sign in sorted(changes)]


# --- merging ----------------------------------------------------------------------------------------


def merge(
    ours: Document,
    base: Document,
    theirs: Document,
    *,
    favor: Favor | None = None,
    shapes: shacl.Shapes | None = None,
    iri: str | None = None,
) -> Merged:
    """``ours`` with what ``theirs`` has changed since ``base``. What is in conflict is as in ``ours``, unless
    ``favor`` says otherwise: then it is no conflict."""
    if ours.format == _SNAPSHOT or theirs.format == _SNAPSHOT:
        return _merge_snapshots(ours, base, theirs, favor, shapes)
    known = prefixes(ours, theirs, base, base=iri)
    unread: dict[str, list[dict[str, str | int]]] = {"ours": [], "theirs": []}
    root = _graph(base, iri, unread=[])
    left = _graph(ours, iri, root, unread=unread["ours"])
    right = _graph(theirs, iri, root, unread=unread["theirs"])
    conflicts: list[str] = []
    settled: dict[tuple[str, str, str | None] | Quad, Literal["ours", "theirs"]] = {}
    winner: Literal["ours", "theirs"] = "theirs" if favor == "theirs" else "ours"

    def show(node: str) -> str:
        return _shown(node, known)

    def settle(conflict: cg.Conflict) -> Literal["ours", "theirs"]:
        assert conflict.edge is not None and conflict.key is not None
        predicate, _, graph = conflict.key.partition(" ")
        quad = Quad(conflict.edge[0], predicate, conflict.edge[1], graph or None)
        if favor in (None, "union"):
            conflicts.append(f"{_line(quad, show)[:-2]}: the two sides have changed what is said about this statement")
        settled[quad] = winner
        return winner

    merged = cg.merge(left, right, implied_nodes=True, resolve=settle)
    if favor != "union":
        lost = []
        for (subject, predicate, graph), was, mine, other in _rivals(root, left, right):
            keep, drop = (other, mine) if favor == "theirs" else (mine, other)
            lost += [Quad(subject, predicate, value, graph) for value in drop - keep]
            settled[subject, predicate, graph] = winner
            if favor is None:
                before, one, two = (", ".join(sorted(map(show, v))) or "no value" for v in (was, mine, other))
                place = " ".join(show(part) for part in (subject, predicate, graph) if part is not None)
                conflicts.append(f"{place}: {before} has become {one} in ours and {two} in theirs")
        if lost:
            merged = _without(merged, lost, right if favor == "theirs" else left)
    if shapes is not None:
        conflicts += _violations(shapes, left, right, merged, show)
    text = _layout.written(merged, ours, base, theirs, known, iri, settled, conflicts)
    if text.kept is None:
        print(f"{ours.name}: written anew: comments and layout are lost", file=sys.stderr)
    if text.kept != "both" and any(unread.values()):
        places = "; ".join(
            f"{side} has {found[0]['count']}, first at {found[0]['line']}:{found[0]['column']}: "
            f"{found[0]['reason']} {found[0]['value']!r}"
            for side, found in unread.items()
            if found
        )
        result = "is lost" if text.kept is None else f"is as in {text.kept}"
        print(
            f"warning: {ours.name}: what has no meaning in RDF is not merged and {result} ({places})", file=sys.stderr
        )
    return Merged(text.data, conflicts)


def merge_lines(ours: Document, base: Document, theirs: Document) -> Merged | None:
    """What Git makes of the three files, or ``None`` if it cannot merge their lines."""
    lines = None if ours.format == _SNAPSHOT else _layout.merge_lines(ours, base, theirs)
    return None if lines is None else Merged(*lines)


def _merge_snapshots(
    ours: Document, base: Document, theirs: Document, favor: Favor | None, shapes: shacl.Shapes | None
) -> Merged:
    if favor == "union":
        raise cg.InvalidValueError("--union is for RDF, where a property can have several values")
    kind = _graph(ours, None)
    # The versions to merge have no timestamps: in a rebase, the base can be later than ours. A file that both
    # sides have added comes with an empty base.
    empty = cg.Graph(directed=kind.directed, multigraph=kind.multigraph).commit()
    root = _graph(base, None, empty) if base.data else empty
    left, right = _graph(ours, None, root), _graph(theirs, None, root)
    conflicts: list[str] = []

    def settle(conflict: cg.Conflict) -> Literal["ours", "theirs"]:
        if favor is None:
            conflicts.append(_described(conflict))
        return "theirs" if favor == "theirs" else "ours"

    # Unlike quads(), serialization also checks weights, attributes and isolated nodes.
    try:
        for graph in (root, left, right):
            rdf.serialize(graph, "nquads")
    except (cg.GraphKindError, cg.InvalidValueError):
        implied = False
    else:
        implied = True
    merged = cg.merge(left, right, kind.message, timestamp=kind.timestamp, implied_nodes=implied, resolve=settle)
    if shapes is not None:
        try:
            _expect_rdf(merged)
        except cg.ChronographError as exc:
            raise cg.InvalidValueError(
                f"--shapes is for RDF, and the merged graph holds something else: {exc}"
            ) from exc
        conflicts += _violations(shapes, left, right, merged, lambda node: _shown(node, rdf.PREFIXES))
    return Merged(merged.to_bytes(), conflicts)


def _described(conflict: cg.Conflict) -> str:
    what = f"node {conflict.node!r}" if conflict.edge is None else f"edge {conflict.edge!r}"
    if conflict.kind in ("edge", "attribute"):
        name = "the weight" if conflict.kind == "edge" else f"attribute {conflict.key!r}"
        before, one, two = (repr(x) for x in (conflict.base, conflict.ours, conflict.theirs))
        return f"{what}: {name} {before} has become {one} in ours and {two} in theirs"
    return f"{what} is gone on one side, and the other one has changed it or needs it"


Rival = tuple[tuple[str, str, str | None], set[str], set[str], set[str]]


def _rivals(root: cg.Snapshot, left: cg.Snapshot, right: cg.Snapshot) -> Iterator[Rival]:
    """The properties of which both sides have replaced the same value, but by different ones, with the values
    that are gone and those that each side has instead. Triples do not conflict, so a merge would have both,
    which is seldom meant. (If one side has only removed the value, the merge has what the other one has now.)"""

    def values(graph: cg.Snapshot) -> defaultdict[tuple[str, str, str | None], set[str]]:
        found = defaultdict(set)
        for q in rdf.quads(graph):
            found[q.subject, q.predicate, q.graph].add(q.object)
        return found

    before, mine, other = values(root), values(left), values(right)
    for key, was in sorted(before.items(), key=lambda item: tuple(map(str, item[0]))):
        gone = was - mine[key] - other[key]
        new = (mine[key] - was, other[key] - was)
        if gone and all(new) and new[0] != new[1]:
            yield key, gone, *new


def _without(merged: cg.Snapshot, lost: list[Quad], winner: cg.Snapshot) -> cg.Snapshot:
    """The version without some triples, and without the blank nodes that only they have led to. What the
    ``winner``, one of the versions that were merged, has of them by itself stays."""
    quads, dropped = _quads(merged), set(lost)
    terms = {(rdf.triple_term(q.subject, q.predicate, q.object), q.graph) for q in lost}
    # What is said about a triple goes with it.
    reifiers = {q.subject for q in quads if q.predicate == REIFIES and (q.object, q.graph) in terms}
    queue = [node for node in (*(q.object for q in lost), *reifiers) if node.startswith("_:")]
    of, uses = _by_subject(q for q in quads if q not in dropped)
    if queue:
        known, linked = _by_subject(_quads(winner))
        # A blank node has another label where something leads to it.
        alone = {_said(node, known) for node in known if node.startswith("_:") and not linked[node] and node not in of}
        queue = [node for node in queue if node not in known and _said(node, of) not in alone]
    while queue:
        node = queue.pop()
        for q in [] if uses[node] else of.pop(node, []):
            dropped.add(q)
            uses[q.object] -= 1
            queue += [q.object] if q.object.startswith("_:") else []
    work = merged.branch()
    rdf.load_into(work, nquads(q for q in quads if q not in dropped), "nquads")
    return work.commit()


def _by_subject(quads: Iterable[Quad]) -> tuple[defaultdict[str, list[Quad]], Counter[str]]:
    """The quads by their subjects, and how often each term is an object or a graph."""
    of: defaultdict[str, list[Quad]] = defaultdict(list)
    uses: Counter[str] = Counter()
    for q in quads:
        of[q.subject].append(q)
        uses.update(node for node in (q.object, q.graph) if node is not None)
    return of, uses


def _said(node: str, of: Mapping[str, list[Quad]]) -> str:
    """What is said about a blank node and those that it leads to, whatever their labels."""
    quads: list[Quad] = []
    found, todo = {node}, [node]
    while todo:
        quads += (own := of.get(todo.pop(), []))
        new = {q.object for q in own if q.object.startswith("_:")} - found
        found |= new
        todo += new
    return rdf.canonicalize(nquads(quads), "nquads")


def _violations(
    shapes: shacl.Shapes, left: cg.Snapshot, right: cg.Snapshot, merged: cg.Snapshot, show: Callable[[str], str]
) -> list[str]:
    """What is wrong with the merge and was with neither side."""

    def found(graph: cg.Snapshot) -> dict[tuple[object, ...], shacl.ValidationResult]:
        results = shacl.validator(graph, shapes).results
        return {(*r[:5], r.source_constraint): r for r in results if r.severity == shacl.VIOLATION}

    known = found(left).keys() | found(right).keys()
    out = []
    for key, r in found(merged).items():
        if key in known:
            continue
        out.append(_result(r, show))
    return out


def _result(r: shacl.ValidationResult, show: Callable[[str], str]) -> str:
    path = r.path if r.path is None or r.path[:1] in "^(<" else show(r.path)
    why = r.constraint_component.removeprefix(shacl.SH).removesuffix("ConstraintComponent")
    if r.messages:
        why = " ".join(rdf.term(r.messages[0]).value.split())
    return f"{show(r.focus_node)}{f' {path}' if path else ''}: {why} (shape {show(r.source_shape)})"


def _expect_rdf(graph: cg.Snapshot) -> None:
    rdf.quads(graph)
    for node in graph.nodes():
        rdf.term(node)


def conformity(shapes: shacl.Shapes) -> Callable[[str, cg.Snapshot | None, cg.Snapshot], None]:
    """A check for ``Repository.serve`` that takes only graphs that conform to ``shapes`` with their default graph."""

    def check(_name: str, _held: cg.Snapshot | None, graph: cg.Snapshot) -> None:
        try:
            rdf.serialize(graph, "nquads")
        except (cg.GraphKindError, cg.InvalidValueError) as exc:
            raise ValueError(f"only RDF is taken here, and the graph holds something else: {exc}") from exc
        report = shacl.validator(graph, shapes)
        if report.conforms:
            return
        count = report.result_count
        first = [_result(r, lambda node: _shown(node, rdf.PREFIXES)) for r in report.results[:_NAMED_RESULTS]]
        more = [f"and {count - len(first)} more"] if count > len(first) else []
        raise ValueError("\n  ".join(["the graph does not conform to the shapes:", *first, *more]))

    return check
