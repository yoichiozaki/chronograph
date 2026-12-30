"""What the file with a merged graph looks like: the text that keeps most of what people have written, their order,
layout and comments, among those that say what the merge says.

:func:`written` knows three texts and the graph that is meant. How the graph was merged is told in ``_files.py``.
"""

from __future__ import annotations

import codecs
import io
import json
import re
import subprocess
import tempfile
from collections import Counter, defaultdict, deque
from collections.abc import Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path
from types import MappingProxyType
from typing import Any, Literal, NamedTuple
from urllib.parse import urljoin

import chronograph as cg
from chronograph import rdf
from chronograph._native import _rdf_prefixes
from chronograph.rdf import Quad

#: The formats in which a ``#`` starts a comment and a statement ends with a dot.
STATEMENTS = ("ntriples", "nquads", "turtle", "trig")
REIFIES = rdf.RDF + "reifies"

#: A property in a graph, or a quad, of which both sides have made something else, and the side that counts.
Settled = Mapping[tuple[str, str, str | None] | Quad, Literal["ours", "theirs"]]


class Document(NamedTuple):
    """A file with a graph, by the name that messages give it."""

    name: str
    data: bytes
    format: str
    #: What the readers of :mod:`chronograph.rdf` take beside that: ``contexts`` and ``expand_context`` in JSON-LD.
    options: Mapping[str, Any] = MappingProxyType({})


class Written(NamedTuple):
    data: bytes
    #: Whose text it is, or ``None`` if nothing is left of the texts of the two sides.
    kept: Literal["both", "ours", "theirs"] | None


def prefixes(*documents: Document, base: str | None = None) -> dict[str, str]:
    """The prefixes that the documents declare. The first one to use a name has it."""
    found: dict[str, str] = {}
    for document in documents:
        try:
            ld = rdf._jsonld_read(document.options.get("contexts"), document.options.get("expand_context"), None)
            declared = _rdf_prefixes(document.data, document.format, base, ld)
        except cg.InvalidValueError:
            continue  # it is a snapshot, or no graph: reading it says so
        for name, namespace in declared:
            found.setdefault(name, namespace)
    return found


def nquads(quads: Iterable[Quad]) -> str:
    def full(node: str) -> str:
        return node if node.startswith(("_:", '"', "<<(")) else f"<{node}>"

    return "".join(" ".join(full(part) for part in quad if part is not None) + " .\n" for quad in quads)


def jsonld(graph: cg.Snapshot, document: Document, base: str | None) -> str:
    """Write with the context common to the document, never that of an individual node in an array. Who reads the
    text gives the options of the ``document`` again."""
    value = json.loads(document.data) if document.data.strip() else None
    own = {"@context": value["@context"]} if isinstance(value, dict) and "@context" in value else {}
    context = own.get("@context")
    contexts, initial = document.options.get("contexts"), document.options.get("expand_context")
    if initial is not None:
        # The reader has it before the context of the document.
        first = json.loads(initial)
        first = first.get("@context", first) if isinstance(first, dict) else first
        context = [*_listed(first), *(_listed(context) if own else [])]
    try:
        text = rdf.serialize(graph, "jsonld", context=context, contexts=contexts)
    except cg.RdfSyntaxError:
        if base is None or context is None:
            raise
        # A relative @vocab or @base can need the document base that the reader had, and so can a relative URL.
        absolute = [urljoin(base, item) if isinstance(item, str) else item for item in _listed(context)]
        text = rdf.serialize(graph, "jsonld", context=[{"@base": base}, *absolute], contexts=contexts)
    if initial is None:
        return text
    # The document keeps its own context, without the initial one.
    start = '{"@context":'
    assert text.startswith(start)
    rest = text[json.JSONDecoder().raw_decode(text, len(start))[1] :]
    if own:
        return start + json.dumps(own["@context"], ensure_ascii=False, separators=(",", ":")) + rest
    return "{" + rest.removeprefix(",")


def _listed(context: Any) -> list[Any]:
    return context if isinstance(context, list) else [context]


# --- bytes ------------------------------------------------------------------------------------------


class _Form(NamedTuple):
    """How a text stands in a file. Texts have ``\\n`` at the end of a line here, unless the file has both kinds:
    then they are left as they are."""

    mark: bytes
    encoding: str
    newline: str | None

    def encoded(self, text: str) -> bytes:
        return self.mark + (text.replace("\n", "\r\n") if self.newline == "\r\n" else text).encode(self.encoding)


_UTF16 = {codecs.BOM_UTF16_LE: "utf-16-le", codecs.BOM_UTF16_BE: "utf-16-be"}


def _decoded(document: Document) -> tuple[str, bytes, str]:
    """The text, the byte order mark and the encoding of a document."""
    data = document.data
    if document.format == "rdfxml" and data[:2] in _UTF16:
        return data[2:].decode(_UTF16[data[:2]]), data[:2], _UTF16[data[:2]]
    mark = codecs.BOM_UTF8 if data.startswith(codecs.BOM_UTF8) else b""
    return data[len(mark) :].decode(), mark, "utf-8"


def _usual_newline(text: str) -> str:
    return "\r\n" if 2 * text.count("\r\n") > text.count("\n") else "\n"


def _newline(*texts: str) -> str | None:
    """The line end of the first text that has one."""
    for text in texts:
        if pairs := text.count("\r\n"):
            return "\r\n" if text.count("\n") == pairs else None
        if "\n" in text:
            break
    return "\n"


# --- one of several texts ---------------------------------------------------------------------------


def written(
    merged: cg.Snapshot,
    ours: Document,
    base: Document,
    theirs: Document,
    known: Mapping[str, str],
    iri: str | None,
    settled: Settled,
    conflicts: Sequence[str] = (),
) -> Written:
    """The merge as a text in the format of ``ours``, with the ``conflicts`` in comments: the first one that says it,
    of these: a merge of the lines, one of the statements, the text of a side, and the graph written anew with the
    prefixes in ``known`` or, in JSON-LD, the context of ``ours``."""
    meant = rdf.canonicalize(merged)
    for text, form, kept in _texts(merged, ours, base, theirs, known, iri, settled):
        try:
            if rdf.canonicalize(form.encoded(text), ours.format, base=iri, **ours.options) == meant:
                return Written(form.encoded(_noted(text, conflicts, ours.format)), kept)
        except cg.ChronographError:
            continue  # it is no document at all
    text = jsonld(merged, ours, iri) if ours.format == "jsonld" else rdf.serialize(merged, ours.format, prefixes=known)
    try:
        content, mark, encoding = _decoded(ours)
        form = _Form(mark, encoding, _newline(content))
    except UnicodeDecodeError:
        form = _Form(b"", "utf-8", "\n")
    if form.encoding != "utf-8":
        text = re.sub(r'encoding="utf-8"', 'encoding="utf-16"', text, count=1, flags=re.IGNORECASE)
    return Written(form.encoded(_noted(text, conflicts, ours.format)), None)


def _texts(
    merged: cg.Snapshot,
    ours: Document,
    base: Document,
    theirs: Document,
    known: Mapping[str, str],
    iri: str | None,
    settled: Settled,
) -> Iterator[tuple[str, _Form, Literal["both", "ours", "theirs"]]]:
    try:
        mine, mark, encoding = _decoded(ours)
        same = base.format == theirs.format == ours.format
        was, other = (_decoded(d)[0] if same else "" for d in (base, theirs))
    except UnicodeDecodeError:
        return
    form = _Form(mark, encoding, _newline(mine, other))
    if same:
        texts = [mine, was, other]
        if form.newline is not None:
            texts = [text.replace("\r\n", "\n") for text in texts]
        lines = merge_lines(*(Document(ours.name, text.encode(), ours.format) for text in texts))
        if lines is not None and not lines.conflicts:
            yield lines.data.decode(), form, "both"
        if ours.format in STATEMENTS:
            work = _Statements(ours.format, iri, settled, known)
            try:
                text = work.merged(*texts)
                yield text, form, "both"
                if (corrected := work.corrected(text, form, merged)) is not None:
                    yield corrected, form, "both"
            except cg.ChronographError:
                pass  # there are other texts
    yield mine, form._replace(newline=None), "ours"
    if same:
        yield texts[2], form, "theirs"
        yield other, form._replace(newline=None), "theirs"


def _noted(text: str, conflicts: Sequence[str], format: str) -> str:
    if conflicts and format in STATEMENTS:
        end = _usual_newline(text)
        return "".join(f"# CONFLICT {line}{end}" for line in conflicts) + text
    if conflicts and format == "rdfxml":
        # A comment of XML cannot have two hyphens in a row.
        notes = [f"<!-- CONFLICT {re.sub('-(?=-)', '- ', line)} -->" for line in conflicts]
        return _usual_newline(text).join([text.rstrip(), *notes, ""])
    return text


class Lines(NamedTuple):
    data: bytes
    conflicts: list[str]


def merge_lines(ours: Document, base: Document, theirs: Document) -> Lines | None:
    """What Git makes of the three texts, with its markers around conflicts, or ``None`` if there is no Git or no
    text."""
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
    return Lines(done.stdout, ["lines between <<<<<<< and >>>>>>>"] * done.returncode)


# --- statements in a text ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Block:
    """A statement with the comments before it and the rest of its line."""

    before: str = ""
    statement: str = ""
    #: The dot, with the space before it. A directive of SPARQL, a graph, and the last statement in a graph can do
    #: without.
    dot: str = ""
    after: str = ""
    #: The directives before it.
    prolog: str = field(default="", compare=False)
    #: For a graph in braces, what stands up to the opening one, between them, and from the closing one.
    graph: tuple[str, str, str] | None = field(default=None, compare=False)

    def __str__(self) -> str:
        return self.before + self.statement + self.dot + self.after


_NOTHING = Block()
_TOKEN = re.compile(
    r"""(?P<space>\s+|\#[^\r\n]*)
    |\"{3}(?:[^"\\]|\\.|"(?!""))*\"{3}|'{3}(?:[^'\\]|\\.|'(?!''))*'{3}|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'
    |<[^<>\s]*>
    |(?P<open>\{(?!\|))|(?P<close>(?<!\|)\})
    |(?P<end>\.(?=[\s\#]|\Z))
    |(?P<word>[^\s"'<{}.\#\\]+)|\\.|.""",
    re.DOTALL | re.VERBOSE,
)
#: What ends without a dot.
_DIRECTIVE = re.compile(r"""prefix\s+[^\s:]*:\s*<[^>]*>|base\s*<[^>]*>|version\s+(?:"[^"]*"|'[^']*')""", re.IGNORECASE)
_REST_OF_LINE = re.compile(r"[^\S\r\n]*(?:#[^\r\n]*)?(?:\r\n|\r|\n)?")


def split(text: str) -> tuple[list[Block], str]:
    """The statements at the top level of a document of :data:`STATEMENTS`, or of what stands in the braces of a
    graph, and what comes after the last one."""
    out: list[Block] = []
    prolog = ""
    at = start = depth = begin = last = inside = 0
    begun = False
    graph: tuple[str, str, str] | None = None

    def add(end: int, dot: int) -> int:
        """The statement ends at ``end``, where its dot begins, if it has one of ``dot`` characters."""
        nonlocal prolog
        stop = len(text[begin:end].rstrip()) + begin
        rest = _REST_OF_LINE.match(text, end + dot)
        following = rest.end() if rest else end + dot
        parts = (text[start:begin], text[begin:stop], text[stop : end + dot], text[end + dot : following])
        out.append(Block(*parts, prolog, graph))
        if is_directive(out[-1]):
            prolog += text[begin : end + dot] + "\n"
        return following

    while m := _TOKEN.match(text, at):
        at = m.end()
        if m.lastgroup == "space":
            continue
        if not begun:
            begun, begin, depth, graph = True, m.start(), 0, None
            if directive := _DIRECTIVE.match(text, begin):
                start = at = add(directive.end(), 0)
                begun = False
                continue
        last = m.end()
        if m.lastgroup == "open":
            depth += 1
            inside = at if depth == 1 else inside
        elif m.lastgroup == "close":
            depth -= 1
            if depth == 0:
                graph = (text[begin:inside], text[inside : m.start()], text[m.start() : at])
                start = at = add(at, 0)
                begun = False
        elif m.lastgroup == "end" and depth == 0:
            start = at = add(m.start(), 1)
            begun = False
    if begun:
        graph = None
        start = add(last, 0)
    return out, text[start:]


def _indent(block: Block) -> str:
    indent = re.split(r"[\r\n]", block.before)[-1]
    return "" if indent.strip() else indent


def is_directive(block: Block) -> bool:
    return block.statement.startswith("@") or _DIRECTIVE.match(block.statement) is not None


def head(block: Block, known: Mapping[str, str] | None = None) -> str:
    """What a statement is about: the prefix that it declares, the name of its graph, its first term, or all of it if
    it begins with a blank node without a label. ``known`` prefixes are resolved."""
    if is_directive(block):
        declared = re.match(r"@?([a-z]+)\s*([^\s:<\"']*)", block.statement, re.IGNORECASE)
        return f"{declared.group(1).lower()} {declared.group(2)}" if declared else block.statement
    text = block.statement
    if block.graph is not None:
        text = re.sub(r"graph(?![\w:.-])\s*", "", block.graph[0], flags=re.IGNORECASE)
    first = re.match(r"<[^<>\s]*>|[^\s;,\[\]()<>{\"']+", text)
    name = first.group() if first else "" if block.graph is not None else text
    prefix, colon, local = name.partition(":")
    if colon and known and prefix in known and "\\" not in local:
        name = f"<{known[prefix]}{local}>"
    return f"graph {name}" if block.graph is not None else name


# --- what a statement says --------------------------------------------------------------------------


class _Unit(NamedTuple):
    """A quad, with what is said about the blank nodes that it leads to and about itself in an annotation."""

    quad: Quad
    quads: tuple[Quad, ...]


_BLANK = re.compile(r"_:[^\s()]+")


def _units(quads: Iterable[Quad], text: str = "") -> dict[str | Quad, _Unit]:
    """The quads by keys that do not depend on the labels of blank nodes, except for those in ``text``."""
    of: defaultdict[str, list[Quad]] = defaultdict(list)
    annotations: defaultdict[tuple[str, str | None], list[str]] = defaultdict(list)
    led: set[str] = set()

    def is_open(node: str) -> bool:
        return node.startswith("_:") and node not in text

    def leads(node: str) -> list[str]:
        return [n for n in _BLANK.findall(node) if is_open(n)] if node.startswith(("_:", "<<(")) else []

    for q in quads:
        of[q.subject].append(q)
        led.update(leads(q.object))
        if q.predicate == REIFIES and is_open(q.subject):
            annotations[q.object, q.graph].append(q.subject)
    seen: set[str] = set()

    def unit(own: list[Quad]) -> None:
        found, nodes = list(own), set()
        for q in found:  # which grows
            term = rdf.triple_term(q.subject, q.predicate, q.object) if annotations else ""
            for node in (*leads(q.object), *annotations.get((term, q.graph), ())):
                if node not in nodes:
                    nodes.add(node)
                    found += of[node]
        found = list(dict.fromkeys(found))
        seen.update(nodes)
        key: str | Quad = own[0]
        if len(found) > 1 or leads(own[0].subject) or leads(own[0].object):
            key = rdf.canonicalize(nquads(found), "nquads")
            equal[key] += 1  # two nodes of which the same is said are two
            key += f"# {equal[key]}"
        out[key] = _Unit(own[0], tuple(found))

    out: dict[str | Quad, _Unit] = {}
    equal: Counter[str] = Counter()
    for node in list(of):
        if not is_open(node):
            for q in of[node]:
                unit([q])
    # Blank nodes to which nothing leads, and then those that lead to each other only.
    for roots in ([n for n in of if n not in led], list(of)):
        for node in roots:
            if is_open(node) and node not in seen:
                seen.add(node)
                unit(list(of[node]))
    return out


# --- comments ---------------------------------------------------------------------------------------


def _lines(text: str) -> list[str]:
    """Only CR, LF and CRLF end a comment. Keep each ending as written."""
    return io.StringIO(text, newline="").readlines()


def _comments(text: str) -> list[str]:
    return [line.strip() for line in _lines(text) if line.lstrip().startswith("#")]


def _merged_comments(ours: str, base: str, theirs: str) -> str:
    """The lines before a statement: those of ours, without the comments that theirs has removed, and with those that
    it has added."""
    if theirs in (base, ours):
        return ours
    if ours == base:
        return theirs
    was, mine, other = map(_comments, (base, ours, theirs))
    count, there = Counter(was), {*was, *mine}
    gone = {line for line in was if count[line] == 1} - {*other}
    new: defaultdict[str | None, list[str]] = defaultdict(list)
    place: str | None = None
    for line in _lines(theirs):
        stripped = line.strip()
        if not stripped.startswith("#"):
            continue
        if stripped in there:
            place = stripped if stripped in mine else place
        else:
            new[place].append(line if line.endswith(("\n", "\r")) else line + "\n")
    lines = _lines(ours)
    indent = lines.pop() if lines and not lines[-1].strip() and not lines[-1].endswith(("\n", "\r")) else ""
    out: list[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped not in gone:
            out.append(line)
        if stripped and stripped in new:
            if not out[-1:] or not out[-1].endswith(("\n", "\r")):
                out.append("\n")
            out += new.pop(stripped)
    if rest := [line for lines in new.values() for line in lines]:
        if out and not out[-1].endswith(("\n", "\r")):
            out.append("\n")
        out += rest
    return "".join(out) + indent


def _merged_rest(ours: str, base: str, theirs: str) -> str:
    """The comments in the rest of the line."""
    if ours.strip() in (theirs.strip(), base.strip()) or theirs.strip() == base.strip():
        return theirs if ours.strip() == base.strip() != theirs.strip() else ours
    if "#" not in ours or "#" not in theirs:
        return ours if "#" in ours else theirs
    end = ours[len(ours.rstrip("\r\n")) :] or "\n"
    return f"{ours.rstrip()}  {theirs.strip()}{end}"


# --- merging statements -----------------------------------------------------------------------------


class _Side(NamedTuple):
    blocks: list[Block]
    tail: str
    known: Mapping[str, str]


class _Placed(NamedTuple):
    """A statement of the result, with its place among those of ours, or none."""

    block: Block
    place: int | None = None


def _aligned(base: _Side, side: _Side) -> list[int | None]:
    """For each statement of a side the one of the base that it was: one about the same subject that is equal, or
    else the one with which it has most in common."""
    left: defaultdict[str, list[int]] = defaultdict(list)
    for i, block in enumerate(base.blocks):
        left[head(block, base.known)].append(i)
    out: list[int | None] = [None] * len(side.blocks)
    mine: defaultdict[str, list[int]] = defaultdict(list)
    for j, block in enumerate(side.blocks):
        mine[head(block, side.known)].append(j)
    for name, new in mine.items():
        old = left.get(name, [])
        if len(old) > 1 or len(new) > 1:
            equal: defaultdict[str, deque[int]] = defaultdict(deque)
            for i in old:
                equal[base.blocks[i].statement].append(i)
            for j in new:
                if same := equal[side.blocks[j].statement]:
                    out[j] = same.popleft()
            taken = {out[j] for j in new}
            old, new = [i for i in old if i not in taken], [j for j in new if out[j] is None]
        if any(side.blocks[j].graph is not None or is_directive(side.blocks[j]) for j in new[:1]):
            for i, j in zip(old, new, strict=False):
                out[j] = i
        elif old and new:
            for i, j in _most_alike(base.blocks, old, side.blocks, new):
                out[j] = i
    return out


def _most_alike(base: list[Block], old: list[int], side: list[Block], new: list[int]) -> Iterator[tuple[int, int]]:
    """Pairs of statements about one subject. Two with no word in common have nothing to do with each other."""

    def words(block: Block) -> set[str]:
        tokens = [m.group() for m in _TOKEN.finditer(block.statement) if m.lastgroup != "space"]
        return {token for token in tokens[1:] if token.strip(";,.[](){}|")}

    has: defaultdict[str, list[int]] = defaultdict(list)
    for i in old:
        for word in words(base[i]):
            has[word].append(i)
    pairs: list[tuple[int, int, int, int]] = []
    for n, j in enumerate(new):
        # A word that many statements have says little, and comparing all with all would take long.
        common = Counter(i for word in words(side[j]) for i in has.get(word, ())[:64])
        pairs += [(-count, abs(i - j), n, i) for i, count in common.items()]
    used_old: set[int] = set()
    used_new: set[int] = set()
    for _, _, n, i in sorted(pairs):
        if i not in used_old and n not in used_new:
            used_old.add(i)
            used_new.add(n)
            yield i, new[n]


class _Statements:
    """Merges texts statement by statement."""

    def __init__(self, format: str, iri: str | None, settled: Settled, known: Mapping[str, str]) -> None:
        self.format, self.iri, self.settled, self.known = format, iri, settled, dict(known)
        #: The directives of all sides and of what is written anew, by their heads.
        self.directives: dict[str, str] = {}

    def merged(self, ours: str, base: str, theirs: str) -> str:
        """The statements of ``ours`` with those that ``theirs`` has added, changed or removed. One that both have
        changed is written anew, unless that of a side says the same."""

        def side(text: str) -> _Side:
            blocks, tail = split(text)
            known = prefixes(self._document("".join(self._directives(blocks))), base=self.iri)
            return _Side(blocks, tail, known)

        return self._level(side(ours), side(base), side(theirs), None)

    def _document(self, text: str) -> Document:
        return Document("", text.encode(), self.format)

    def _directives(self, blocks: Iterable[Block]) -> Iterator[str]:
        for block in blocks:
            if is_directive(block):
                self.directives.setdefault(head(block), block.statement + block.dot)
                yield block.statement + block.dot + "\n"

    def _level(self, ours: _Side, base: _Side, theirs: _Side, graph: str | None) -> str:
        """The text of all, or of what stands in the braces of a graph that begins with ``graph``."""
        mine_was, other_was = _aligned(base, ours), _aligned(base, theirs)
        other_of = {i: j for j, i in enumerate(other_was) if i is not None}
        partner = [None if i is None else other_of.get(i) for i in mine_was]
        self._pair_what_both_have_added(ours, theirs, mine_was, other_was, partner)
        place = {j: i for i, j in enumerate(partner) if j is not None}
        kept = {i for i in mine_was if i is not None}

        def was(i: int | None) -> Block | None:
            return None if i is None else base.blocks[i]

        def at(j: int | None) -> Block | None:
            return None if j is None else theirs.blocks[j]

        order = list(enumerate(zip(ours.blocks, mine_was, partner, strict=True)))
        done: dict[int, Block] = {}
        # First the directives, because what is written anew uses the prefixes that the result declares.
        for directives in (True, False) if graph is None else (False,):
            for i, (block, old, new) in order:
                if is_directive(block) == directives:
                    done[i] = self._combined(block, was(old), at(new), graph)
            if directives:
                declared = [*(done[i] for i in sorted(done)), *(b for b in theirs.blocks if is_directive(b))]
                text = "".join(self._directives(declared))
                self.known = {**self.known, **prefixes(self._document(text), base=self.iri)}

        # What theirs has beside that comes after the statement that it comes after there.
        inserted: defaultdict[int, list[Block]] = defaultdict(list)
        anchor = -1
        for j, block in enumerate(theirs.blocks):
            if j in place:
                anchor = place[j]
            elif other_was[j] is None:
                inserted[anchor].append(block)
            elif other_was[j] not in kept and block != was(other_was[j]):
                inserted[anchor].append(self._combined(None, was(other_was[j]), block, graph))
        self._drop_comments_that_are_there(ours, base, theirs, done, inserted)

        out: list[_Placed] = []
        waiting = inserted[-1]
        for i, (_, old, new) in order:
            # Behind what ours has added at the same place.
            if waiting and (old is not None or new is not None or is_directive(waiting[-1])):
                out += map(_Placed, waiting)
                waiting = []
            out.append(_Placed(done[i], i))
            waiting = waiting + inserted[i]
        out += map(_Placed, waiting)
        tail = _merged_comments(ours.tail, base.tail, theirs.tail)
        return self._joined(out, tail, len(ours.blocks), graph is None)

    @staticmethod
    def _pair_what_both_have_added(
        ours: _Side,
        theirs: _Side,
        mine_was: list[int | None],
        other_was: list[int | None],
        partner: list[int | None],
    ) -> None:
        """The same statement, directives with one name, and one graph. Others stay beside each other."""

        def key(block: Block, side: _Side) -> tuple[str, str]:
            whole = block.graph is None and not is_directive(block)
            return head(block, side.known), block.statement if whole else ""

        added: defaultdict[tuple[str, str], deque[int]] = defaultdict(deque)
        for j, block in enumerate(theirs.blocks):
            if other_was[j] is None:
                added[key(block, theirs)].append(j)
        for i, block in enumerate(ours.blocks):
            if mine_was[i] is None and (same := added.get(key(block, ours))):
                partner[i] = same.popleft()

    @staticmethod
    def _drop_comments_that_are_there(
        ours: _Side, base: _Side, theirs: _Side, done: Mapping[int, Block], inserted: Mapping[int, list[Block]]
    ) -> None:
        """If both sides have added a statement below the same comment, both have it above theirs."""

        def count(side: _Side) -> Counter[str]:
            return Counter(line for text in (*(b.before for b in side.blocks), side.tail) for line in _comments(text))

        was, most = count(base), count(ours) | count(theirs)
        there = Counter(line for block in done.values() for line in _comments(block.before))
        for blocks in inserted.values():
            for n, block in enumerate(blocks):
                lines = []
                for line in _lines(block.before):
                    stripped = line.strip()
                    if stripped.startswith("#"):
                        if stripped in was and there[stripped] >= most[stripped]:
                            continue
                        there[stripped] += 1
                    lines.append(line)
                blocks[n] = replace(block, before="".join(lines))

    def _combined(self, ours: Block | None, base: Block | None, theirs: Block | None, graph: str | None) -> Block:
        """A statement of which there is at least one version of a side."""
        o, b, t = ours or _NOTHING, base or _NOTHING, theirs or _NOTHING
        if o.statement == t.statement or t.statement == b.statement:
            block = o
        elif o.statement == b.statement:
            block = t
        elif is_directive(o) or is_directive(t):
            block = o if ours else t
        elif o.graph is not None or t.graph is not None:
            block = self._combined_graph(o, b, t)
        else:
            block = self._combined_statement(o, b, t, graph)
        if block.statement:
            # The side that has removed it has not decided about the comments of what comes in its place.
            o, t = ours or b, theirs or b
        before = _merged_comments(o.before, b.before, t.before)
        after = _merged_rest(o.after, b.after, t.after)
        if not block.statement:
            before = before if "#" in before else ""
            after = after.lstrip() if "#" in after else ""
        return replace(block, before=before, after=after)

    def _combined_graph(self, o: Block, b: Block, t: Block) -> Block:
        def side(block: Block) -> _Side:
            blocks, tail = split(block.graph[1]) if block.graph is not None else ([], "")
            blocks = [replace(inner, prolog=block.prolog) for inner in blocks]
            return _Side(blocks, tail, prefixes(self._document(block.prolog), base=self.iri))

        model = o if o.graph is not None else t
        assert model.graph is not None
        start, _, end = model.graph
        inside = self._level(side(o), side(b), side(t), start)
        if (o.graph is None or t.graph is None) and not split(inside)[0]:
            return _NOTHING
        return replace(model, statement=start + inside + end, graph=(start, inside, end))

    def _says(self, block: Block, graph: str | None) -> dict[str | Quad, _Unit]:
        if not block.statement:
            return {}
        text = block.statement + (block.dot or "\n.")
        if graph is not None:
            text = f"{graph}\n{text}\n}}"
        quads = rdf.parse_dataset(block.prolog + text, self.format, base=self.iri)
        return _units(quads, block.statement)

    def _combined_statement(self, o: Block, b: Block, t: Block, graph: str | None) -> Block:
        try:
            mine, was, other = (self._says(block, graph) for block in (o, b, t))
        except cg.ChronographError:
            return o if o.statement else t
        want = {key: unit for key, unit in mine.items() if key in other or key not in was}
        want |= {key: unit for key, unit in other.items() if key not in was}
        for key, unit in list(want.items()):
            winner = self.settled.get(unit.quad) or self.settled.get((unit.quad.subject, *unit.quad[1::2]))
            if winner is not None and key not in was and key not in (mine if winner == "ours" else other):
                del want[key]
        for said, block in ((mine, o), (other, t)):
            if block.statement and said.keys() == want.keys():
                return block
        return self._anew(want.values(), graph is not None, _indent(o if o.statement else t))

    def _anew(self, units: Iterable[_Unit], inside: bool = False, indent: str = "") -> Block:
        """A statement that says this, for a place ``inside`` the braces of a graph or outside."""
        quads: list[Quad] = []
        for n, unit in enumerate(units):
            # Labels of different statements have nothing to do with one another.
            nodes = {node for q in unit.quads for part in q[:3] for node in _BLANK.findall(part) if part[0] in "_<"}
            names = {node: f"_:u{n}x{i}" for i, node in enumerate(sorted(nodes))}

            def renamed(part: str, names: Mapping[str, str] = names) -> str:
                return _BLANK.sub(lambda m: names.get(m.group(), m.group()), part) if part[0] in "_<" else part

            for q in unit.quads:
                s, p, o = map(renamed, q[:3])
                quads.append(Quad(s, p, o, None if inside else q.graph))
        if not quads:
            return _NOTHING
        text = rdf.serialize(
            rdf.parse(nquads(quads), "nquads"), "turtle" if inside else self.format, prefixes=self.known
        )
        blocks, _ = split(text)
        for _ in self._directives(blocks):
            pass
        own = "".join(str(block) for block in blocks if not is_directive(block)).strip().replace("\n", "\n" + indent)
        if own.endswith("."):
            return Block(statement=own[:-1].rstrip(), dot=" .", after="\n")
        return Block(statement=own, after="\n")

    def _joined(self, placed: list[_Placed], tail: str, count: int, top: bool) -> str:
        placed = [p for p in placed if str(p.block)]
        if top:
            placed = self._declared(placed)
        out: list[str] = []
        for n, (block, place) in enumerate(placed):
            following = placed[n + 1] if n + 1 < len(placed) else None
            dot = block.dot
            if (
                following is not None
                and block.statement
                and not dot
                and block.graph is None
                and not is_directive(block)
            ):
                dot = " ."
            text = block.before + block.statement + dot + block.after
            if not text.endswith(("\n", "\r")):
                after = place is not None and place + 1 == (following.place if following is not None else count)
                last = following is None and (not tail.strip() and (not top or after))
                if "#" in block.after or not (after or last):
                    text = text.rstrip(" \t") + "\n"
            out.append(text)
        return "".join(out) + (
            tail if top or "#" not in tail or tail.endswith(("\n", "\r", " ", "\t")) else tail + "\n"
        )

    def _declared(self, placed: list[_Placed]) -> list[_Placed]:
        """With the prefixes that a statement needs and the side that it comes from has declared."""
        there = {head(p.block) for p in placed if is_directive(p.block)}
        absent = {name.partition(" ")[2]: text for name, text in self.directives.items() if name not in there}
        absent = {name: text for name, text in absent.items() if re.match("@?prefix", text, re.IGNORECASE)}
        if not absent:
            return placed
        needed: dict[str, Block] = {}
        for block, _ in placed:
            if is_directive(block):
                continue
            for m in _TOKEN.finditer(block.statement):
                # A name with a dot in its prefix is several words.
                if m.lastgroup == "word" and ":" in m.group():
                    before = re.search(r"[^\s;,\[\]()<>{\"'^|]*\Z", block.statement[max(0, m.start() - 80) : m.start()])
                    for name in re.findall(r"([^\s:;,\[\]()^|~]*):", (before.group() if before else "") + m.group()):
                        if name in absent:
                            needed.setdefault(name, Block(statement=absent[name], after="\n"))
        end = 0
        while end < len(placed) and is_directive(placed[end].block):
            end += 1
        return [*placed[:end], *map(_Placed, needed.values()), *placed[end:]]

    def corrected(self, text: str, form: _Form, merged: cg.Snapshot) -> str | None:
        """The text, if only some of its statements do not say what the merge says, with others in their place."""
        try:
            said = _units(rdf.parse_dataset(form.encoded(text), self.format, base=self.iri))
        except cg.ChronographError:
            return None
        meant = _units(rdf.parse_dataset(rdf.serialize(merged, "nquads"), "nquads"))
        self.known = {**self.known, **prefixes(self._document(text), base=self.iri)}
        # How often the text may still say each of them. A triple may stand in it more than once, a blank node not.
        left = Counter(key.rpartition("# ")[0] for key in meant if isinstance(key, str))
        number = left.copy()
        right: set[str] = set()
        #: What each statement says, and what of that is meant, in their order.
        found: list[tuple[list[_Unit], list[_Unit]]] = []

        def is_right(key: str | Quad) -> bool:
            if isinstance(key, Quad):
                return key in meant
            name = key.rpartition("# ")[0]
            left[name] -= 1
            if left[name] < 0:
                return False
            right.add(f"{name}# {number[name] - left[name]}")
            return True

        def is_checked(block: Block) -> bool:
            # A label can have a meaning in other statements, too.
            return not is_directive(block) and "_:" not in block.statement

        def inner(block: Block) -> tuple[list[Block], str, str]:
            assert block.graph is not None
            blocks, tail = split(block.graph[1])
            return [replace(b, prolog=block.prolog) for b in blocks], tail, block.graph[0]

        def check(blocks: list[Block], graph: str | None) -> None:
            for block in blocks:
                if block.graph is not None:
                    within, _, start = inner(block)
                    check(within, start)
                elif is_checked(block):
                    says = self._says(block, graph)
                    found.append(([*says.values()], [unit for key, unit in says.items() if is_right(key)]))

        def level(blocks: list[Block], tail: str, graph: str | None) -> str:
            out = []
            for i, block in enumerate(blocks):
                if block.graph is not None:
                    within, rest, start = inner(block)
                    inside, end = level(within, rest, start), block.graph[2]
                    block = replace(block, statement=start + inside + end)
                elif is_checked(block):
                    says, units = found.pop()
                    if len(units) < len(says):
                        for place in dict.fromkeys((unit.quad.subject, unit.quad.graph) for unit in says):
                            units += absent.pop(place, [])
                        new = self._anew(units, graph is not None, _indent(block))
                        block = replace(block, statement=new.statement, dot=new.dot)
                out.append(_Placed(block, i))
            if graph is None:
                out += [_Placed(replace(self._anew(units), before="\n")) for units in absent.values()]
            return self._joined(out, tail, len(blocks), graph is None)

        blocks, tail = split(text)
        check(blocks, None)
        found.reverse()
        absent: defaultdict[tuple[str, str | None], list[_Unit]] = defaultdict(list)
        for key, unit in meant.items():
            if key not in said and key not in right:
                absent[unit.quad.subject, unit.quad.graph].append(unit)
        return level(blocks, tail, None)
