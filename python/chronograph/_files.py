"""Graphs in files that a version control system such as Git keeps: what the commands ``text``, ``diff`` and
``merge`` of ``python -m chronograph`` do.

Version control compares and merges lines. The lines of a graph can come in any order, two that are next to
each other need not have anything to do with one another, and one that is fine on its own can need another one
that is gone. So these functions read the graphs, and compare and merge what they say. What is written in the
end is the text that keeps most of what people have written, their order, layout and comments, among those
that say what the merge says.
"""

from __future__ import annotations

import codecs
import html
import json
import re
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from collections.abc import Callable, Iterable, Iterator, Mapping
from pathlib import Path, PurePath
from typing import Literal, NamedTuple

import chronograph as cg
from chronograph import rdf, shacl
from chronograph.rdf import Quad

Favor = Literal["ours", "theirs", "union"]

#: The first bytes of every snapshot file, and the name of their format here.
_MAGIC, _SNAPSHOT = b"CHRGRAPH", "snapshot"
#: The formats in which a ``#`` starts a comment and a statement ends with a dot.
_STATEMENTS = ("ntriples", "nquads", "turtle", "trig")
_JSONLD = ("jsonld", "json-ld", "application/ld+json")
_REIFIES = rdf.RDF + "reifies"


class Document(NamedTuple):
    """A file with a graph, by the name that messages give it."""

    name: str
    data: bytes
    format: str


class Merged(NamedTuple):
    data: bytes
    conflicts: list[str]


class NoGraphError(cg.InvalidValueError):
    """A document cannot be read as what its name says."""


def read(path: str, name: str | None = None, format: str | None = None) -> Document:
    """The file at ``path``. Its format is that of its content, if that is a snapshot, or of its ``name``."""
    data, name = Path(path).read_bytes(), name or path
    if data.startswith(_MAGIC):
        return Document(name, data, _SNAPSHOT)
    format = format or rdf._EXTENSIONS.get(PurePath(name).suffix.lower())
    if format is None:
        known = ", ".join(rdf._EXTENSIONS)
        raise cg.InvalidValueError(f"cannot tell the format of {name!r}: it is no snapshot file, and none of {known}")
    return Document(name, data, format)


def _graph(document: Document, base: str | None, root: cg.Snapshot | None = None) -> cg.Snapshot:
    """The graph in a document: a version of its own, or one that comes after ``root``, with which it can be
    compared and merged then."""
    try:
        if document.format != _SNAPSHOT:
            work = cg.Graph(directed=True, multigraph=True) if root is None else root.branch()
            # Git gives an empty file for one that is not there, which is no document in XML and JSON.
            empty = not document.data.strip()
            reports: list[dict[str, str | int]] = []
            rdf.load_into(
                work,
                b"" if empty else document.data,
                "nquads" if empty else document.format,
                base=base,
                dropped=reports.append,
            )
            if reports:
                first = reports[0]
                noun = "statement" if first["count"] == 1 else "statements"
                print(
                    f"warning: {document.name}: dropped {first['count']} {noun}; "
                    f"first at {first['line']}:{first['column']}: {first['reason']} {first['value']!r}",
                    file=sys.stderr,
                )
            return work.commit()
        own = cg.Snapshot.from_bytes(document.data)
        if root is None:
            return own
        work = root.branch()
        work.apply_diff(cg.diff_by_content(root, own))
        return work.commit(own.message)
    except cg.ChronographError as exc:
        raise NoGraphError(f"{document.name}: {exc}") from exc


# --- statements -------------------------------------------------------------------------------------


def _prefixes(*documents: Document) -> dict[str, str]:
    """The prefixes that the documents declare. The first one to use a name has it."""
    found: dict[str, str] = {}
    for document in documents:
        try:
            declared = [*_DECLARED[document.format](_decoded(document))] if document.format in _DECLARED else []
        except ValueError:
            continue  # it is no text, or no JSON: reading the graph says so
        for name, namespace in declared:
            try:
                namespace = rdf.iri(namespace)
                rdf.compact(namespace, {name: namespace})
            except cg.InvalidValueError:
                continue  # relative to a base, or a name that Turtle does not allow
            found.setdefault(name, namespace)
    return found


def _declared_in_turtle(text: str) -> Iterator[tuple[str, str]]:
    for block in _blocks(text)[0]:
        if declared := re.match(r"@?prefix\s*([^\s:]*):\s*<([^>]*)>", block.statement, re.IGNORECASE):
            yield declared[1], declared[2]


def _declared_in_xml(text: str) -> Iterator[tuple[str, str]]:
    entities = {name: one or other for name, one, other in _ENTITY.findall(text)}
    for name, one, other in _XMLNS.findall(text):
        yield name, html.unescape(re.sub(r"&([^;&\s]+);", lambda m: entities.get(m[1], m[0]), one or other))


def _declared_in_json(text: str) -> Iterator[tuple[str, str]]:
    def items(value: object) -> list[object]:
        return value if isinstance(value, list) else [value]

    for node in items(json.loads(text)):
        for context in items(node.get("@context")) if isinstance(node, dict) else []:
            for name, term in context.items() if isinstance(context, dict) else ():
                # What JSON-LD takes for a prefix by itself, or is told to.
                if isinstance(term, str) and term.endswith((*":/?#[]@",)):
                    yield name, term
                elif isinstance(term, dict) and term.get("@prefix") is True:
                    yield name, str(term.get("@id"))


_ENTITY = re.compile(r"""<!ENTITY\s+([^\s%]+)\s+(?:"([^"]*)"|'([^']*)')\s*>""")
_XMLNS = re.compile(r"""\sxmlns(?::([^\s=]+))?\s*=\s*(?:"([^"]*)"|'([^']*)')""")
_DECLARED: Mapping[str, Callable[[str], Iterator[tuple[str, str]]]] = {
    "turtle": _declared_in_turtle,
    "trig": _declared_in_turtle,
    "rdfxml": _declared_in_xml,
    "jsonld": _declared_in_json,
}


def _shown(node: str, prefixes: Mapping[str, str]) -> str:
    """A term as a line of text has it."""
    term = rdf.term(node)
    if term.kind == "iri":
        return rdf.compact(node, prefixes) or f"<{node}>"
    if term.kind == "triple":
        parts = (_shown(part, prefixes) for part in (term.subject, term.predicate, term.object) if part is not None)
        return f"<<( {' '.join(parts)} )>>"
    if term.datatype is not None and term.language is None and term.datatype != rdf.XSD + "string":
        return f"{node.rpartition('^^')[0]}^^{_shown(term.datatype, prefixes)}"
    return node


def _line(quad: Quad, show: Callable[[str], str]) -> str:
    return " ".join(show(part) for part in quad if part is not None) + " ."


def _quads(graph: cg.Snapshot) -> list[Quad]:
    """All that an RDF graph says, annotations included."""
    return rdf.parse_dataset(rdf.serialize(graph, "nquads"), "nquads")


def _text(graph: cg.Snapshot, format: str, prefixes: Mapping[str, str]) -> list[str]:
    if format != _SNAPSHOT:
        terms: dict[str, str] = {}

        def show(node: str) -> str:
            if node not in terms:
                terms[node] = _shown(node, prefixes)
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


def _jsonld(graph: cg.Snapshot, document: Document, base: str | None) -> str:
    """Write with the context common to the document, never that of an individual node in an array."""
    value = json.loads(document.data) if document.data.strip() else None
    context = value.get("@context") if isinstance(value, dict) else None
    try:
        return rdf.serialize(graph, "jsonld", context=context)
    except cg.RdfSyntaxError:
        if base is None or context is None:
            raise
        # A relative @vocab or @base can need the document base that the reader had.
        contexts = context if isinstance(context, list) else [context]
        return rdf.serialize(graph, "jsonld", context=[{"@base": base}, *contexts])


def text(document: Document, *, base: str | None = None, compact: bool = False, context: bool = False) -> list[str]:
    """What the graph says, a line per statement or element in a fixed order: equal for equal graphs. If
    ``compact``, IRIs are written with the prefixes of the document, on which the lines depend then.
    ``context`` writes a JSON-LD document instead."""
    if context:
        if document.format.lower() not in _JSONLD:
            raise cg.InvalidValueError("--context is for JSON-LD files")
        return _jsonld(_graph(document, base), document, base).removesuffix("\n").split("\n")
    prefixes = _prefixes(document) if compact else rdf.PREFIXES
    return _text(_graph(document, base), document.format, prefixes)


def diff(old: Document, new: Document, *, base: str | None = None) -> list[str]:
    """The lines of :func:`text` that only one of the two has, after ``-`` or ``+``."""
    if (old.format == _SNAPSHOT) != (new.format == _SNAPSHOT):
        raise cg.InvalidValueError(f"{old.name} and {new.name} are different kinds of graphs: only one holds RDF")
    prefixes = _prefixes(new, old)
    before, after = (set(_text(_graph(d, base), d.format, prefixes)) for d in (old, new))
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
        return _merge_snapshots(ours, base, theirs, favor)
    prefixes = _prefixes(ours, theirs, base)
    root = _graph(base, iri)
    left, right = _graph(ours, iri, root), _graph(theirs, iri, root)
    conflicts: list[str] = []

    def show(node: str) -> str:
        return _shown(node, prefixes)

    def settle(conflict: cg.Conflict) -> Literal["ours", "theirs"]:
        assert conflict.edge is not None and conflict.key is not None
        predicate, _, graph = conflict.key.partition(" ")
        quad = Quad(conflict.edge[0], predicate, conflict.edge[1], graph or None)
        if favor in (None, "union"):
            conflicts.append(f"{_line(quad, show)[:-2]}: the two sides have changed what is said about this statement")
        return "theirs" if favor == "theirs" else "ours"

    merged = cg.merge(left, right, implied_nodes=True, resolve=settle)
    if favor != "union":
        lost = []
        for (subject, predicate, graph), was, mine, other in _rivals(root, left, right):
            keep, drop = (other, mine) if favor == "theirs" else (mine, other)
            lost += [Quad(subject, predicate, value, graph) for value in drop - keep]
            if favor is None:
                before, one, two = (", ".join(sorted(map(show, v))) or "no value" for v in (was, mine, other))
                place = " ".join(show(part) for part in (subject, predicate, graph) if part is not None)
                conflicts.append(f"{place}: {before} has become {one} in ours and {two} in theirs")
        if lost:
            merged = _without(merged, lost, right if favor == "theirs" else left)
    if shapes is not None:
        conflicts += _violations(shapes, left, right, merged, show)
    data = _document(merged, ours, base, theirs, prefixes, iri)
    if conflicts and ours.format in _STATEMENTS:
        data = "".join(f"# CONFLICT {line}\n" for line in conflicts).encode() + data
    elif conflicts and ours.format == "rdfxml":
        notes = "".join(f"<!-- CONFLICT {line.replace('--', '- -')} -->\n" for line in conflicts)
        data = _encoded(_decoded(Document(ours.name, data, ours.format)).rstrip() + "\n" + notes, data)
    return Merged(data, conflicts)


def _merge_snapshots(ours: Document, base: Document, theirs: Document, favor: Favor | None) -> Merged:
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

    merged = cg.merge(left, right, kind.message, timestamp=kind.timestamp, resolve=settle)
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
    reifiers = {q.subject for q in quads if q.predicate == _REIFIES and (q.object, q.graph) in terms}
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
    rdf.load_into(work, _nquads(q for q in quads if q not in dropped), "nquads")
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
    return rdf.canonicalize(_nquads(quads), "nquads")


def _nquads(quads: Iterable[Quad]) -> str:
    def full(node: str) -> str:
        return node if node.startswith(("_:", '"', "<<(")) else f"<{node}>"

    return "".join(_line(quad, full) + "\n" for quad in quads)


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
        path = r.path if r.path is None or r.path[:1] in "^(<" else show(r.path)
        why = r.constraint_component.removeprefix(shacl.SH).removesuffix("ConstraintComponent")
        if r.messages:
            why = " ".join(rdf.term(r.messages[0]).value.split())
        out.append(f"{show(r.focus_node)}{f' {path}' if path else ''}: {why} (shape {show(r.source_shape)})")
    return out


# --- writing ----------------------------------------------------------------------------------------


_UTF16 = {codecs.BOM_UTF16_LE: "utf-16-le", codecs.BOM_UTF16_BE: "utf-16-be"}


def _decoded(document: Document) -> str:
    if document.format == "rdfxml" and document.data[:2] in _UTF16:
        return document.data[2:].decode(_UTF16[document.data[:2]])
    return document.data.decode("utf-8-sig")


def _encoded(text: str, like: bytes) -> bytes:
    """The text as bytes, in the encoding of a file: UTF-8, unless it begins with a mark of UTF-16."""
    return like[:2] + text.encode(_UTF16[like[:2]]) if like[:2] in _UTF16 else text.encode()


def _document(
    merged: cg.Snapshot, ours: Document, base: Document, theirs: Document, prefixes: dict[str, str], iri: str | None
) -> bytes:
    """The merge as a text in the format of ``ours``: the first one that says it, of these: that of a side,
    that of a merge of lines, that of a merge of statements, and one that is written anew."""
    meant = rdf.canonicalize(merged)
    ways: list[Callable[[], str | None]] = [lambda: _decoded(ours)]
    if base.format == theirs.format == ours.format:
        ways += [lambda: _decoded(theirs), lambda: _merged_lines(ours, base, theirs)]
        if ours.format in _STATEMENTS:
            ways.append(lambda: _merged_statements(merged, ours, base, theirs, prefixes, iri))
    for way in ways:
        try:
            text = way()
            data = b"" if text is None else _encoded(text, ours.data)
            if text is not None and rdf.canonicalize(data, ours.format, base=iri) == meant:
                return data
        except (cg.ChronographError, UnicodeDecodeError):
            continue  # it is no document at all
    if ours.format.lower() in _JSONLD:
        return _jsonld(merged, ours, iri).encode()
    return rdf.serialize(merged, ours.format, prefixes=prefixes).encode()


def merge_lines(ours: Document, base: Document, theirs: Document) -> Merged | None:
    """What Git makes of the three texts, with its markers around conflicts, or ``None`` if there is no Git or no
    text."""
    if ours.format == _SNAPSHOT:
        return None
    with tempfile.TemporaryDirectory() as directory:
        for name, document in (("ours", ours), ("base", base), ("theirs", theirs)):
            Path(directory, name).write_bytes(document.data)
        command = ["git", "merge-file", "-p", "-q", "ours", "base", "theirs"]
        try:
            done = subprocess.run(command, capture_output=True, cwd=directory)
        except OSError:
            return None
    if done.returncode > 127:
        return None
    return Merged(done.stdout, ["lines between <<<<<<< and >>>>>>>"] * done.returncode)


def _merged_lines(ours: Document, base: Document, theirs: Document) -> str | None:
    merged = merge_lines(ours, base, theirs)
    if merged is None or merged.conflicts:
        return None
    return _decoded(Document(ours.name, merged.data, ours.format))


class _Block(NamedTuple):
    """A statement at the top level of a document, with the comments before it and the rest of its line."""

    before: str
    statement: str

    def __str__(self) -> str:
        return self.before + self.statement


_TOKEN = re.compile(
    r"""(?P<space>\s+|\#[^\r\n]*)
    |\"{3}(?:[^"\\]|\\.|"(?!""))*\"{3}|'{3}(?:[^'\\]|\\.|'(?!''))*'{3}|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'
    |<[^<>\s]*>
    |(?P<open>\{(?!\|))|(?P<close>(?<!\|)\})
    |(?P<end>\.(?=[\s\#]|\Z))
    |[^\s"'<{}.\#\\]+|\\.|.""",
    re.DOTALL | re.VERBOSE,
)
#: What ends without a dot.
_DIRECTIVE = re.compile(r"""prefix\s+[^\s:]*:\s*<[^>]*>|base\s*<[^>]*>|version\s+(?:"[^"]*"|'[^']*')""", re.IGNORECASE)
_REST_OF_LINE = re.compile(r"[^\S\r\n]*(?:#[^\r\n]*)?(?:\r\n|\r|\n)?")


def _blocks(text: str) -> tuple[list[_Block], str]:
    """The statements at the top level of a document of :data:`_STATEMENTS`, and what comes after the last one."""
    out: list[_Block] = []
    at = start = depth = 0
    begin: int | None = None
    while m := _TOKEN.match(text, at):
        at = m.end()
        if m.lastgroup == "space":
            continue
        ended = False
        if begin is None:
            begin = m.start()
            if directive := _DIRECTIVE.match(text, begin):
                at, ended = directive.end(), True
        if m.lastgroup == "open":
            depth += 1
        elif m.lastgroup == "close":
            depth -= 1
            ended = depth == 0
        elif m.lastgroup == "end":
            ended = depth == 0
        if ended:
            rest = _REST_OF_LINE.match(text, at)
            at = rest.end() if rest else at
            out.append(_Block(text[start:begin], text[begin:at]))
            start, begin, depth = at, None, 0
    return out, text[start:]


def _is_directive(block: _Block) -> bool:
    return block.statement.startswith("@") or _DIRECTIVE.match(block.statement) is not None


def _head(block: _Block) -> str:
    """What a statement is about: the prefix that it declares, its first term, or all of it if it begins with a
    blank node without a label."""
    if _is_directive(block):
        declared = re.match(r"@?([a-z]+)\s*([^\s:<\"']*)", block.statement, re.IGNORECASE)
        return f"{declared.group(1).lower()} {declared.group(2)}" if declared else block.statement
    subject = re.match(r"<[^<>\s]*>|[^\s;,\[\]()<>\"']+", block.statement)
    return subject.group() if subject else block.statement.strip()


def _merged_statements(
    merged: cg.Snapshot, ours: Document, base: Document, theirs: Document, prefixes: dict[str, str], iri: str | None
) -> str | None:
    """The statements of ``ours`` with those that ``theirs`` has changed. One that both have changed is written
    anew, from what the merge says about its subject."""
    texts = [_blocks(_decoded(document)) for document in (ours, base, theirs)]
    counts = [Counter(map(_head, blocks)) for blocks, _ in texts]
    often = {head for count in counts for head, n in count.items() if n > 1}

    def named(blocks: list[_Block]) -> dict[str, _Block]:
        heads = ((_head(block), block) for block in blocks)
        return {block.statement.strip() if head in often else head: block for head, block in heads}

    def directives(blocks: dict[str, _Block]) -> str:
        return "".join(block.statement + "\n" for block in blocks.values() if _is_directive(block))

    mine, was, other = (named(blocks) for blocks, _ in texts)
    needed: dict[str, _Block] = {}  # the prefixes of the statements that are written anew
    unknown = False

    def anew(block: _Block, side: dict[str, _Block]) -> _Block:
        nonlocal unknown
        subjects = {q.subject for q in rdf.parse_dataset(directives(side) + block.statement, ours.format, base=iri)}
        queue = {subject for subject in subjects if not subject.startswith("_:")}
        if len(queue) != 1:
            unknown = True
            return block
        about: list[Quad] = []
        while queue:
            about += (own := [q for q in quads if q.subject in queue])
            queue = {q.object for q in own if q.object.startswith("_:")} - {q.subject for q in about}
        if not about:
            return _Block("", "")
        blocks, _ = _blocks(rdf.serialize(rdf.parse(_nquads(about), "nquads"), ours.format, prefixes=prefixes))
        needed.update((_head(b), b) for b in blocks if _is_directive(b))
        return _Block(block.before, "".join(str(b) for b in blocks if not _is_directive(b)).lstrip("\r\n"))

    quads = _quads(merged)
    out: dict[str, _Block] = {}
    for name, block in mine.items():
        if name in other:
            change = other[name]
            if block == change or change == was.get(name):
                out[name] = block
            else:
                out[name] = change if block == was.get(name) else anew(block, mine)
        elif name not in was:
            out[name] = block
        elif block != was[name]:
            out[name] = anew(block, mine)
    names, at = list(out), 0
    for name, block in other.items():
        if name not in mine and (name not in was or block != was[name]):
            # After the statement that it comes after, and what ours has added there.
            while at < len(names) and names[at] not in was and names[at] not in other:
                at += 1
            names.insert(at, name)
            out[name] = anew(block, other) if name in was else block
        if name in out:
            at = names.index(name) + 1
    if unknown:
        return None
    parts = [str(out[name]) for name in names]
    declared = [i for i, name in enumerate(names) if _is_directive(out[name])]
    end = declared[-1] + 1 if declared else 0
    parts[end:end] = [f"{block.statement.strip()}\n" for name, block in needed.items() if name not in out]
    ends = [part if not part or part.endswith(("\n", "\r")) else part + "\n" for part in parts]
    tails = [tail for _, tail in texts]
    return "".join(ends) + (tails[2] if tails[0] == tails[1] else tails[0])
