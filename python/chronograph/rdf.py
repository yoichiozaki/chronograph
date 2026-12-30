"""RDF interchange: read and write N-Triples, N-Quads, Turtle, TriG, RDF/XML and JSON-LD 1.1, canonicalize
with RDFC-1.0, and inspect the terms and triples a snapshot holds.

A snapshot holds RDF as a directed multigraph: every subject and object is a node whose ID is
the term's *node ID* (an IRI as it is, ``_:label`` for a blank node, the canonical N-Triples
form of a literal or triple term), and every triple is one parallel edge of weight 1 keyed by
the predicate IRI (``"<predicate> <graph>"`` in a named graph, see :func:`edge_key`).
Annotations with literal values (``:s :p :o {| :source "A" |}``) become the attributes of the
triple's edge. Blank nodes get stable labels derived from RDFC-1.0 hashes, so isomorphic
documents give equal ``content_digest()`` values. See ``docs/rdf.md`` for the full mapping.

Wherever versions or changes of RDF are combined (``merge``, ``merge_changes``, ``Graph.apply_diff``,
``rebase``, ``amend``, ``revert``, ``Repository.publish`` and ``Repository.transaction``), pass
``implied_nodes=True``: a term is there as long as a triple has it.

Example::

    from chronograph import rdf

    s = rdf.parse('<http://ex/a> <http://ex/p> "x"@en .', "turtle")
    assert rdf.triples(s) == [rdf.Triple("http://ex/a", "http://ex/p", '"x"@en')]
    assert rdf.term('"x"@en').language == "en"
"""

from __future__ import annotations

import datetime
import decimal
import json
import operator
import os
import pathlib
import re
import sys
import types
from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal, NamedTuple, SupportsIndex, TypeAlias, TypeVar, overload

from chronograph import _interop
from chronograph._errors import InvalidValueError, LimitExceededError
from chronograph._native import (
    _RDF_ATTRIBUTE_NAMESPACE,
    Graph,
    Snapshot,
    _rdf_append_into,
    _rdf_blank,
    _rdf_canonicalize,
    _rdf_compact,
    _rdf_compare,
    _rdf_double,
    _rdf_expand,
    _rdf_from_terms,
    _rdf_graphs,
    _rdf_iri,
    _rdf_jsonld,
    _rdf_literal,
    _rdf_load_into,
    _rdf_parse,
    _rdf_parse_quads,
    _rdf_quads,
    _rdf_serialize,
    _rdf_term,
    _rdf_to_terms,
    _rdf_triple,
    _rdf_xsd,
    _watched,
)

__all__ = [
    "ATTRIBUTE_NAMESPACE",
    "OWL",
    "PREFIXES",
    "RDF",
    "RDFS",
    "XSD",
    "Format",
    "GraphSelection",
    "JsonLdContext",
    "NativeValue",
    "Quad",
    "RdfDirection",
    "Source",
    "Term",
    "Triple",
    "append_into",
    "blank",
    "canonicalize",
    "compact",
    "compare",
    "edge_key",
    "expand",
    "from_rdflib",
    "graphs",
    "iri",
    "is_well_formed",
    "jsonld_compact",
    "jsonld_expand",
    "literal",
    "load_into",
    "parse",
    "parse_dataset",
    "quads",
    "serialize",
    "term",
    "to_rdflib",
    "triple_term",
    "triples",
    "value",
]

if TYPE_CHECKING:
    import rdflib
else:
    # What the annotations mean at run time (typing.get_type_hints): rdflib is optional.
    rdflib = types.SimpleNamespace(Graph=Iterable, Dataset=Iterable)

RDF = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
"""The RDF namespace."""
RDFS = "http://www.w3.org/2000/01/rdf-schema#"
"""The RDF Schema namespace."""
XSD = "http://www.w3.org/2001/XMLSchema#"
"""The XML Schema datatypes namespace."""
OWL = "http://www.w3.org/2002/07/owl#"
"""The OWL namespace."""
ATTRIBUTE_NAMESPACE: str = _RDF_ATTRIBUTE_NAMESPACE
"""The namespace of annotation properties for attribute keys that are not IRIs: the attribute
``source`` is the property ``<https://yoichiozaki.github.io/chronograph/attr#source>``."""
PREFIXES: Mapping[str, str] = types.MappingProxyType(
    {"attr": ATTRIBUTE_NAMESPACE, "owl": OWL, "rdf": RDF, "rdfs": RDFS, "xsd": XSD}
)
"""The prefixes :func:`serialize`, :func:`expand` and :func:`compact` know without being told
(read-only: pass others as ``prefixes``)."""

Format: TypeAlias = Literal["ntriples", "nquads", "turtle", "trig", "rdfxml", "jsonld"]
"""A format name. Also accepted: ``nt``, ``n-triples``, ``nq``, ``n-quads``, ``ttl``, ``rdf/xml``, ``rdf-xml``,
``xml``, ``json-ld`` and the media types ``application/n-triples``, ``application/n-quads``, ``text/turtle``,
``application/trig``, ``application/rdf+xml`` and ``application/ld+json`` (case-insensitive)."""
JsonLdContext: TypeAlias = str | Mapping[str, object]
"""A JSON-LD context document as JSON text or a dictionary with an ``@context`` entry."""
RdfDirection: TypeAlias = Literal["i18n-datatype", "compound-literal"]
"""Experimental JSON-LD 1.1 mappings of ``@direction`` to RDF."""
Source: TypeAlias = str | bytes | bytearray | memoryview | os.PathLike[str]
"""A document: its text (``str``), its UTF-8 bytes (or UTF-16 with a byte order mark for RDF/XML),
or the path of a file (``os.PathLike``, for example :class:`pathlib.Path`; a plain ``str`` is
always the text itself)."""
GraphSelection: TypeAlias = str | Iterable[str | None] | None
"""The graphs of a dataset that are read as one RDF graph: the default graph (``None``), the named
graph with a node ID, or the union of several of them, with every triple once."""
NativeValue: TypeAlias = str | bool | int | decimal.Decimal | float | datetime.date | datetime.datetime
"""The Python value of a literal (see :func:`value`)."""

_EXTENSIONS = {
    ".nt": "ntriples",
    ".nq": "nquads",
    ".ttl": "turtle",
    ".trig": "trig",
    ".rdf": "rdfxml",
    ".owl": "rdfxml",
    ".xml": "rdfxml",
    ".jsonld": "jsonld",
}

_V = TypeVar("_V")


class Triple(NamedTuple):
    """A triple as node IDs: the subject, the predicate IRI and the object."""

    subject: str
    predicate: str
    object: str


class Quad(NamedTuple):
    """A quad as node IDs: :class:`Triple` fields plus the graph name (``None`` for the default
    graph)."""

    subject: str
    predicate: str
    object: str
    graph: str | None


@dataclass(frozen=True)
class Term:
    """An RDF term decoded from its node ID (see :func:`term`)."""

    node_id: str
    """The node ID the term was decoded from."""
    kind: Literal["iri", "blank", "literal", "triple"]
    """What the term is."""
    value: str
    """The IRI, the blank node label (without ``_:``), the lexical form of a literal, or the node
    ID of a triple term."""
    datatype: str | None = None
    """The datatype IRI of a literal (``rdf:langString`` / ``rdf:dirLangString`` for
    language-tagged strings)."""
    language: str | None = None
    """The language tag of a literal (lower case), if any."""
    direction: Literal["ltr", "rtl"] | None = None
    """The initial text direction of a literal, if any."""
    subject: str | None = None
    """The subject node ID of a triple term."""
    predicate: str | None = None
    """The predicate IRI of a triple term."""
    object: str | None = None
    """The object node ID of a triple term."""


def _graph_names(graph: GraphSelection) -> list[str | None]:
    return [graph] if graph is None or isinstance(graph, str) else list(graph)


def _output_graph(graph: GraphSelection | types.EllipsisType) -> str | list[str | None] | None:
    if graph is ...:
        return None
    return graph if isinstance(graph, str) else _graph_names(graph)


def _selection(graphs: list[str | None]) -> str | tuple[str | None, ...] | None:
    return graphs[0] if len(graphs) == 1 else tuple(graphs)


def _read(source: Source, format: str | None) -> tuple[str | bytes | bytearray | memoryview, str]:
    if isinstance(source, os.PathLike):
        path = pathlib.Path(source)
        if format is None:
            format = _EXTENSIONS.get(path.suffix.lower())
            if format is None:
                raise InvalidValueError(
                    f"cannot tell the RDF format of {str(path)!r} from its extension "
                    "(.nt, .nq, .ttl, .trig, .rdf, .owl, .xml, .jsonld); pass format="
                )
        return path.read_bytes(), format
    if format is None:
        if not isinstance(source, str):
            memoryview(source)  # TypeError for what is no document in any format
        raise InvalidValueError("format is required for RDF text (it is inferred only for paths)")
    return source, format


def _no_document(format: str | None, base: str | None) -> None:
    if format is not None or base is not None:
        raise InvalidValueError("format and base are for documents, and a snapshot is given")


def _check_graph(graph: str | None) -> None:
    if graph is not None and term(graph).kind not in ("iri", "blank"):
        raise InvalidValueError(f"a graph name must be an IRI or a blank node, not {graph!r}")


def _context_text(value: JsonLdContext | list[object], *, initial: bool = False) -> str:
    if isinstance(value, str):
        return str.__str__(value)
    if not isinstance(value, Mapping) and not (initial and isinstance(value, list)):
        raise TypeError("a JSON-LD context document must be JSON text or a mapping")

    # Read each yielded value before advancing the mapping. A small Python DAG
    # can denote a huge JSON tree, so bound that conversion before json.dumps.
    remaining = 4_000_000

    def copy(item: object, depth: int) -> object:
        nonlocal remaining
        if depth > 64:
            raise InvalidValueError("JSON-LD context nesting exceeds 64 levels")
        remaining -= 16 + (str.__len__(item) if isinstance(item, str) else 0)
        if remaining < 0:
            raise LimitExceededError("JSON-LD context conversion work limit exceeded")
        if isinstance(item, str):
            return str.__str__(item)
        if item is None or isinstance(item, (bool, int, float)):
            return item
        if isinstance(item, Mapping):
            obj: dict[str, object] = {}
            for key, child in _entries("context", item):
                if not isinstance(key, str):
                    raise TypeError("a JSON-LD context key must be a str")
                name = str.__str__(key)
                if name in obj:
                    raise InvalidValueError(f"duplicate JSON-LD context key {name!r}")
                remaining -= len(name)
                obj[name] = copy(child, depth + 1)
            return obj
        if isinstance(item, Sequence) and not isinstance(item, (bytes, bytearray, memoryview)):
            return [copy(child, depth + 1) for child in item]
        raise TypeError(f"a JSON-LD context cannot contain a {type(item).__name__}")

    document = copy(value, 0)
    try:
        return json.dumps(document, allow_nan=False, separators=(",", ":"))
    except (RecursionError, ValueError) as error:
        raise InvalidValueError(f"invalid JSON-LD context: {error}") from error


def _jsonld_contexts(contexts: Mapping[str, JsonLdContext] | None) -> list[tuple[str, str]]:
    remote = []
    for url, value in _entries("contexts", contexts):
        if not isinstance(url, str):
            raise TypeError("a JSON-LD context URL must be a str")
        remote.append((str.__str__(url), _context_text(value)))
    return remote


def _jsonld_read(
    contexts: Mapping[str, JsonLdContext] | None,
    expand_context: JsonLdContext | list[object] | None,
    rdf_direction: RdfDirection | None,
) -> tuple[list[tuple[str, str]], str | None, str | None] | None:
    if contexts is None and expand_context is None and rdf_direction is None:
        return None
    remote = _jsonld_contexts(contexts)
    initial = None if expand_context is None else _context_text(expand_context, initial=True)
    return remote, initial, rdf_direction


def jsonld_expand(
    document: Source,
    *,
    base: str | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
) -> str:
    """Expand JSON-LD text, bytes or a path to a JSON array as text, without converting to RDF.
    Contexts and ``base`` work as in :func:`parse`. Nothing is fetched."""
    data, _ = _read(document, "jsonld")
    return _rdf_jsonld(data, base, _jsonld_read(contexts, expand_context, None))


def jsonld_compact(
    document: Source,
    context: JsonLdContext | list[object],
    *,
    base: str | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    compact_arrays: bool = True,
    compact_to_relative: bool = True,
) -> str:
    """Expand as in :func:`jsonld_expand`, then compact with ``context`` and return JSON text.
    Use ``compact_arrays=False`` to keep singleton arrays or ``compact_to_relative=False``
    to keep identifiers absolute instead of making them relative to ``base``."""
    data, _ = _read(document, "jsonld")
    return _rdf_jsonld(
        data,
        base,
        _jsonld_read(contexts, expand_context, None),
        _context_text(context, initial=True),
        _interop._switch("compact_arrays", compact_arrays),
        _interop._switch("compact_to_relative", compact_to_relative),
    )


def parse(
    source: Source,
    format: Format | str | None = None,
    *,
    base: str | None = None,
    message: str = "",
    work_limit: SupportsIndex | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    rdf_direction: RdfDirection | None = None,
    dropped: Literal["ignore", "error"] | Callable[[dict[str, str | int]], object] = "ignore",
) -> Snapshot:
    """The snapshot of an RDF document: the root of a new lineage (a directed multigraph),
    committed with ``message``. ``format`` may be omitted for a path with a known extension.
    ``base`` resolves relative IRIs in Turtle, TriG, RDF/XML and JSON-LD. ``work_limit`` bounds the
    RDFC-1.0 work that labels blank nodes (default ``1_000_000 + 1_000`` per blank node).

    JSON-LD 1.1 never fetches a URL. Supply ``contexts`` (absolute URL to document with
    ``@context``, as a dict or JSON text), including any scoped or imported contexts.
    ``expand_context`` supplies an initial context (a URL, JSON text, dict or list).
    ``rdf_direction`` maps ``@direction`` to RDF; by default JSON-LD 1.1 ignores it.

    JSON-LD and RDF/XML can silently omit statements. Set ``dropped="error"`` to raise
    :class:`~chronograph.RdfSyntaxError` at the first omission, or pass a callable to receive
    a dictionary for each of the first 100: ``reason``, ``value``, ``line``, ``column``,
    ``offset`` and the total ``count``. The default ``"ignore"`` keeps the usual result.

    :class:`~chronograph.RdfSyntaxError` (with ``line``, ``column`` and ``offset``) for
    malformed input, :class:`~chronograph.LimitExceededError` when the work limit is exceeded.
    """
    data, fmt = _read(source, format)
    ld = _jsonld_read(contexts, expand_context, rdf_direction)
    return _rdf_parse(data, fmt, base, message, work_limit, ld, dropped=dropped)


def parse_dataset(
    source: Source,
    format: Format | str | None = None,
    *,
    base: str | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    rdf_direction: RdfDirection | None = None,
    dropped: Literal["ignore", "error"] | Callable[[dict[str, str | int]], object] = "ignore",
) -> list[Quad]:
    """The quads of an RDF document in document order, without building a snapshot. Blank
    nodes keep the document's labels (Turtle, TriG and RDF/XML label the others ``g0``, ``g1``,
    ..., leaving out the numbers of labels that occur anywhere in the document), and annotations
    stay reifying triples. JSON-LD expands the whole document first and returns distinct sorted
    quads. Options and errors as for :func:`parse`."""
    data, fmt = _read(source, format)
    ld = _jsonld_read(contexts, expand_context, rdf_direction)
    return [Quad(*q) for q in _watched(_rdf_parse_quads(data, fmt, base, ld, dropped=dropped))]


def load_into(
    graph: Graph,
    source: Source,
    format: Format | str | None = None,
    *,
    base: str | None = None,
    work_limit: SupportsIndex | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    rdf_direction: RdfDirection | None = None,
    dropped: Literal["ignore", "error"] | Callable[[dict[str, str | int]], object] = "ignore",
) -> None:
    """Replaces the content of ``graph`` (a directed multigraph workspace) with a document,
    changing only what differs: the next commit's :func:`~chronograph.diff` is exactly the
    triple-level change. Unchanged blank node structures keep their labels. All or nothing:
    on error ``graph`` is unchanged. Arguments and errors as for :func:`parse`;
    :class:`~chronograph.GraphKindError` if ``graph`` is not a directed multigraph."""
    data, fmt = _read(source, format)
    ld = _jsonld_read(contexts, expand_context, rdf_direction)
    _rdf_load_into(graph, data, fmt, base, work_limit, ld, dropped=dropped)


def append_into(
    graph: Graph,
    source: Source,
    format: Format | str | None = None,
    *,
    base: str | None = None,
    work_limit: SupportsIndex | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    rdf_direction: RdfDirection | None = None,
    dropped: Literal["ignore", "error"] | Callable[[dict[str, str | int]], object] = "ignore",
) -> None:
    """Adds a document to the content of ``graph`` (a directed multigraph workspace). The result is
    the RDF merge of the two: blank nodes, ``base`` and prefixes are local to a document, so its
    blank nodes are new ones whatever their labels (also inside triple terms and as names of
    graphs), and a triple that ``graph`` has already stays one triple. ``graph`` then holds exactly
    what :func:`load_into` of one document with the statements of both would give it; in
    particular, a triple annotated by both keeps the two annotations as the triples of two
    reifiers, not as attributes.

    All or nothing: on error ``graph`` and its uncommitted changes are as before. Only what the
    document changes is written, so what RDF does not see (weights, attributes of nodes) stays as it
    is, and the cost does not follow the size of ``graph``. ``work_limit`` bounds the labelling of
    the blank nodes that the document brings or concerns. Arguments and errors as for
    :func:`load_into`."""
    data, fmt = _read(source, format)
    ld = _jsonld_read(contexts, expand_context, rdf_direction)
    _rdf_append_into(graph, data, fmt, base, work_limit, ld, dropped=dropped)


def _entries(name: str, mapping: Mapping[str, _V] | None) -> Iterable[tuple[str, _V]]:
    """The entries of the optional argument ``name``, for a native function, which compares the names by their
    characters. Only ``None`` stands for no entries: the truth value of a mapping can mean anything, or
    raise."""
    if mapping is None:
        return ()
    if not isinstance(mapping, Mapping):
        raise TypeError(f"{name} must be a mapping, not {type(mapping).__name__}")
    # As the native functions read them: a dict as it is now, unless its class has its own idea of its entries.
    return [*dict.items(mapping)] if getattr(type(mapping), "items", None) is dict.items else mapping.items()


def serialize(
    snapshot: Snapshot,
    format: Format | str = "turtle",
    *,
    prefixes: Mapping[str, str] | None = None,
    graph: GraphSelection | types.EllipsisType = ...,
    context: JsonLdContext | list[object] | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    compact_arrays: bool = True,
    use_native_types: bool = False,
    use_rdf_type: bool = False,
    rdf_direction: RdfDirection | None = None,
) -> str:
    """The RDF a snapshot holds, as text: canonical N-Triples or N-Quads (sorted lines,
    byte-for-byte deterministic), readable Turtle, TriG or RDF/XML, or JSON-LD. ``prefixes``
    (prefix → namespace) extend :data:`PREFIXES` in Turtle, TriG and RDF/XML, where only the
    prefixes used are declared. Omit ``graph`` for the whole dataset, or select the default
    graph (``None``), a named graph, several graphs or ``"union"`` for all. A selection
    writes each triple once in the default graph, including the selected reifiers.

    JSON-LD is expanded unless ``context`` supplies a dictionary, list, JSON text or a URL
    in ``contexts``. The compact document includes that context as ``@context``. Pass
    ``compact_arrays=False`` to keep single values in arrays. No contexts are fetched.
    ``use_native_types`` writes native booleans and numbers (which can change
    lexical forms and datatypes), ``use_rdf_type`` keeps ``rdf:type`` as a property instead of
    ``@type``, and ``rdf_direction`` recognizes the corresponding direction mapping.
    Triple terms and RDF 1.2 directional strings have no JSON-LD 1.1 representation, and RDF/XML
    has none for some predicates and characters: both are refused.

    :class:`~chronograph.InvalidValueError` for a snapshot RDF or the chosen format cannot
    represent (node attributes, isolated nodes, weights other than 1, keys that are not predicate
    IRIs, literal subjects, attribute values without a literal form, predicates without an XML
    local name in RDF/XML, or named graphs in N-Triples, Turtle or RDF/XML);
    :class:`~chronograph.GraphKindError` unless the snapshot is a directed multigraph.
    """
    native = _interop._switch("use_native_types", use_native_types)
    ordinary = _interop._switch("use_rdf_type", use_rdf_type)
    compact = _interop._switch("compact_arrays", compact_arrays)
    ld = None
    if native or ordinary or rdf_direction is not None or context is not None or contexts is not None or not compact:
        text = None if context is None else _context_text(context, initial=True)
        ld = (native, ordinary, rdf_direction, text, _jsonld_contexts(contexts), compact)
    return _rdf_serialize(snapshot, format, [*_entries("prefixes", prefixes)], ld, _output_graph(graph))


def _default_graph(dataset: Any) -> Any:
    """The default graph of an rdflib ``Dataset``, which older versions call its default context."""
    return dataset.default_graph if hasattr(dataset, "default_graph") else dataset.default_context


def _dataset_quads(dataset: Any) -> Iterator[tuple[Any, ...]]:
    """The quads of an rdflib ``Dataset`` (or ``ConjunctiveGraph``), with ``None`` as the name of the
    default graph. Depending on the class and the version of rdflib, a graph is given by its name
    or as an object with an ``identifier``, and the default graph like the others or by ``None``."""
    default = _default_graph(dataset).identifier
    for s, p, o, graph in dataset.quads((None, None, None, None)):
        name = getattr(graph, "identifier", graph)
        yield s, p, o, None if name == default else name


def from_rdflib(graph: rdflib.Graph, *, message: str = "", work_limit: SupportsIndex | None = None) -> Snapshot:
    """The snapshot of an ``rdflib.Graph``, whose triples become the default graph, or of an
    ``rdflib.Dataset`` with its named graphs: the root of a new lineage, committed with ``message``.
    It has the content that :func:`parse` gives for the same RDF as text, so blank nodes get labels
    that depend on what is said about them, not those of rdflib. Prefixes are not kept, nor are
    named graphs without triples.

    :class:`~chronograph.InvalidValueError` names the first triple that is not RDF: rdflib takes
    relative and malformed IRIs, literals as subjects, and the variables and formulas of N3.
    ``work_limit`` and :class:`~chronograph.LimitExceededError` as for :func:`parse`."""
    rdflib = sys.modules.get("rdflib")  # imported by whoever made a graph
    if rdflib is None or not isinstance(graph, rdflib.Graph):
        raise TypeError(f"graph must be an rdflib Graph or Dataset, not {type(graph).__name__}")
    quads = _dataset_quads(graph) if hasattr(graph, "quads") else graph.triples((None, None, None))
    return _rdf_from_terms(quads, (rdflib.URIRef, rdflib.BNode, rdflib.Literal), message, work_limit)


@overload
def to_rdflib(snapshot: Snapshot, *, dataset: Literal[False] = False) -> rdflib.Graph: ...
@overload
def to_rdflib(snapshot: Snapshot, *, dataset: Literal[True]) -> rdflib.Dataset: ...
@overload
def to_rdflib(snapshot: Snapshot, *, dataset: bool) -> rdflib.Graph: ...
def to_rdflib(snapshot: Snapshot, *, dataset: bool = False) -> rdflib.Graph:
    """The RDF a snapshot holds as a new ``rdflib.Graph`` or, with ``dataset=True``, as an
    ``rdflib.Dataset`` with the named graphs: the triples that :func:`serialize` writes, added in
    sorted order, with the labels of the blank nodes and the lexical forms of the literals as they
    are. Requires ``rdflib``.

    :class:`~chronograph.InvalidValueError` for a snapshot that is not RDF (see
    :func:`serialize`), for named graphs without ``dataset=True``, and for what rdflib cannot
    hold: strings with a base direction, triple terms, which the annotations of triples (the
    attributes of their edges) need, an ``xsd:token`` or ``xsd:normalizedString`` with white space
    that it would replace, and a graph with the name that it gives to the default graph,
    ``urn:x-rdflib:default``."""
    _interop._require_snapshot(snapshot)
    dataset = _interop._switch("dataset", dataset)
    try:
        import rdflib
    except ImportError as exc:
        raise ImportError("to_rdflib requires rdflib (pip install rdflib)") from exc
    plain, quads = _rdf_to_terms(snapshot)
    terms: list[rdflib.URIRef | rdflib.BNode | rdflib.Literal] = []
    for kind, text, language, datatype in _watched(plain):
        if kind == "literal":
            literal = rdflib.Literal(text, lang=language, datatype=datatype, normalize=False)
            if str(literal) != text:
                raise InvalidValueError(
                    f"rdflib cannot hold the literal {text!r} of type {datatype}: it makes it {literal!r}"
                )
            terms.append(literal)
        else:
            terms.append(rdflib.URIRef(text) if kind == "iri" else rdflib.BNode(text))
    names = sorted({name for _, _, _, name in _watched(quads) if name is not None})
    if names and not dataset:
        raise InvalidValueError(f"the snapshot has named graphs, such as {terms[names[0]]!r}: pass dataset=True")
    graph = rdflib.Dataset() if dataset else rdflib.Graph()
    graphs: dict[int | None, rdflib.Graph] = {None: graph}
    if isinstance(graph, rdflib.Dataset):
        default = _default_graph(graph)
        if any(terms[name] == default.identifier for name in names):
            raise InvalidValueError(
                f"rdflib cannot hold the named graph {default.identifier!r}: that is what it calls the default graph"
            )
        graphs = {None: default, **{name: graph.graph(terms[name]) for name in names}}
    graph.addN((terms[s], terms[p], terms[o], graphs[name]) for s, p, o, name in _watched(quads))
    return graph


def canonicalize(
    source: Snapshot | Source,
    format: Format | str | None = None,
    *,
    base: str | None = None,
    graph: GraphSelection | types.EllipsisType = ...,
    hash: Literal["sha256", "sha384"] = "sha256",
    work_limit: SupportsIndex | None = None,
    contexts: Mapping[str, JsonLdContext] | None = None,
    expand_context: JsonLdContext | list[object] | None = None,
    rdf_direction: RdfDirection | None = None,
    dropped: Literal["ignore", "error"] | Callable[[dict[str, str | int]], object] = "ignore",
) -> str:
    """The RDFC-1.0 canonical N-Quads of a snapshot or a document: isomorphic datasets give
    equal text. ``hash`` is the RDFC-1.0 hash algorithm; ``work_limit`` bounds the work
    (default ``1_000_000 + 1_000`` per blank node) and :class:`~chronograph.LimitExceededError`
    says when it is exceeded. ``format``, ``base``, ``dropped`` and the JSON-LD options are for documents,
    as for :func:`parse`. ``graph`` selects graphs as in :func:`serialize` before canonicalization."""
    names = _output_graph(graph)
    ld = _jsonld_read(contexts, expand_context, rdf_direction)
    if isinstance(source, Snapshot):
        _no_document(format, base)
        if ld is not None:
            raise InvalidValueError("JSON-LD options are for documents, and a snapshot is given")
        return _rdf_canonicalize(source, None, None, hash, work_limit, graph=names, dropped=dropped)
    data, fmt = _read(source, format)
    return _rdf_canonicalize(data, fmt, base, hash, work_limit, ld, graph=names, dropped=dropped)


def quads(snapshot: Snapshot) -> list[Quad]:
    """Every quad of a snapshot that holds RDF, sorted by subject, object and edge key.
    :class:`~chronograph.GraphKindError` unless the snapshot is a directed multigraph, and
    :class:`~chronograph.InvalidValueError` if one of its parallel edges is no triple. Weights,
    attributes and nodes without triples, which only :func:`serialize` refuses, do not matter."""
    return [Quad(*q) for q in _watched(_rdf_quads(snapshot))]


def triples(snapshot: Snapshot, graph: str | None = None) -> list[Triple]:
    """The triples of the default graph, or of the named graph with node ID ``graph``, sorted
    like :func:`quads`. :class:`~chronograph.InvalidValueError` for a ``graph`` that cannot name
    one (it must be an IRI or a blank node), and if a parallel edge of that graph is no triple."""
    _check_graph(graph)
    return [Triple(s, p, o) for s, p, o, _ in _watched(_rdf_quads(snapshot, [graph]))]


def graphs(snapshot: Snapshot) -> list[str]:
    """The node IDs of the named graphs that hold at least one triple, sorted.
    :class:`~chronograph.InvalidValueError` if a parallel edge whose key names a graph is no
    triple."""
    return _rdf_graphs(snapshot)


def edge_key(predicate: str, graph: str | None = None) -> str:
    """The key of the parallel edge that stores a triple with ``predicate`` in the default
    graph, or in the named graph with node ID ``graph``. For example
    ``snapshot.parallel_edge(s, o, rdf.edge_key(p))[1]`` are the triple's annotations."""
    predicate, graph = iri(predicate), _interop._exact_id(graph)
    _check_graph(graph)
    return predicate if graph is None else f"{predicate} {graph}"


def term(node_id: str) -> Term:
    """The term a node ID denotes. :class:`~chronograph.InvalidValueError` unless ``node_id``
    is an absolute IRI, ``_:label`` or the canonical N-Triples form of a literal or a triple
    term (so every term has exactly one node ID)."""
    kind, val, datatype, language, direction, subject, predicate, obj = _rdf_term(node_id)
    return Term(_interop._exact_id(node_id), kind, val, datatype, language, direction, subject, predicate, obj)


def iri(value: str) -> str:
    """The node ID of an IRI (the IRI itself), after checking that it is absolute (RFC 3987)."""
    return _rdf_iri(value)


def blank(label: str) -> str:
    """The node ID ``_:label`` of a blank node, after checking the label."""
    return _rdf_blank(label)


# Python refuses to convert an int of many digits from and to a str. The limit, never below 640
# digits, is a setting of the whole process, so these conversions stay below it.


def _integer_text(value: int) -> str:
    """The decimal digits of an ``int`` of any size, or of the number that an instance of a subclass
    stores, whatever methods the subclass has."""
    number = operator.index(value)
    if number.bit_length() <= 2048:
        return str(number)
    # Halves of the digits, then halves of those, down to groups of 600 of them.
    parts = [abs(number)]
    bases = [10**600]
    while bases[-1] <= parts[0]:
        bases.append(bases[-1] ** 2)
    for base in reversed(bases):
        parts = [half for part in parts for half in divmod(part, base)]
    digits = "".join(str(part).rjust(600, "0") for part in parts).lstrip("0")
    return "-" + digits if number < 0 else digits


def _integer(text: str) -> int:
    """The ``int`` with the canonical digits ``text``, of any length: groups of 600 digits, then twice
    as many at a time, which takes less than quadratic time."""
    digits = text.removeprefix("-")
    groups = [int(digits[max(end - 600, 0) : end]) for end in range(len(digits), 0, -600)]
    base = 10**600
    while len(groups) > 1:
        if len(groups) % 2:
            groups.append(0)
        groups = [low + high * base for low, high in zip(groups[::2], groups[1::2], strict=True)]
        base *= base
    return -groups[0] if text.startswith("-") else groups[0]


def literal(
    value: NativeValue,
    datatype: str | None = None,
    *,
    language: str | None = None,
    direction: Literal["ltr", "rtl"] | None = None,
) -> str:
    """The node ID of a literal. With a ``str``, ``value`` is the lexical form of an
    ``xsd:string``, of a literal of ``datatype``, or of a string with a ``language`` tag (and
    ``direction``). Other values pick their datatype and canonical form: ``bool`` →
    ``xsd:boolean``, ``int`` → ``xsd:integer``, :class:`~decimal.Decimal` → ``xsd:decimal``,
    ``float`` → ``xsd:double``, :class:`~datetime.datetime` → ``xsd:dateTime`` and
    :class:`~datetime.date` → ``xsd:date``."""
    if isinstance(value, str):
        return _rdf_literal(value, datatype, language, direction)
    if datatype is not None or language is not None or direction is not None:
        raise InvalidValueError("a datatype or language tag needs the lexical form as a str")
    lexical: str
    if isinstance(value, bool):
        lexical, datatype = ("true" if value else "false"), XSD + "boolean"
    elif isinstance(value, int):
        lexical, datatype = _integer_text(value), XSD + "integer"
    elif isinstance(value, float):
        lexical, datatype = _rdf_double(value), XSD + "double"
    elif isinstance(value, decimal.Decimal):
        value = decimal.Decimal(value)  # what an instance of a subclass stores
        if not value.is_finite():
            raise InvalidValueError(f"xsd:decimal has no value {value}")
        lexical, datatype = format(value, "f"), XSD + "decimal"
    elif isinstance(value, datetime.datetime):
        lexical, datatype = value.isoformat(), XSD + "dateTime"
    elif isinstance(value, datetime.date):
        lexical, datatype = value.isoformat(), XSD + "date"
    else:
        raise TypeError(f"no RDF literal for a {type(value).__name__}")
    canonical = _rdf_xsd(lexical, datatype)
    assert canonical is not None
    return _rdf_literal(canonical[1], datatype, None, None)


def triple_term(subject: str, predicate: str, object: str) -> str:
    """The node ID ``<<( s p o )>>`` of a triple term, from the node IDs of its parts (the
    subject an IRI or a blank node)."""
    return _rdf_triple(subject, predicate, object)


_DATE_TIME = re.compile(
    r"(-?\d{4,})-(\d\d)-(\d\d)(?:T(\d\d):(\d\d):(\d\d)(?:\.(\d+))?)?(Z|[+-]\d\d:\d\d)?\Z",
)


def _literal_parts(node_id: str) -> Term:
    t = term(node_id)
    if t.kind != "literal":
        raise InvalidValueError(f"{node_id!r} is not a literal")
    return t


def _no_value(node_id: str, why: str) -> InvalidValueError:
    return InvalidValueError(f"{node_id} has no exact Python value: {why}")


_YEAR = "the year is outside 1 to 9999"


def _temporal(node_id: str, canonical: str, has_time: bool) -> datetime.date | datetime.datetime:
    m = _DATE_TIME.match(canonical)
    assert m is not None, canonical
    year, month, day, hour, minute, second, fraction, tz = m.groups()
    if not 1 <= int(year) <= 9999:
        raise _no_value(node_id, _YEAR)
    if not has_time:
        if tz is not None:
            raise _no_value(node_id, "datetime.date has no time zone")
        return datetime.date(int(year), int(month), int(day))
    if fraction is not None and len(fraction) > 6:
        raise _no_value(node_id, "more than 6 fractional digits")
    tzinfo = None
    if tz == "Z":
        tzinfo = datetime.UTC
    elif tz is not None:
        sign = -1 if tz[0] == "-" else 1
        tzinfo = datetime.timezone(sign * datetime.timedelta(hours=int(tz[1:3]), minutes=int(tz[4:6])))
    micro = int((fraction or "0").ljust(6, "0"))
    return datetime.datetime(int(year), int(month), int(day), int(hour), int(minute), int(second), micro, tzinfo)


def value(node_id: str) -> NativeValue:
    """The value of a literal as a Python object: ``str`` for strings (with or without a
    language tag), ``bool``, ``int`` (exact, any size) for the integer family,
    :class:`~decimal.Decimal` (exact) for ``xsd:decimal``, ``float`` for ``xsd:float`` and
    ``xsd:double``, :class:`~datetime.date` / :class:`~datetime.datetime` for ``xsd:date`` /
    ``xsd:dateTime`` / ``xsd:dateTimeStamp``. :class:`~chronograph.InvalidValueError` for an
    ill-typed literal (``"x"^^xsd:integer``), another datatype, a non-literal, or a value
    Python cannot hold exactly (a year outside 1 to 9999, a date with a time zone, more than
    six fractional second digits)."""
    t = _literal_parts(node_id)
    if t.language is not None:
        return t.value
    assert t.datatype is not None
    try:
        parsed = _rdf_xsd(t.value, t.datatype)
    except LimitExceededError:
        raise _no_value(node_id, _YEAR) from None
    if parsed is None:
        raise _no_value(node_id, f"the datatype <{t.datatype}> is not supported")
    primitive, canonical, number = parsed
    kind = primitive[len(XSD) :]
    if kind == "string":
        return t.value
    if kind == "boolean":
        return canonical == "true"
    if kind == "integer":
        return _integer(canonical)
    if kind == "decimal":
        return decimal.Decimal(canonical)
    if number is not None:
        return number
    return _temporal(node_id, canonical, kind == "dateTime")


def is_well_formed(node_id: str) -> bool | None:
    """Whether a literal's lexical form is in the lexical space of its datatype (``sh:datatype``
    semantics): ``None`` for datatypes other than strings, ``xsd:boolean``, the numeric types,
    ``xsd:date``, ``xsd:dateTime`` and ``xsd:dateTimeStamp``; ``True`` for language-tagged
    strings and for a year of any size. :class:`~chronograph.InvalidValueError` for a non-literal."""
    t = _literal_parts(node_id)
    if t.language is not None:
        return True
    assert t.datatype is not None
    try:
        supported = _rdf_xsd(t.value, t.datatype) is not None
    except InvalidValueError:
        return False
    except LimitExceededError:
        return True
    return True if supported else None


def compare(a: str, b: str) -> Literal[-1, 0, 1] | None:
    """The order of two literals by value, as the XPath/SPARQL operators define it: ``-1``,
    ``0`` or ``1``, or ``None`` when they are incomparable (different kinds of values, NaN,
    unsupported or ill-typed literals, language-tagged strings, years that do not fit in 64
    bits, a date with and one without a time zone less than 14 hours apart). Numbers compare across types (``1`` equals
    ``1.0E0``)."""
    return _rdf_compare(a, b)


def expand(curie: str, prefixes: Mapping[str, str] | None = None) -> str:
    """The IRI of the prefixed name ``prefix:local``, using :data:`PREFIXES` extended by
    ``prefixes``. The local part is appended as it is."""
    return _rdf_expand(curie, [*PREFIXES.items()], [*_entries("prefixes", prefixes)])


def compact(iri: str, prefixes: Mapping[str, str] | None = None) -> str | None:
    """The prefixed name of an IRI (the longest matching namespace of :data:`PREFIXES`
    extended by ``prefixes``), or ``None`` if no namespace gives a local name that needs no
    escapes."""
    return _rdf_compact(iri, [*PREFIXES.items()], [*_entries("prefixes", prefixes)])
