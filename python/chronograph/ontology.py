"""Ontology toolkit: RDFS and OWL 2 RL reasoning over RDF snapshots, ontology alignment,
coherence repair and integration with provenance.

* :func:`reasoner` materializes the RDFS or OWL 2 RL/RDF entailments of a snapshot that holds
  RDF (see :mod:`chronograph.rdf`), follows versions incrementally with :meth:`Reasoner.at`,
  explains every entailment and decides subsumption and satisfiability of named classes.
* :func:`align` matches the classes and properties of two ontologies (lexical and structural
  matchers, deterministic one-to-one selection); :func:`evaluate` scores an alignment against
  a reference and :func:`generate_pair` makes seeded ontology pairs with reference alignments.
* :func:`repair` removes the correspondences that make classes unsatisfiable, with the smallest
  loss of confidence, and explains every removal.
* :func:`integrate` merges two ontologies through an alignment, keeping each correspondence's
  provenance as RDF 1.2 annotations, and builds a taxonomy view.

Example::

    from chronograph import ontology, rdf

    s = rdf.parse('''PREFIX : <http://ex/>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        :Cat rdfs:subClassOf :Animal . :tom a :Cat .''', "turtle")
    r = ontology.reasoner(s)
    assert r.is_subclass("http://ex/Cat", "http://ex/Animal")
    assert ("http://ex/tom", rdf.RDF + "type", "http://ex/Animal") in r

See ``docs/ontology.md`` for the rule sets, the workflow and the guarantees.
"""

from __future__ import annotations

import math
import operator
from collections.abc import Iterable, Sequence
from dataclasses import dataclass
from types import EllipsisType
from typing import Literal, NamedTuple, NoReturn, SupportsIndex, TypeAlias

from chronograph._errors import InvalidValueError
from chronograph._interop import _exact_id
from chronograph._native import (
    Snapshot,
    _ontology_align,
    _ontology_evaluate,
    _ontology_generate,
    _ontology_history,
    _ontology_integrate,
    _ontology_reasoner,
    _ontology_repair,
    _ontology_rules,
    _Reasoner,
    _sequence_allowed,
    _watched,
)
from chronograph._standing import QueryHistory, _history
from chronograph._types import DatalogStats, FloatInput, Mode, Policy
from chronograph.rdf import OWL, RDFS, GraphSelection, Triple, _graph_names, _selection
from chronograph.rdf import iri as _iri

__all__ = [
    "SKOS",
    "Conflict",
    "Correspondence",
    "EntailmentChanges",
    "Entailments",
    "Evaluation",
    "ExplanationStep",
    "Inconsistency",
    "Integration",
    "Profile",
    "Reasoner",
    "Removal",
    "Repair",
    "RuleInfo",
    "SyntheticPair",
    "align",
    "evaluate",
    "generate_pair",
    "history",
    "integrate",
    "reasoner",
    "repair",
    "rules",
]

Profile: TypeAlias = Literal["rdfs", "owl-rl"]
"""A rule set: ``"rdfs"`` (RDFS entailment) or ``"owl-rl"`` (the OWL 2 RL/RDF rules)."""


class RuleInfo(NamedTuple):
    """One rule of a profile and how the reasoner handles it (see :func:`rules`)."""

    name: str
    """The rule's name in its specification (``"cax-sco"``, ``"rdfs9"``), or ``class:`` and an
    instance rule's name for the class-level rules."""
    table: str
    """Where it comes from: ``"RDF 1.1 Semantics"``, ``"OWL 2 RL table 4"`` ... ``"OWL 2 RL
    table 9"`` or ``"class level"``."""
    covered: bool
    """Whether the reasoner implements it."""
    note: str
    """What it does, or why it is excluded."""


class Inconsistency(NamedTuple):
    """A violation of a rule that concludes ``false`` (see :meth:`Reasoner.inconsistencies`)."""

    rule: str
    """The rule, for example ``"cax-dw"`` (an individual in two disjoint classes)."""
    terms: tuple[str, ...]
    """The node IDs that violate it, in the order :func:`rules` documents for the rule."""


@dataclass(frozen=True)
class Entailments:
    """What a reasoner derives, or a part of it (see :class:`EntailmentChanges`)."""

    triples: tuple[Triple, ...]
    """Entailed RDF triples, asserted ones included, as :meth:`Reasoner.triples` lists them."""
    unsatisfiable_classes: tuple[str, ...]
    """As :meth:`Reasoner.unsatisfiable_classes` lists them."""
    inconsistencies: tuple[Inconsistency, ...]
    """As :meth:`Reasoner.inconsistencies` lists them."""


@dataclass(frozen=True)
class EntailmentChanges:
    """The entailments that appeared (``added``) and disappeared (``removed``) between two versions
    of a reasoner (see :meth:`Reasoner.changes`). ``version_id`` is the version the changes lead
    to."""

    version_id: str
    added: Entailments
    removed: Entailments


def _entailments(
    raw: tuple[list[tuple[str, str, str]], list[str], list[tuple[str, list[str]]]],
) -> Entailments:
    triples, classes, inconsistencies = raw
    return Entailments(
        tuple(Triple(*t) for t in _watched(triples)),
        tuple(classes),
        tuple(Inconsistency(rule, tuple(terms)) for rule, terms in inconsistencies),
    )


@dataclass(frozen=True)
class ExplanationStep:
    """One step of a derivation (see :meth:`Reasoner.explain`)."""

    relation: str
    """``"triple"`` for an asserted or entailed triple; otherwise one of the reasoner's own
    relations (``"ptype"``, ``"unsat"``, ``"lmember"``, ...; see ``docs/ontology.md``) or one that
    your ``rules`` define."""
    fact: tuple[str, ...]
    """The fact: ``(subject, predicate, object)`` for a triple."""
    rule: str | None
    """The rule that derives it, ``None`` for an asserted triple. One of your ``rules`` has the name
    that ``@rule "name"`` gives it, or its number: ``"rule 2"`` is the second clause."""
    kind: Literal["asserted", "axiom", "inferred"]
    """How it holds: a triple of the snapshot, a fact of the rule set, or derived by ``rule``."""
    premises: tuple[int, ...]
    """The indexes of the steps of its premises (always after this step)."""


def _explanation(
    raw: list[tuple[str, list[str], str | None, str, list[int]]] | None,
) -> list[ExplanationStep] | None:
    if raw is None:
        return None
    out = []
    for relation, fact, rule, kind, premises in raw:
        assert kind in ("asserted", "axiom", "inferred")
        out.append(ExplanationStep(relation, tuple(fact), rule, kind, tuple(premises)))  # type: ignore[arg-type]
    return out


def _triple(triple: tuple[str, str, str] | Triple) -> tuple[str, str, str]:
    if isinstance(triple, str) or len(triple) != 3:
        raise TypeError("a triple is a sequence of three node IDs (subject, predicate, object)")
    s, p, o = triple
    return s, p, o


class Reasoner:
    """RDFS or OWL 2 RL/RDF entailments of one version of a snapshot (see :func:`reasoner`).

    Immutable and thread-safe; :meth:`at` returns the reasoner of a descendant version,
    maintained incrementally from the commits' changes when the policy allows it (``mode``,
    ``stats``) and always equal to a fresh reasoner on that version."""

    __slots__ = ("__weakref__", "_native")

    def __init__(self, native: _Reasoner) -> None:
        if not isinstance(native, _Reasoner):
            raise TypeError("create reasoners with chronograph.ontology.reasoner()")
        self._native = native

    @property
    def profile(self) -> Profile:
        """The rule set: ``"rdfs"`` or ``"owl-rl"``."""
        return "rdfs" if self._native.profile == "rdfs" else "owl-rl"

    @property
    def own_rules(self) -> str | None:
        """The text of the ``rules`` beside those of the profile, ``None`` without any."""
        return self._native.own_rules

    @property
    def snapshot(self) -> Snapshot:
        """The snapshot this reasoner describes."""
        return self._native.snapshot

    @property
    def graph(self) -> str | tuple[str | None, ...] | None:
        """What it reads: ``None`` for the default graph, the node ID of a named graph, or a tuple
        of them for a union (the default graph first, then the names in order)."""
        return _selection(self._native.graphs)

    @property
    def version_id(self) -> str:
        """Its version."""
        return self._native.version_id

    @property
    def mode(self) -> Mode:
        """How it was produced: ``"build"``, ``"incremental"`` or ``"rebuild"``."""
        return self._native.mode

    @property
    def policy(self) -> Policy:
        """The update policy of :meth:`at`: ``"conservative"`` or ``"dynamic"``."""
        return self._native.policy

    @property
    def stats(self) -> DatalogStats:
        """Work counters of the operation that produced it (the keys of
        :attr:`chronograph.Datalog.stats`; a new dict on every access)."""
        return self._native.stats

    @property
    def fact_count(self) -> int:
        """Facts held: entailed triples (generalized ones included) and the reasoner's own
        relations."""
        return self._native.fact_count

    def triples(self) -> list[Triple]:
        """Every entailed RDF triple, asserted ones included, sorted. Generalized triples the
        rules use internally (literal subjects, non-IRI predicates) are not reported."""
        return [Triple(*t) for t in _watched(self._native.triples())]

    def inferred(self) -> list[Triple]:
        """The entailed RDF triples that no graph it reads asserts, sorted."""
        return [Triple(*t) for t in _watched(self._native.inferred())]

    def contains(self, triple: tuple[str, str, str] | Triple) -> bool:
        """Whether the RDF triple ``(subject, predicate, object)`` (node IDs) is entailed. Also
        ``triple in reasoner``."""
        return self._native.contains(*_triple(triple))

    def __contains__(self, triple: object) -> bool:
        if not isinstance(triple, tuple) or len(triple) != 3 or not all(isinstance(term, str) for term in triple):
            return False
        return self.contains(triple)

    def classes(self) -> list[str]:
        """The named classes: IRIs typed as classes or used in class axioms, sorted."""
        return self._native.classes()

    def is_subclass(self, a: str, b: str) -> bool:
        """Whether ``a ⊑ b`` is entailed: ``a`` is a named class and a fresh instance of it is a
        member of ``b`` (every class is a subclass of itself)."""
        return self._native.is_subclass(a, b)

    def superclasses(self, cls: str) -> list[str]:
        """The named superclasses of a named class, itself included, sorted."""
        return self._native.superclasses(cls)

    def subclasses(self, cls: str) -> list[str]:
        """The named subclasses of a named class, itself included, sorted."""
        return self._native.subclasses(cls)

    def subsumptions(self) -> list[tuple[str, str]]:
        """Every pair ``(a, b)`` of distinct named classes with ``a ⊑ b``, sorted."""
        return self._native.subsumptions()

    def equivalent_classes(self) -> list[list[str]]:
        """The groups of at least two named classes that are subclasses of each other, each
        sorted, in the order of their first member."""
        return self._native.equivalent_classes()

    def unsatisfiable_classes(self) -> list[str]:
        """The named classes that can have no instance, sorted, without ``owl:Nothing``, which is
        empty by definition. Always empty for the RDFS profile."""
        return self._native.unsatisfiable_classes()

    def is_unsatisfiable(self, cls: str) -> bool:
        """Whether a named class is unsatisfiable: whether :meth:`explain_unsatisfiable` has a
        derivation for it. That holds for ``owl:Nothing`` too, which only the list
        :meth:`unsatisfiable_classes` leaves out."""
        return self._native.is_unsatisfiable(cls)

    def inconsistencies(self) -> list[Inconsistency]:
        """The violations of rules that conclude ``false``: members of ``owl:Nothing``,
        disjointness violations, ``owl:sameAs`` against ``owl:differentFrom`` and the others of
        :func:`rules`, sorted. Empty for a consistent snapshot and always for the RDFS
        profile."""
        return [Inconsistency(rule, tuple(terms)) for rule, terms in self._native.inconsistencies()]

    def explain(self, triple: tuple[str, str, str] | Triple) -> list[ExplanationStep] | None:
        """A derivation of an entailed triple, or ``None`` if it is not entailed: the triple
        first, then the steps of its premises down to asserted triples and axioms, each naming
        the rule of the specification that derives it."""
        return _explanation(self._native.explain(*_triple(triple)))

    def explain_unsatisfiable(self, cls: str) -> list[ExplanationStep] | None:
        """A derivation of the unsatisfiability of a named class (``None`` if it is not
        unsatisfiable): ``unsat`` first, then the class-level facts and the triples it rests
        on."""
        return _explanation(self._native.explain_unsatisfiable(cls))

    def explain_inconsistency(self, inconsistency: Inconsistency) -> list[ExplanationStep] | None:
        """A derivation of an inconsistency (``None`` if it does not hold)."""
        rule, terms = inconsistency
        return _explanation(self._native.explain_inconsistency(rule, list(terms)))

    def materialize(self, message: str = "", *, graph: str | EllipsisType | None = ...) -> Snapshot:
        """The snapshot with every inferred triple added to the graph the reasoner reads, marked
        with the attribute ``inferred: True`` (written as the annotation ``attr:inferred true``),
        and committed as a child of :attr:`snapshot`: its diff from :attr:`snapshot` is exactly
        :meth:`inferred`.

        ``graph`` names another graph to write to (``None`` for the default graph), which keeps
        the triples it has. A reasoner that reads several graphs needs it
        (:class:`~chronograph.InvalidValueError` otherwise)."""
        if graph is ...:
            return self._native.materialize(message)
        return self._native.materialize_into(graph, message)

    def at(self, target: Snapshot) -> Reasoner:
        """The reasoner of ``target``, a descendant of this version (or this version): updated
        incrementally under the policy (``"conservative"``: insertions; ``"dynamic"``: every
        change) and rebuilt otherwise, with the reason in ``stats``.
        :class:`~chronograph.LineageError` for other snapshots."""
        return Reasoner(self._native.at(target))

    def changes(self, other: Reasoner) -> EntailmentChanges:
        """The entailments that appear and disappear from this version to ``other``: triples,
        unsatisfiable classes and inconsistencies. ``other`` must be a reasoner with the same
        profile over the same graphs (:class:`~chronograph.IndexMismatchError` otherwise) in the
        same lineage (:class:`~chronograph.LineageError`): a descendant, an ancestor or a sibling.
        The cost follows the facts that :meth:`at` changed between the two, not all of them."""
        if not isinstance(other, Reasoner):
            raise TypeError(f"other must be a Reasoner, not {type(other).__name__}")
        version, added, removed = self._native.changes(other._native)
        return EntailmentChanges(version, _entailments(added), _entailments(removed))

    def timeline(self, versions: Iterable[Snapshot]) -> list[EntailmentChanges]:
        """One :meth:`changes` per snapshot, starting here. Each must be the preceding snapshot
        or a descendant of it."""
        return [
            EntailmentChanges(version, _entailments(added), _entailments(removed))
            for version, added, removed in self._native.timeline(versions)
        ]

    def with_policy(self, policy: Literal["conservative", "dynamic"]) -> Reasoner:
        """The same reasoner with another update policy for future :meth:`at` calls."""
        return Reasoner(self._native.with_policy(policy))

    def __copy__(self) -> Reasoner:
        return self

    def __deepcopy__(self, memo: object) -> Reasoner:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'Reasoner' object")

    def __repr__(self) -> str:
        return (
            f"Reasoner(profile={self.profile!r}, version_id={self.version_id!r}, "
            f"facts={self.fact_count}, mode={self.mode!r}, policy={self.policy!r})"
        )


def reasoner(
    snapshot: Snapshot,
    profile: Profile = "owl-rl",
    *,
    graph: GraphSelection = None,
    policy: Literal["conservative", "dynamic"] = "conservative",
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
    rules: str | None = None,
) -> Reasoner:
    """The entailments of a snapshot that holds RDF under ``profile``: ``"owl-rl"`` (the OWL 2
    RL/RDF rules, for which literals of the same data value are the same) or ``"rdfs"`` (RDFS
    entailment without datatype entailment and axiomatic triples). It reads the default graph, the
    named graph whose node ID is ``graph``, or several graphs as one (``None`` for the default
    graph), for example an ontology together with the data of another graph. ``policy``,
    ``max_facts`` and ``max_work`` are those of :func:`chronograph.datalog`.

    ``rules`` is the text of more Datalog clauses, which take part in the same fixpoint. They read the
    entailed triples ``t(S, P, O)`` and the asserted ones ``triple(S, P, O)``, and derive ``t`` and
    relations of their own. ``@rule "name"`` before a clause names it in explanations.

    :class:`~chronograph.GraphKindError` unless the snapshot is a directed multigraph,
    :class:`~chronograph.InvalidValueError` for an unknown profile or policy, a ``graph`` that is
    neither an IRI nor a blank node, no graph at all, or a parallel edge in its graphs that is no
    triple, :class:`~chronograph.QuerySyntaxError` for ``rules`` that are malformed, unsafe or not
    stratified or that define what belongs to the profile, :class:`~chronograph.LimitExceededError`
    past the limits."""
    graphs = _graph_names(graph)
    return Reasoner(_ontology_reasoner(snapshot, profile, policy, max_facts, max_work, graphs, rules))


def history(
    snapshot: Snapshot,
    profile: Profile = "owl-rl",
    *,
    subject: str | None = None,
    predicate: str | None = None,
    object: str | None = None,
    since: str | None = None,
    graph: GraphSelection = None,
    policy: Literal["conservative", "dynamic"] = "dynamic",
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
    rules: str | None = None,
) -> QueryHistory:
    """When each matching triple was entailed, asserted triples included, from version ``since``
    or the root. ``subject``, ``predicate`` and ``object`` are node IDs or ``None`` for any term.
    Each row holds all three IDs. The other options are those of :func:`reasoner`."""
    options = (profile, policy, max_facts, max_work, _graph_names(graph), rules)
    return _history(_ontology_history(snapshot, *options, (subject, predicate, object), since))


def rules(profile: Profile = "owl-rl") -> list[RuleInfo]:
    """The rules of a profile in the order of their specification, with their coverage: the
    RDFS patterns or tables 4 to 9 of OWL 2 RL/RDF, then the class-level rules."""
    return [RuleInfo(*r) for r in _ontology_rules(profile)]


SKOS = "http://www.w3.org/2004/02/skos/core#"
"""The SKOS namespace."""


class Correspondence(NamedTuple):
    """A correspondence between an entity of a source ontology and one of a target ontology.

    ``Correspondence(source, target)`` is an equivalence of classes with confidence 1."""

    source: str
    """The IRI in the source ontology."""
    target: str
    """The IRI in the target ontology."""
    relation: Literal["=", "<", ">"] = "="
    """``"="`` (equivalent), ``"<"`` (the source is narrower) or ``">"`` (broader), as in the
    Alignment API."""
    confidence: float = 1.0
    """The confidence, in ``[0, 1]``."""
    kind: Literal["class", "property"] = "class"
    """Whether it relates classes or properties."""
    matcher: str = "manual"
    """What found it: ``"label"``, ``"synonym"``, ``"lexical"``, ``"structural"``,
    ``"containment"`` (from :func:`align`) or anything else."""

    def triple(self, vocabulary: Literal["owl", "skos"] = "owl") -> Triple:
        """The triple that states it: ``owl:equivalentClass`` / ``owl:equivalentProperty`` or
        ``rdfs:subClassOf`` / ``rdfs:subPropertyOf`` (``"owl"``), or ``skos:exactMatch``,
        ``skos:broadMatch`` and ``skos:narrowMatch`` (``"skos"``).
        :class:`~chronograph.InvalidValueError` for another vocabulary, relation or kind, and unless
        ``source`` and ``target`` are absolute IRIs."""
        vocabulary, relation, kind = map(_exact_id, (vocabulary, self.relation, self.kind))
        if vocabulary not in ("owl", "skos"):
            raise InvalidValueError(f"a vocabulary is 'owl' or 'skos', not {vocabulary!r}")
        if relation not in ("=", "<", ">"):
            raise InvalidValueError(f"a relation is '=', '<' or '>', not {relation!r}")
        if kind not in ("class", "property"):
            raise InvalidValueError(f"a kind is 'class' or 'property', not {kind!r}")
        source, target = _iri(self.source), _iri(self.target)
        cls = kind == "class"
        if vocabulary == "skos":
            p = {"=": "exactMatch", "<": "broadMatch", ">": "narrowMatch"}[relation]
            return Triple(source, SKOS + p, target)
        if relation == "=":
            return Triple(source, OWL + ("equivalentClass" if cls else "equivalentProperty"), target)
        sub = RDFS + ("subClassOf" if cls else "subPropertyOf")
        if relation == "<":
            return Triple(source, sub, target)
        return Triple(target, sub, source)


_RawCorrespondence: TypeAlias = tuple[str, str, str, float, str, str]


def _correspondence(raw: _RawCorrespondence) -> Correspondence:
    source, target, relation, confidence, kind, matcher = raw
    assert relation in ("=", "<", ">") and kind in ("class", "property")
    return Correspondence(source, target, relation, confidence, kind, matcher)  # type: ignore[arg-type]


def _raw(alignment: Iterable[Correspondence | Sequence[object]]) -> list[_RawCorrespondence]:
    out: list[_RawCorrespondence] = []
    for item in _watched(alignment):
        if not _sequence_allowed(item):
            raise TypeError(f"a correspondence must be a sequence, not {type(item).__name__}")
        c = item if isinstance(item, Correspondence) else Correspondence(*item)  # type: ignore[arg-type]
        if not isinstance(c.source, str) or not isinstance(c.target, str):
            raise TypeError("a correspondence relates two IRIs (str)")
        if isinstance(c.confidence, bool) or not isinstance(c.confidence, int | float):
            raise TypeError(f"a confidence is a float, not {type(c.confidence).__name__}")
        # The number that is stored, whatever a subclass of int or float overrides.
        if isinstance(c.confidence, float):
            confidence = float.__float__(c.confidence)
        else:
            number = operator.index(c.confidence)
            try:
                confidence = float(number)
            except OverflowError:  # beyond the floats
                confidence = math.inf if number > 0 else -math.inf
        if not math.isfinite(confidence):
            raise InvalidValueError(f"a confidence is in [0, 1], not {confidence}")
        if not isinstance(c.relation, str) or not isinstance(c.kind, str) or not isinstance(c.matcher, str):
            raise TypeError("relation, kind and matcher are str")
        out.append((c.source, c.target, c.relation, confidence, c.kind, c.matcher))
    return out


class Evaluation(NamedTuple):
    """Precision, recall and F1 of an alignment against a reference (see :func:`evaluate`)."""

    precision: float
    """``tp / (tp + fp)``, 1 when nothing was found."""
    recall: float
    """``tp / (tp + fn)``, 1 when the reference is empty."""
    f1: float
    """The harmonic mean of precision and recall."""
    true_positives: int
    false_positives: int
    false_negatives: int


def align(
    a: Snapshot,
    b: Snapshot,
    *,
    left_graph: GraphSelection = None,
    right_graph: GraphSelection = None,
    threshold: FloatInput = 0.6,
    structural: bool = True,
    properties: bool = True,
    subsumptions: bool = False,
) -> list[Correspondence]:
    """Aligns the classes and properties of ontology ``a`` (the source) with those of ``b``.
    Classes are IRIs typed as classes or used in class axioms (subclasses, equivalent and disjoint
    classes, unions and intersections).

    Names are labels (``rdfs:label``, ``skos:prefLabel``, ``skosxl:prefLabel``), synonyms
    (``skos:altLabel``, ``skosxl:altLabel``, ``skosxl:hiddenLabel``, ``oboInOwl:has*Synonym``) or
    the local name of an IRI without a label, normalized (camel case split, lower case,
    punctuation removed). A name that is a node counts with the node's ``rdfs:label`` or
    ``skosxl:literalForm``. Equal names score 1 (0.9 with a synonym). The similarity of names is
    a soft token similarity whose tokens match exactly or by ISUB (1 for equal names). With
    ``structural``, the confidence is the larger of the equal-name score and
    ``0.6 * similarity + 0.4 * (flooding + agreement) / 2``, from similarity flooding and
    neighbourhood agreement around mutually best lexical anchors; without it, the larger of the
    equal-name score and the similarity. Selection is one-to-one by decreasing confidence, ties
    broken by the source and then the target IRI, keeping confidences of at least ``threshold``.
    ``subsumptions`` adds ``"<"`` / ``">"`` correspondences for classes left without an equivalent
    whose labels contain each other with the same head word. The result depends only on the two
    ontologies' triples and the options, sorted by kind, source and target.

    ``left_graph`` and ``right_graph`` are the graphs of ``a`` and ``b`` that are the ontologies, as
    ``graph`` is for :func:`reasoner`: ``None`` for the default graph, the node ID of a named graph, or
    several that are read as one. ``a`` and ``b`` can be one snapshot. A graph that is not there is
    empty.

    :class:`~chronograph.InvalidValueError` if a parallel edge of a graph that is read is no triple."""
    left, right = _graph_names(left_graph), _graph_names(right_graph)
    found = _ontology_align(a, b, threshold, structural, properties, subsumptions, left, right)
    return [_correspondence(c) for c in found]


def evaluate(
    found: Iterable[Correspondence | Sequence[object]],
    reference: Iterable[Correspondence | Sequence[object]],
) -> Evaluation:
    """Compares an alignment with a reference: correspondences are equal when their source,
    target, relation and kind are (confidences are ignored)."""
    return Evaluation(*_ontology_evaluate(_raw(found), _raw(reference)))


@dataclass(frozen=True)
class Conflict:
    """A set of correspondences that makes a class unsatisfiable (see :class:`Repair`)."""

    cls: str
    """The class that becomes unsatisfiable."""
    correspondences: tuple[Correspondence, ...]
    """A minimal set of correspondences (as the reasoner decides) that, with the two
    ontologies, makes ``cls`` unsatisfiable."""
    explanation: tuple[ExplanationStep, ...]
    """The derivation of ``cls``'s unsatisfiability."""


@dataclass(frozen=True)
class Removal:
    """A correspondence a repair removes, and the conflicts it resolves."""

    correspondence: Correspondence
    conflicts: tuple[Conflict, ...]
    """At least one conflict that contains it."""


@dataclass(frozen=True)
class Repair:
    """The result of :func:`repair`."""

    kept: tuple[Correspondence, ...]
    """The correspondences kept, sorted."""
    removed: tuple[Removal, ...]
    """The correspondences removed, sorted, each explained by the conflicts it resolves."""
    conflicts: tuple[Conflict, ...]
    """Every conflict found."""
    method: Literal["greedy", "exact"]
    """The repair returned."""
    optimal: bool
    """Whether no repair removes less confidence (always true when nothing is removed)."""
    loss: float
    """The confidence removed (computed exactly in millionths)."""
    unsatisfiable: tuple[str, ...]
    """The classes the whole alignment makes unsatisfiable."""
    preexisting: tuple[str, ...]
    """The classes the ontologies alone make unsatisfiable (no repair changes them)."""
    reason: str | None
    """Why the exact repair was not returned (``method="auto"``)."""
    updates: int
    """Reasoner updates performed."""


_RawStep: TypeAlias = tuple[str, list[str], str | None, str, list[int]]
_RawRepair: TypeAlias = tuple[
    list[_RawCorrespondence],
    list[int],
    list[tuple[int, list[int]]],
    list[tuple[str, list[int], list[_RawStep]]],
    str,
    bool,
    int,
    list[str],
    list[str],
    str | None,
    int,
]


def _repair(raw: _RawRepair) -> Repair:
    alignment_raw, kept, removed, conflicts_raw, method, optimal, loss, unsat, pre, reason, updates = raw
    alignment = [_correspondence(c) for c in alignment_raw]
    conflicts = [
        Conflict(cls, tuple(alignment[i] for i in members), tuple(_explanation(steps) or ()))
        for cls, members, steps in conflicts_raw
    ]
    assert method in ("greedy", "exact")
    return Repair(
        kept=tuple(alignment[i] for i in kept),
        removed=tuple(Removal(alignment[i], tuple(conflicts[k] for k in ks)) for i, ks in removed),
        conflicts=tuple(conflicts),
        method=method,  # type: ignore[arg-type]
        optimal=optimal,
        loss=loss / 1_000_000,
        unsatisfiable=tuple(unsat),
        preexisting=tuple(pre),
        reason=reason,
        updates=updates,
    )


def repair(
    a: Snapshot,
    b: Snapshot,
    alignment: Iterable[Correspondence | Sequence[object]],
    *,
    left_graph: GraphSelection = None,
    right_graph: GraphSelection = None,
    method: Literal["auto", "greedy", "exact"] = "auto",
    profile: Profile = "owl-rl",
    exact_limit: SupportsIndex = 40,
    max_nodes: SupportsIndex = 1_000_000,
    max_updates: SupportsIndex = 10_000,
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
) -> Repair:
    """The correspondences to remove so that the alignment makes no class unsatisfiable that
    ``a`` and ``b`` together leave satisfiable, read as OWL axioms (a correspondence whose axiom
    the ontologies already assert is never removed).

    * ``"greedy"`` (in the style of ALCOMO and LogMap) adds the correspondences by decreasing
      confidence and keeps each one that makes no new class unsatisfiable: a maximal coherent
      subset.
    * ``"exact"`` finds a minimum-weight hitting set of the conflicts (implicit hitting sets),
      weights being confidences in millionths: no repair removes less confidence, and among the
      lightest it removes the fewest correspondences, then the first in their sorted order.
      :class:`~chronograph.LimitExceededError` when the conflicts involve more than
      ``exact_limit`` correspondences, the search visits more than ``max_nodes`` nodes or it takes
      more than ``max_updates`` updates of the reasoner.
    * ``"auto"`` is exact when it can be and greedy otherwise, with the ``reason``. ``max_updates``
      does not bound the greedy repair.

    ``max_facts`` and ``max_work`` are the limits of :func:`reasoner` for each reasoning; past them
    every method raises :class:`~chronograph.LimitExceededError`.

    ``left_graph`` and ``right_graph`` select the graphs of the ontologies, as for :func:`align`. A
    correspondence that stands in one of them belongs to the ontologies, so it is never removed.

    :class:`~chronograph.InvalidValueError` for a confidence outside ``[0, 1]``, a source or a
    target that is not an absolute IRI, two correspondences with the same axiom, or a parallel edge
    that is read and is no triple."""
    left, right = _graph_names(left_graph), _graph_names(right_graph)
    limits = (exact_limit, max_nodes, max_updates, max_facts, max_work)
    raw = _ontology_repair(a, b, _raw(alignment), method, profile, *limits, left, right)
    return _repair(raw)


@dataclass(frozen=True)
class Integration:
    """The result of :func:`integrate`."""

    snapshot: Snapshot
    """The integrated ontology: a child of ``a`` with the triples of ``b`` and of the kept
    correspondences, whose confidence, matcher and provenance are edge attributes. The graph that
    holds it is the ``graph`` of :func:`integrate`."""
    taxonomy: Snapshot
    """The taxonomy view: a simple directed graph with a node per group of equivalent named
    classes, without the terms of RDF, RDFS, OWL and XSD (its smallest IRI; attributes ``members``
    and ``ontologies``, which is empty if only triples that ``graph`` had before mention the group)
    and an edge from each group to each of its direct superclass groups."""
    correspondences: tuple[Correspondence, ...]
    """The correspondences written, sorted."""
    repair: Repair | None
    """The repair, unless disabled."""
    report: dict[str, int | list[str]]
    """Counts: ``triples``, ``classes``, ``groups``, ``merged_groups``, ``taxonomy_edges``,
    ``correspondences``, ``removed``, ``written`` (new triples of correspondences),
    ``already_asserted``, ``cross_subsumptions``, ``inconsistencies``, and the list
    ``unsatisfiable``."""


def integrate(
    a: Snapshot,
    b: Snapshot,
    alignment: Iterable[Correspondence | Sequence[object]],
    *,
    left_graph: GraphSelection = None,
    right_graph: GraphSelection | EllipsisType = ...,
    graph: str | EllipsisType | None = ...,
    repair: bool = True,
    method: Literal["auto", "greedy", "exact"] = "auto",
    profile: Profile = "owl-rl",
    exact_limit: SupportsIndex = 40,
    max_nodes: SupportsIndex = 1_000_000,
    max_updates: SupportsIndex = 10_000,
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
    vocabulary: Literal["owl", "skos"] = "owl",
    provenance: str = "chronograph.ontology",
    message: str = "integrate",
) -> Integration:
    """Integrates ``b`` into ``a`` through ``alignment``: repairs the alignment first (unless
    ``repair=False``; the other repair options as for :func:`repair`), then adds the triples of
    ``b`` and of the kept correspondences to a branch of ``a`` (IRIs and namespaces stay as they
    are; blank nodes stay apart, as in an RDF merge, except that two versions of one lineage share
    those of the last version that both contain) and commits it with ``message``. Each correspondence's
    triple carries the attributes ``confidence``, ``matcher`` and ``provenance``, written as RDF
    1.2 annotations by :func:`chronograph.rdf.serialize`. ``vocabulary`` writes the
    correspondences as OWL axioms or as SKOS mapping properties. The taxonomy and the report come
    from a reasoner (``profile``) over the result.

    ``left_graph`` and ``right_graph`` select the graphs of the ontologies, as for :func:`align`.
    Without ``right_graph``, the ontology is the default graph of ``b``, and the named graphs of ``b``
    are added too, each under its name; with it (``None`` included), no other graph of ``b`` is read.
    ``graph`` is the graph that gets the triples of both ontologies and of the correspondences
    (``None`` for the default graph): without it, the graph that ``left_graph`` selects, so several
    of them need it (:class:`~chronograph.InvalidValueError` otherwise). It keeps the triples it has;
    the taxonomy and the report count them, and the repair does not read them. Blank nodes of two
    graphs of one snapshot with the same label are one node.

    :class:`~chronograph.InvalidValueError` for the alignments that :func:`repair` rejects, for a
    class and a property correspondence of the same two IRIs that would be one SKOS triple with
    different evidence, and for a parallel edge that is read or in ``graph`` and is no triple."""
    snapshot, taxonomy, kept, repaired, report = _ontology_integrate(
        a,
        b,
        _raw(alignment),
        repair,
        method,
        profile,
        exact_limit,
        max_nodes,
        max_updates,
        max_facts,
        max_work,
        vocabulary,
        provenance,
        message,
        _graph_names(left_graph),
        None if right_graph is ... else _graph_names(right_graph),
        [] if graph is ... else [graph],
    )
    return Integration(
        snapshot=snapshot,
        taxonomy=taxonomy,
        correspondences=tuple(_correspondence(c) for c in kept),
        repair=None if repaired is None else _repair(repaired),
        report=report,
    )


class SyntheticPair(NamedTuple):
    """Two generated ontologies and their reference alignment (see :func:`generate_pair`)."""

    a: Snapshot
    b: Snapshot
    reference: list[Correspondence]


def generate_pair(
    seed: SupportsIndex = 0,
    *,
    classes: SupportsIndex = 60,
    properties: SupportsIndex = 8,
    synonyms: FloatInput = 0.3,
    label_noise: FloatInput = 0.3,
    structure_noise: FloatInput = 0.1,
    drop: FloatInput = 0.1,
    extra: FloatInput = 0.1,
    disjointness: FloatInput = 0.3,
) -> SyntheticPair:
    """A seeded pair of ontologies with a reference alignment. Ontology ``a``
    (``http://example.org/a/``) is a random taxonomy of ``classes`` named classes with
    pseudo-word labels, ``skos:altLabel`` synonyms (probability ``synonyms``), disjoint siblings
    (``disjointness``) and ``properties`` object properties with domains and ranges. Ontology
    ``b`` (``http://example.org/b/``) is a perturbed copy with shuffled opaque IRIs: classes
    dropped (``drop``) and added (``extra``, a fraction of ``classes``), labels perturbed
    (``label_noise``: a synonym, a typo, reordered or dropped words, another spelling style),
    some labels written as ``skos:prefLabel``, subclass links moved up a level
    (``structure_noise``). The reference maps every class and property ``b`` kept. The same seed
    and options give the same pair on every platform."""
    a, b, reference = _ontology_generate(
        seed, classes, properties, synonyms, label_noise, structure_noise, drop, extra, disjointness
    )
    return SyntheticPair(a, b, [_correspondence(c) for c in reference])
