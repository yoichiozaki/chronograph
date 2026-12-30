"""SHACL validation of RDF snapshots, kept current as the data changes.

:class:`Shapes` compiles a shapes graph (SHACL Core, W3C Recommendation 2017: every target
kind, node and property shapes with every path form, all Core constraint components,
severities, messages and ``sh:deactivated``; and SHACL-SPARQL: constraints and constraint
components that are SPARQL queries). :func:`validator` validates a snapshot that
holds RDF (see :mod:`chronograph.rdf`), or everything that a reasoner entails from one (see
:mod:`chronograph.ontology`), and returns a :class:`Validator`, an index that follows
versions with :meth:`Validator.at`: only the focus nodes whose results a change can affect are
validated again, and the results always equal a fresh validation. See ``docs/shacl.md``.

Example::

    from chronograph import rdf, shacl

    shapes = shacl.Shapes('''
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://example.org/> .
        ex:PersonShape sh:targetClass ex:Person ;
            sh:property [ sh:path ex:name ; sh:minCount 1 ] .
    ''', "turtle")
    data = rdf.parse("<http://example.org/a> a <http://example.org/Person> .", "turtle")
    v = shacl.validator(data, shapes)
    assert not v.conforms and v.results[0].focus_node == "http://example.org/a"
"""

from __future__ import annotations

import os
from collections import Counter
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import Literal, NamedTuple, NoReturn, SupportsIndex

from chronograph._errors import InvalidValueError
from chronograph._native import (
    Snapshot,
    _rdf_format,
    _shacl_history,
    _shacl_history_of_reasoner,
    _shacl_shapes,
    _shacl_shapes_graph,
    _shacl_validator,
    _shacl_validator_of_reasoner,
    _ShaclShapes,
    _ShaclShapesGraph,
    _ShaclValidator,
    _watched,
)
from chronograph._standing import QueryHistory, _history
from chronograph._types import ShaclStats
from chronograph.ontology import Reasoner
from chronograph.rdf import (
    Format,
    GraphSelection,
    JsonLdContext,
    RdfDirection,
    Source,
    _entries,
    _graph_names,
    _jsonld_read,
    _no_document,
    _read,
    _selection,
)

__all__ = [
    "INFO",
    "SH",
    "VIOLATION",
    "WARNING",
    "ShaclStats",
    "Shapes",
    "ValidationChanges",
    "ValidationResult",
    "Validator",
    "history",
    "validator",
]

SH = "http://www.w3.org/ns/shacl#"
"""The SHACL namespace."""
VIOLATION = SH + "Violation"
"""``sh:Violation``, the default severity."""
WARNING = SH + "Warning"
"""``sh:Warning``."""
INFO = SH + "Info"
"""``sh:Info``."""


class ValidationResult(NamedTuple):
    """One validation result (``sh:ValidationResult``); terms are node IDs (see
    :func:`chronograph.rdf.term`)."""

    focus_node: str
    """``sh:focusNode``."""
    path: str | None
    """``sh:resultPath``: the predicate IRI of a predicate path, any other path in SPARQL property
    path syntax with full IRIs (``^<http://ex/p>``, ``<http://ex/p>/<http://ex/q>``), the predicate
    of a triple that ``sh:closed`` does not allow, the IRI that a SPARQL query has as its ``?path``,
    or ``None``."""
    value: str | None
    """``sh:value``: the value node that caused the result, or the ``?value`` of a SPARQL query, if
    any. (If a query returns a parameter of its constraint component, a blank node in it has the label
    that it has in the shapes graph.)"""
    source_shape: str
    """``sh:sourceShape``."""
    constraint_component: str
    """``sh:sourceConstraintComponent`` (the IRI, such as ``sh:MinCountConstraintComponent``)."""
    severity: str
    """``sh:resultSeverity``: :data:`VIOLATION` unless the shape says otherwise."""
    messages: tuple[str, ...]
    """``sh:resultMessage``: the shape's ``sh:message`` literals, or the message that a SPARQL query,
    its constraint or its constraint component has for the result."""
    source_constraint: str | None = None
    """``sh:sourceConstraint``: the SPARQL-based constraint, a value of ``sh:sparql``; ``None`` for
    other constraints."""


@dataclass(frozen=True)
class ValidationChanges:
    """The results that appeared (``added``: new violations) and disappeared (``removed``: resolved
    ones) between two versions of a validation (see :meth:`Validator.changes`), as a multiset
    difference, both sorted like :attr:`Validator.results`. ``version_id`` is the version the
    changes lead to."""

    version_id: str
    added: tuple[ValidationResult, ...]
    removed: tuple[ValidationResult, ...]


class Shapes:
    """A compiled shapes graph: the default graph of a snapshot that holds RDF, or of a document
    (text, UTF-8 bytes or a path, read like :func:`chronograph.rdf.parse`; ``format`` defaults
    to Turtle except for paths, whose extension names it; a snapshot takes neither ``format`` nor
    ``base``). ``graph`` selects a named graph by its
    node ID, or several graphs that are read as one (``None`` for the default graph). ``contexts``,
    ``expand_context`` and ``rdf_direction`` are for a document in JSON-LD, as for
    :func:`chronograph.rdf.parse`. Shapes are immutable and can be shared by any number of validators.

    A blank node in a constraint (``sh:hasValue``, ``sh:in``, the parameters of a component) is a node
    of the data only if ``source`` is the snapshot that is validated, or a version of its lineage with
    which it shares the node. The blank nodes of documents and other snapshots are none of the data,
    even if their labels are the same.

    ``imports`` has the graphs that ``owl:imports`` in the shapes graph can name, by IRI: each a
    document (Turtle text or bytes, or a path, whose extension names its format; the IRI is its base),
    a snapshot, whose default graph it is, or :class:`Shapes`. Nothing is fetched. What the shapes graph
    imports is joined to it, with what that imports in turn, each IRI once; an entry that nothing
    imports is not used, and :attr:`missing_imports` has the IRIs without an entry. ``Shapes`` that are
    imported bring the graphs along that they were given themselves, for what they import and
    ``imports`` does not have. The JSON-LD options hold for imports in JSON-LD, too.

    Every shape of the graph is checked, whether or not a target leads to it:
    :class:`~chronograph.InvalidValueError` for a shapes graph that is not well-formed (with the
    reason: an ill-formed parameter, list or path, shapes that are recursive through a negation such
    as ``sh:not``, an invalid ``sh:pattern``, a SPARQL query that is not valid or that SHACL does not
    allow),
    :class:`~chronograph.RdfSyntaxError` for a malformed document."""

    __slots__ = ("__weakref__", "_native")

    _native: _ShaclShapes

    def __init__(
        self,
        source: Snapshot | Source,
        format: Format | str | None = None,
        *,
        base: str | None = None,
        graph: GraphSelection = None,
        contexts: Mapping[str, JsonLdContext] | None = None,
        expand_context: JsonLdContext | list[object] | None = None,
        rdf_direction: RdfDirection | None = None,
        imports: Mapping[str, Snapshot | Source | Shapes] | None = None,
    ) -> None:
        graphs = _graph_names(graph)
        ld = _jsonld_read(contexts, expand_context, rdf_direction)
        given: list[tuple[str, _ShaclShapesGraph]] = []
        others = ld  # The JSON-LD options, unless they are for imports only.
        for iri, document in _entries("imports", imports):
            if not isinstance(iri, str):
                raise TypeError(f"the IRI of an import must be a str, not {type(iri).__name__}")
            if isinstance(document, Shapes):
                given.append((iri, document._native.graph))
            elif isinstance(document, Snapshot):
                given.append((iri, _shacl_shapes_graph(document, None, None, [None])))
            else:
                data, fmt = _read(document, None if isinstance(document, os.PathLike) else "turtle")
                if fmt == "jsonld":
                    others = None
                given.append((iri, _shacl_shapes_graph(data, fmt, iri, [None], ld if fmt == "jsonld" else None)))
        if isinstance(source, Snapshot):
            _no_document(format, base)
            if others is not None:
                raise InvalidValueError("JSON-LD options are for documents, and a snapshot is given")
            native = _shacl_shapes_graph(source, None, None, graphs)
        else:
            if format is None and not isinstance(source, os.PathLike):
                format = "turtle"
            data, fmt = _read(source, format)
            native = _shacl_shapes_graph(data, fmt, base, graphs, ld if _rdf_format(fmt) == "jsonld" else others)
        self._native = _shacl_shapes(native, given)

    @property
    def shape_count(self) -> int:
        """Number of shapes that take part in a validation: those with targets and those they refer to."""
        return self._native.shape_count

    @property
    def targeted_shapes(self) -> list[str]:
        """The node IDs of the shapes with targets that are not deactivated, sorted."""
        return self._native.targeted_shapes

    @property
    def missing_imports(self) -> list[str]:
        """The IRIs that the shapes graph or one of its imports names with ``owl:imports`` and that
        ``imports`` did not have, sorted: these graphs take no part in a validation."""
        return self._native.missing_imports

    def __copy__(self) -> Shapes:
        return self

    def __deepcopy__(self, memo: object) -> Shapes:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'Shapes' object")

    def __repr__(self) -> str:
        return f"Shapes(shapes={self.shape_count}, targeted={len(self.targeted_shapes)})"


def _results(
    rows: list[tuple[str, str | None, str | None, str, str, str, list[str], str | None]],
) -> list[ValidationResult]:
    return [ValidationResult(f, p, v, s, c, sev, tuple(m), q) for f, p, v, s, c, sev, m, q in _watched(rows)]


class Validator:
    """The SHACL validation of one version, kept current with :meth:`at` (see :func:`validator`).
    Immutable and thread-safe."""

    __slots__ = ("__weakref__", "_native")

    _native: _ShaclValidator

    def __init__(self, native: _ShaclValidator) -> None:
        """Wraps a native validator; use :func:`validator` to create one."""
        if not isinstance(native, _ShaclValidator):
            raise TypeError("create validators with chronograph.shacl.validator()")
        self._native = native

    @property
    def conforms(self) -> bool:
        """Whether the data conforms: there is no result, whatever its severity."""
        return self._native.conforms

    @property
    def results(self) -> list[ValidationResult]:
        """Every result, sorted by focus node, source shape, component, path, value, severity,
        messages and source constraint (a new list on every access)."""
        return _results(self._native.results())

    @property
    def result_count(self) -> int:
        """Number of results."""
        return self._native.result_count

    @property
    def focus_node_count(self) -> int:
        """Number of (shape, focus node) pairs validated: every focus node of every shape with
        targets."""
        return self._native.focus_node_count

    @property
    def focus_node_counts(self) -> dict[str, int]:
        """The number of focus nodes of each of the shapes in :attr:`Shapes.targeted_shapes`, zero
        included, by node ID (a new dict on every access). A shape with zero validates nothing: its
        target can have a misspelled name. The sum is :attr:`focus_node_count`."""
        return dict(self._native.focus_node_counts)

    @property
    def severity_counts(self) -> Counter[str]:
        """The number of results of each severity, such as :data:`VIOLATION`, by IRI (a new counter
        on every access, which has zero for a severity without results). The sum is
        :attr:`result_count`."""
        return Counter(dict(self._native.severity_counts))

    def results_for(self, node: str) -> list[ValidationResult]:
        """The results whose focus node is ``node``, sorted."""
        return _results(self._native.results_for(node))

    def check(self, node: str, shape: str) -> list[ValidationResult]:
        """The results of the node ``node`` for the shape ``shape`` (both node IDs) at this version,
        sorted: those of a validation in which this node is the target of the shape. Empty if the node
        conforms, or if the shape is deactivated. The shape needs no target, and the data need not
        have the node. :class:`~chronograph.InvalidValueError` if the shapes graph has no such shape
        or ``node`` is not the ID of an RDF term, and for a query that fails, as in :func:`validator`.
        The first call compiles the shapes that no target leads to."""
        return _results(self._native.check(node, shape))

    def explain(self, result: ValidationResult) -> list[ValidationResult]:
        """Why a value does not conform to the shapes inside a constraint: their results at this
        version, sorted and each once. They can be explained in turn.

        For ``sh:node``, ``sh:and`` and ``sh:or`` these are the results of the shapes to which the value
        does not conform, for ``sh:xone`` the same if it conforms to none of them, and for
        ``sh:qualifiedMinCount`` the results of the value nodes that do not conform to the qualified
        shape. Empty for ``sh:not``, ``sh:qualifiedMaxCount`` and a value that conforms to several
        members of ``sh:xone``, because there a node conforms that should not, and for constraints
        without shapes inside. If a shape has several constraints of the component, the answer is that
        for all of them that fail. A result of another version is explained by what holds at this one.
        :class:`~chronograph.InvalidValueError` if the shapes graph has no such shape."""
        if not isinstance(result, ValidationResult):
            raise TypeError(f"result must be a ValidationResult, not {type(result).__name__}")
        why = self._native.explain(result.focus_node, result.source_shape, result.constraint_component, result.value)
        return _results(why)

    def report(self, *, details: bool = False) -> Snapshot:
        """The validation report as an RDF graph (``sh:ValidationReport`` with ``sh:conforms``,
        ``sh:shapesGraphWellFormed`` and one ``sh:result`` per result), as the root snapshot of a new
        lineage: serialize it with :func:`chronograph.rdf.serialize`. With ``details`` a result has what
        :meth:`explain` gives for it as ``sh:detail``, and so have these. (In a recursive shape a detail
        does not lead back to a result that it explains.)"""
        return self._native.report(details)

    def at(self, target: Snapshot | Reasoner) -> Validator:
        """The validation of ``target``: this version (the same validator) or a descendant.
        ``"conservative"`` rebuilds when a commit on the way removes a triple the shapes read;
        ``"dynamic"`` maintains insertions and removals. Either way only the focus nodes whose
        targets or reads a changed triple touches are validated again; changes of
        ``rdfs:subClassOf`` that alter the subclasses of a class the shapes use, or that lead from a
        class to an edge that is no triple, rebuild, and so does
        a search for those focus nodes that takes more than half the work of a full validation, or
        data on which a query can fail (``stats["reason"]`` says why). It raises what a new validation
        of ``target`` raises, and :class:`~chronograph.LineageError` for an ancestor, a sibling or
        another lineage.

        A validator of a reasoner's entailments moves its :attr:`reasoner` along, or takes the
        given one, which has moved already: a :class:`~chronograph.ontology.Reasoner` with the same
        profile over the same graphs (:class:`~chronograph.IndexMismatchError` otherwise). The
        update starts from the entailments that changed, whether the reasoner was updated or
        rebuilt; ``"conservative"`` rebuilds when a triple the shapes read is not entailed any
        more, and a change of the class hierarchy needs no rebuild."""
        if isinstance(target, Reasoner):
            return Validator(self._native.at_reasoner(target._native))
        return Validator(self._native.at(target))

    def changes(self, other: Validator) -> ValidationChanges:
        """The results that appear and disappear from this version to ``other``: the violations
        that a change introduces and those it resolves. ``other`` must validate the same data graph
        (or the entailments of the same profile from it) against the same shapes
        (:class:`~chronograph.IndexMismatchError` otherwise) in the same lineage
        (:class:`~chronograph.LineageError`): a descendant, an ancestor or a sibling. The cost
        follows the results that :meth:`at` changed between the two, not all results."""
        if not isinstance(other, Validator):
            raise TypeError(f"other must be a Validator, not {type(other).__name__}")
        version, added, removed = self._native.changes(other._native)
        return ValidationChanges(version, tuple(_results(added)), tuple(_results(removed)))

    def timeline(self, versions: Iterable[Snapshot]) -> list[ValidationChanges]:
        """One :meth:`changes` per snapshot, starting here. Each must be the preceding snapshot
        or a descendant of it."""
        return [
            ValidationChanges(version, tuple(_results(added)), tuple(_results(removed)))
            for version, added, removed in self._native.timeline(versions)
        ]

    def with_policy(self, policy: Literal["conservative", "dynamic"]) -> Validator:
        """The same validator with another update policy for future :meth:`at` calls."""
        return Validator(self._native.with_policy(policy))

    @property
    def mode(self) -> Literal["build", "incremental", "rebuild"]:
        """How this validation was produced."""
        return self._native.mode

    @property
    def policy(self) -> Literal["conservative", "dynamic"]:
        """The update policy of :meth:`at`."""
        return self._native.policy

    @property
    def stats(self) -> ShaclStats:
        """Counters of the operation that produced this validation (a new dict on every access)."""
        return self._native.stats

    @property
    def version_id(self) -> str:
        """The version validated."""
        return self._native.version_id

    @property
    def snapshot(self) -> Snapshot:
        """The snapshot validated."""
        return self._native.snapshot

    @property
    def shapes(self) -> Shapes:
        """The shapes."""
        shapes = Shapes.__new__(Shapes)
        shapes._native = self._native.shapes
        return shapes

    @property
    def graph(self) -> str | tuple[str | None, ...] | None:
        """The data graph, or the graphs that its entailments follow from: ``None`` for the default
        graph, the node ID of a named graph, or a tuple of them for a union (the default graph
        first, then the names in order)."""
        return _selection(self._native.graphs)

    @property
    def reasoner(self) -> Reasoner | None:
        """The reasoner whose entailments are validated, at this version; ``None`` for a validation
        of asserted triples."""
        native = self._native.reasoner
        return None if native is None else Reasoner(native)

    def __copy__(self) -> Validator:
        return self

    def __deepcopy__(self, memo: object) -> Validator:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'Validator' object")

    def __repr__(self) -> str:
        return (
            f"Validator(version_id={self.version_id!r}, conforms={self.conforms}, "
            f"results={self.result_count}, policy={self.policy!r}, mode={self.mode!r})"
        )


def _no_graph(graph: GraphSelection) -> None:
    if graph is not None:
        raise InvalidValueError("a reasoner has the graphs that it was made for: leave graph out")


def validator(
    snapshot: Snapshot | Reasoner,
    shapes: Shapes | Snapshot,
    *,
    policy: Literal["conservative", "dynamic"] = "conservative",
    graph: GraphSelection = None,
    max_solutions: SupportsIndex | None = None,
) -> Validator:
    """Validates ``snapshot`` (a snapshot that holds RDF) against ``shapes`` (:class:`Shapes`, or a
    snapshot whose default graph is the shapes graph) and returns a :class:`Validator` that
    follows versions with :meth:`Validator.at`. The data graph is the default graph of ``snapshot``,
    the named graph whose node ID is ``graph``, or the union of several graphs (``None`` for the
    default graph); a graph that ``snapshot`` does not hold is empty.

    ``snapshot`` can also be a :class:`~chronograph.ontology.Reasoner`: then everything that it entails
    is validated, asserted triples included. The results are those of validating the snapshot that
    :meth:`~chronograph.ontology.Reasoner.materialize` makes, without making it. The reasoner reads
    the graphs it was made for, so ``graph`` is left out, and moves along under its own policy.

    ``max_solutions`` bounds the solutions any step of each SPARQL query may produce, also on
    updates. Beyond it :class:`~chronograph.LimitExceededError` names the shape. The previous
    validator stays usable. By default there is no limit.

    :class:`~chronograph.GraphKindError` unless ``snapshot`` is a directed multigraph,
    :class:`~chronograph.InvalidValueError` for an unknown policy, a ``graph`` that is neither an
    IRI nor a blank node, no graph at all, a ``graph`` with a reasoner, an ill-formed shapes
    graph, shapes that require entailments (``sh:entailment``) which ``snapshot`` does not have, a
    SPARQL query that reports a failure, or a parallel edge that the shapes read and that is
    no triple."""
    if not isinstance(shapes, Shapes):
        shapes = Shapes(shapes)
    if isinstance(snapshot, Reasoner):
        _no_graph(graph)
        return Validator(_shacl_validator_of_reasoner(snapshot._native, shapes._native, policy, max_solutions))
    return Validator(_shacl_validator(snapshot, shapes._native, policy, _graph_names(graph), max_solutions))


def history(
    snapshot: Snapshot | Reasoner,
    shapes: Shapes | Snapshot,
    *,
    since: str | None = None,
    policy: Literal["conservative", "dynamic"] = "dynamic",
    graph: GraphSelection = None,
    max_solutions: SupportsIndex | None = None,
) -> QueryHistory:
    """When each validation result held, from version ``since`` or the root. Each row contains
    one :class:`ValidationResult`. The shapes, policy, data graphs and limit are those of
    :func:`validator`.

    ``snapshot`` can also be a :class:`~chronograph.ontology.Reasoner`: then the versions are those
    of its snapshot, and each is validated with everything that the profile, the rules and the graphs
    of the reasoner entail there. ``graph`` is left out."""
    if not isinstance(shapes, Shapes):
        shapes = Shapes(shapes)
    if isinstance(snapshot, Reasoner):
        _no_graph(graph)
        found = _shacl_history_of_reasoner(snapshot._native, shapes._native, policy, since, max_solutions)
    else:
        found = _shacl_history(snapshot, shapes._native, policy, _graph_names(graph), since, max_solutions)
    columns, results, spans, stats = found
    return _history((columns, ((r,) for r in _results(results)), spans, stats))
