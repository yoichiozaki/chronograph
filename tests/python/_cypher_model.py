"""Cypher as docs/query.md describes it, for tests with random queries (not a test module).

:class:`Model` evaluates a query clause by clause on plain dictionaries: every pattern by going through all nodes and
edges, without an index, a plan or a shortcut. :class:`Generator` makes random graphs and queries, in which names come
back after a projection and hide each other, and :func:`write_query` gives their text.

Values are those of Python; a node is a :class:`Node` and an edge an :class:`Edge`. A query is a list of clauses:

- ``match optional [pattern] condition``, ``unwind e name``, ``with projection`` and ``return projection``;
- a pattern is a node and a list of steps ``(relationship, node)``, all of them dictionaries;
- a projection is a dictionary with ``items`` (expressions and names), ``star``, ``distinct``, ``order``, ``skip``,
  ``limit`` and ``where``;
- an expression is a tuple with its operator first: ``lit value``, ``var name``, ``prop e key``, ``cmp e [(op, e)]``,
  ``bin op a b``, ``not e``, ``neg e``, ``isnull e negated``, ``label e [label]``, ``list [e]``, ``index e e``,
  ``slice e low high``, ``case [(e, e)] e``, ``fn name [e]``, ``agg name e distinct`` (``None`` for ``*``; a
  percentile has its second argument last), ``comprehension name e where map``, ``quantifier which name e where``,
  ``exists [clause]``, ``count [clause]``, ``pattern pattern`` and ``gather pattern where e`` (a pattern
  comprehension).

The dictionary of the first node of a pattern can also have the name of its ``path`` and be ``shortest``:
``shortestPath`` or ``allShortestPaths``.
"""

from __future__ import annotations

import collections
import functools
import math
import random
import statistics
from collections.abc import Callable, Iterable, Iterator, Sequence
from dataclasses import dataclass
from fractions import Fraction
from typing import Any, TypeAlias

Tree: TypeAlias = tuple[Any, ...]
Pattern: TypeAlias = tuple[dict[str, Any], list[tuple[dict[str, Any], dict[str, Any]]]]
Row: TypeAlias = dict[str, Any]
Key: TypeAlias = tuple[str, str]


class QueryError(Exception):
    """The query has no answer: a value of the wrong type, say, or a division by zero."""


@dataclass(frozen=True, slots=True)
class Node:
    id: str


@dataclass(frozen=True, slots=True)
class Edge:
    u: str
    v: str


@dataclass(frozen=True, slots=True)
class Path:
    nodes: tuple[Node, ...]
    edges: tuple[Edge, ...]


class PropertyGraph:
    """Nodes and edges with their attributes; an undirected edge has the smaller ID first.

    In a multigraph an edge stands for its parallel edges: they are its attributes, and its weight is the smallest."""

    def __init__(self, directed: bool, multigraph: bool = False) -> None:
        self.directed = directed
        self.multigraph = multigraph
        self.nodes: dict[str, dict[str, Any]] = {}
        self.edges: dict[Key, tuple[int, dict[str, Any]]] = {}

    def add_parallel(self, u: str, v: str, key: str, weight: int, attributes: dict[str, Any]) -> None:
        least, records = self.edges.get(self.key(u, v), (weight, {}))
        records = {**records, key: {"attrs": attributes, "weight": weight}}
        self.edges[self.key(u, v)] = (min(least, weight), records)

    def key(self, u: str, v: str) -> Key:
        return (u, v) if self.directed or u <= v else (v, u)

    def labels(self, node: str) -> list[str]:
        attributes = self.nodes[node]
        labels = [attributes["label"]] if "label" in attributes else []
        return labels + [label for label in attributes.get("labels", []) if label not in labels]

    def neighbors(self, node: str, direction: str) -> list[tuple[str, Key]]:
        """Neighbors in the order of their IDs, with the edge. Of two directed edges the outgoing one comes first."""
        found = []
        for u, v in self.edges:
            if u == node and (direction != "in" or not self.directed):
                found.append((v, 0, (u, v)))
            if (
                v == node
                and (direction != "out" or not self.directed)
                and (u != v or (direction == "in" and self.directed))
            ):
                found.append((u, 1, (u, v)))
        return [(other, key) for other, _, key in sorted(found)]


# --- values --------------------------------------------------------------------------------------


def is_number(x: Any) -> bool:
    return isinstance(x, (int, float)) and not isinstance(x, bool)


def sign(a: Any, b: Any) -> int:
    return int(a > b) - int(a < b)


def number_sign(a: float, b: float) -> int:
    """Numbers compare by their exact value."""
    return sign(Fraction(a), Fraction(b)) if math.isfinite(a) and math.isfinite(b) else sign(a, b)


def equal(a: Any, b: Any) -> bool | None:
    """``=``, which is ``None`` (unknown) for a null."""
    if a is None or b is None:
        return None
    if is_number(a) and is_number(b):
        return a == a and b == b and number_sign(a, b) == 0
    pairs: list[tuple[Any, Any]]
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            return False
        pairs = list(zip(a, b, strict=True))
    elif isinstance(a, dict) and isinstance(b, dict):
        if a.keys() != b.keys():
            return False
        pairs = [(a[k], b[k]) for k in a]
    else:
        return type(a) is type(b) and bool(a == b)
    return conjunction(equal(x, y) for x, y in pairs)


def conjunction(values: Iterable[bool | None]) -> bool | None:
    known = [*values]
    return False if False in known else None if None in known else True


def negation(value: bool | None) -> bool | None:
    return None if value is None else not value


def related(operator: str, a: Any, b: Any) -> bool | None:
    if operator in ("=", "<>"):
        same = equal(a, b)
        return same if operator == "=" else negation(same)
    order = sign_of(a, b)
    if order is None:
        return None
    if math.isnan(order):
        return False
    return {"<": order < 0, "<=": order <= 0, ">": order > 0, ">=": order >= 0}[operator]


def sign_of(a: Any, b: Any) -> float | None:
    """How ``<`` sees two values: a sign, NaN if a number is NaN, and ``None`` if they do not compare."""
    if is_number(a) and is_number(b):
        return math.nan if a != a or b != b else number_sign(a, b)
    if isinstance(a, list) and isinstance(b, list):
        for x, y in zip(a, b, strict=False):
            order = sign_of(x, y)
            if order != 0:
                return order
        return sign(len(a), len(b))
    return sign(a, b) if isinstance(a, (str, bool)) and type(a) is type(b) else None


def total(a: Any, b: Any) -> int:
    """The order of ``ORDER BY``, grouping and ``DISTINCT``, in which every two values compare."""
    ranks = [rank(a), rank(b)]
    if ranks[0] != ranks[1]:
        return sign(*ranks)
    if isinstance(a, dict):
        for x, y in zip(sorted(a), sorted(b), strict=False):
            if order := sign(x, y) or total(a[x], b[y]):
                return order
        return sign(len(a), len(b))
    if isinstance(a, list):
        return next((order for x, y in zip(a, b, strict=False) if (order := total(x, y))), sign(len(a), len(b)))
    if isinstance(a, Node):
        return sign(a.id, b.id)
    if isinstance(a, Edge):
        return sign((a.u, a.v), (b.u, b.v))
    if isinstance(a, Path):
        return sign(along(a), along(b))
    if a is None:
        return 0
    if is_number(a):
        return sign(a != a, b != b) if a != a or b != b else number_sign(a, b)
    return sign(a, b)


def along(path: Path) -> list[Key]:
    """What two paths are compared by: the first node, then every relationship with the node after it."""
    out = [(path.nodes[0].id, "")]
    for edge, node in zip(path.edges, path.nodes[1:], strict=True):
        out += [(edge.u, edge.v), (node.id, "")]
    return out


def rank(value: Any) -> int:
    kinds = [dict, Node, Edge, list, Path, str, bool]
    return next((i for i, kind in enumerate(kinds) if isinstance(value, kind)), 8 if value is None else 7)


def same_row(a: Sequence[Any], b: Sequence[Any]) -> bool:
    return all(total(x, y) == 0 for x, y in zip(a, b, strict=True))


def distinct(rows: Iterable[Any], of: Any = lambda row: row) -> list[Any]:
    kept: list[Any] = []
    for row in rows:
        if not any(same_row(of(row), of(other)) for other in kept):
            kept.append(row)
    return kept


def returned(value: Any) -> Any:
    """A value as the library returns it."""
    if isinstance(value, Node):
        return value.id
    if isinstance(value, Edge):
        return [value.u, value.v]
    if isinstance(value, Path):
        return {"nodes": [returned(x) for x in value.nodes], "relationships": [returned(x) for x in value.edges]}
    if isinstance(value, list):
        return [returned(x) for x in value]
    if isinstance(value, dict):
        return {k: returned(x) for k, x in value.items()}
    return value


def has_aggregate(e: Any) -> bool:
    if isinstance(e, tuple) and e[:1] in (("exists",), ("count",)):
        return False  # Those of a subquery are its own.
    return isinstance(e, (tuple, list)) and (e[:1] == ("agg",) or any(map(has_aggregate, e)))


# --- evaluation ----------------------------------------------------------------------------------


def checked(value: Any) -> bool | None:
    if value is not None and not isinstance(value, bool):
        raise QueryError("a condition must be a boolean")
    return value


class Model:
    def __init__(self, graph: PropertyGraph) -> None:
        self.graph = graph
        self.peak_rows = 0
        self.trails_of: collections.Counter[int] = collections.Counter()

    def attributes(self, x: Any) -> dict[str, Any]:
        if isinstance(x, Node):
            return self.graph.nodes[x.id]
        if isinstance(x, Edge):
            return self.graph.edges[x.u, x.v][1]
        if isinstance(x, dict):
            return x
        raise QueryError("only nodes, edges and maps have properties")

    def evaluate(self, e: Tree, row: Row, group: list[Row] | None = None) -> Any:
        """The value of an expression for a row; that of an aggregate over the rows of its ``group``."""

        def value(part: Tree) -> Any:
            return self.evaluate(part, row, group)

        match e:
            case ("lit", constant):
                return constant
            case ("var", name):
                return row[name]
            case ("prop", operand, key):
                x = value(operand)
                return None if x is None else self.attributes(x).get(key)
            case ("cmp", first, others):
                values = [value(first), *(value(x) for _, x in others)]
                return conjunction(
                    related(operator, a, b) for (operator, _), a, b in zip(others, values, values[1:], strict=False)
                )
            case ("not", operand):
                return negation(checked(value(operand)))
            case ("neg", operand):
                x = value(operand)
                if isinstance(x, dict):
                    raise QueryError("a map has no negative")
                return None if x is None else -x
            case ("isnull", operand, negated):
                return (value(operand) is None) != negated
            case ("label", operand, labels):
                x = value(operand)
                if x is None:
                    return None
                if isinstance(x, Edge):
                    return {self.attributes(x).get("type")} == set(labels)
                if not isinstance(x, Node):
                    raise QueryError("only nodes have labels, and only edges a type")
                return set(labels) <= set(self.graph.labels(x.id))
            case ("list", operands):
                return [value(x) for x in operands]
            case ("bin", "AND" | "OR" as operator, a, b):
                # The second operand counts only if the first one leaves the result open.
                first = checked(value(a))
                decided = operator == "OR"
                return decided if first is decided else binary(operator, first, value(b))
            case ("bin", operator, a, b):
                return binary(operator, value(a), value(b))
            case ("index", operand, position):
                x, i = value(operand), value(position)
                if x is None or i is None:
                    return None
                return x[i] if -len(x) <= i < len(x) else None
            case ("slice", operand, low, high):
                x, bounds = value(operand), [value(bound) for bound in (low, high) if bound is not None]
                if x is None or None in bounds:
                    return None
                return x[None if low is None else value(low) : None if high is None else value(high)]
            case ("case", branches, otherwise):
                for condition, result in branches:
                    if checked(value(condition)):
                        return value(result)
                return None if otherwise is None else value(otherwise)
            case ("comprehension", name, operand, where, result):
                x = value(operand)
                if x is None:
                    return None
                rows = [{**row, name: item} for item in x]
                kept = [r for r in rows if where is None or checked(self.evaluate(where, r, group))]
                return [r[name] if result is None else self.evaluate(result, r, group) for r in kept]
            case ("quantifier", which, name, operand, where):
                x = value(operand)
                if x is None:
                    return None
                answers = [checked(self.evaluate(where, {**row, name: item}, group)) for item in x]
                # Unknown, if the answer depends on the elements for which the condition is unknown.
                possible = {
                    {"any": n > 0, "none": n == 0, "all": n == len(answers), "single": n == 1}[which]
                    for n in range(answers.count(True), answers.count(True) + answers.count(None) + 1)
                }
                return possible.pop() if len(possible) == 1 else None
            case ("exists", clauses):
                return bool(self.rows(clauses, [dict(row)]))
            case ("count", clauses):
                return len(self.rows(clauses, [dict(row)]))
            case ("pattern", pattern):
                return any(True for _ in self.matches([pattern], dict(row), frozenset()))
            case ("gather", pattern, where, result):
                found = self.matches([pattern], dict(row), frozenset())
                kept = [r for r in found if where is None or checked(self.evaluate(where, r))]
                return [self.evaluate(result, r) for r in kept]
            case ("agg", name, operand, only_distinct, *second):
                assert group is not None
                if operand is None:
                    return len(group)
                values = [x for r in group if (x := self.evaluate(operand, r)) is not None]
                terms = distinct(([x] for x in values), list) if only_distinct else [[x] for x in values]
                return percentile(name, terms, *map(value, second)) if second else aggregate(name, terms)
            case ("fn", name, operands):
                return self.call(name, [value(x) for x in operands])
        raise AssertionError(e)

    def call(self, name: str, arguments: list[Any]) -> Any:
        if name == "coalesce":
            return next((x for x in arguments if x is not None), None)
        if name == "range":
            return list(range(arguments[0], arguments[1] + 1))
        if None in arguments:
            return None
        if name in FUNCTIONS:
            if any(isinstance(x, dict) for x in arguments):
                raise QueryError("no function of numbers and strings takes a map")
            return FUNCTIONS[name](*arguments)
        x = arguments[0]
        if isinstance(x, Path):
            return {"nodes": [*x.nodes], "relationships": [*x.edges], "length": len(x.edges)}[name]
        if name in ("size", "head", "last"):
            return len(x) if name == "size" else None if not x else x[0] if name == "head" else x[-1]
        if name == "id":
            return x.id
        if name == "labels":
            return self.graph.labels(x.id)
        if name == "weight":
            return self.graph.edges[x.u, x.v][0]
        directions = {
            "degree": ["out", "in"] if self.graph.directed else ["out"],
            "out_degree": ["out"],
            "in_degree": ["in"],
        }
        return sum(len(self.graph.neighbors(x.id, direction)) for direction in directions[name])

    # Patterns

    def fits(self, wanted: dict[str, Any], attributes: dict[str, Any], row: Row) -> bool:
        return all(equal(attributes.get(k), self.evaluate(e, row)) is True for k, e in wanted["properties"])

    def bound(self, row: Row, name: str | None, value: Any) -> Row | None:
        """The row with a value for the variable, unless it has another one already."""
        if name is None:
            return row
        if name in row:
            return row if equal(row[name], value) is True else None
        return {**row, name: value}

    def node(self, wanted: dict[str, Any], node: str, row: Row) -> Row | None:
        if not set(wanted["labels"]) <= set(self.graph.labels(node)):
            return None
        return self.bound(row, wanted["name"], Node(node)) if self.fits(wanted, self.graph.nodes[node], row) else None

    def matches(self, patterns: list[Pattern], row: Row, used: frozenset[Key]) -> Iterator[Row]:
        """The rows of all ways to match the patterns, which use no edge twice."""
        if not patterns:
            yield row
            return
        (first, steps), *rest = patterns
        starts = sorted(self.graph.nodes)
        if first["name"] in row:
            start = row[first["name"]]
            if start is not None and not isinstance(start, Node):
                raise QueryError("a pattern starts at a node")
            starts = [] if start is None else [start.id]
        for start in starts:
            begun = self.node(first, start, row)
            if begun is not None:
                yield from self.follow(first, steps, Path((Node(start),), ()), begun, used, rest)

    def follow(
        self,
        first: dict[str, Any],
        steps: list[tuple[dict[str, Any], dict[str, Any]]],
        path: Path,
        row: Row,
        used: frozenset[Key],
        rest: list[Pattern],
    ) -> Iterator[Row]:
        """The rows of all ways to go on from the end of ``path``, which is what the pattern has matched so far."""
        if not steps:
            name = first.get("path")
            yield from self.matches(rest, {**row, name: path} if name else row, used)
            return
        (relationship, end), *others = steps
        at = path.nodes[-1].id
        ways: Iterator[tuple[str, list[Key]]]
        if which := first.get("shortest"):
            ways = (way for way in self.shortest(which, relationship, at, row) if not used & {*way[1]})
        else:
            ways = self.trails(relationship, at, row, used, [])
        for node, trail in ways:
            if relationship["hops"]:
                # A row limit counts the trails of each relationship, whatever they lead to.
                self.trails_of[id(relationship)] += 1
                self.peak_rows = max(self.peak_rows, self.trails_of[id(relationship)])
            edges = [Edge(*key) for key in trail]
            joined = self.bound(row, relationship["name"], edges if relationship["hops"] else edges[0])
            joined = None if joined is None else self.node(end, node, joined)
            if joined is not None:
                nodes = tuple(map(Node, visited(at, trail)))
                longer = Path(path.nodes[:-1] + nodes, path.edges + tuple(edges))
                yield from self.follow(first, others, longer, joined, used | {*trail}, rest)

    def shortest(self, which: str, relationship: dict[str, Any], at: str, row: Row) -> Iterator[tuple[str, list[Key]]]:
        """The shortest of all trails to each node, the nearest nodes first."""
        low, high = relationship["hops"] or (1, 1)
        trails = [*self.trails({**relationship, "hops": (0, None)}, at, row, frozenset(), [])]
        trails.sort(key=lambda way: len(way[1]))
        place: dict[str, int] = {}
        for i, (node, _) in enumerate(trails):
            place.setdefault(node, i)

        def backwards(trail: list[Key]) -> list[tuple[int, bool]]:
            """Of several ways to a node, those come first whose node before it does."""
            nodes = visited(at, trail)
            return [(place[u], key != (u, v)) for u, v, key in zip(nodes, nodes[1:], trail, strict=False)][::-1]

        for node, i in place.items():
            least = len(trails[i][1])
            if low <= least and (high is None or least <= high):
                ways = [trail for end, trail in trails if end == node and len(trail) == least]
                ways.sort(key=backwards)
                yield from ((node, trail) for trail in (ways[:1] if which == "shortestPath" else ways))

    def trails(
        self, relationship: dict[str, Any], at: str, row: Row, used: frozenset[Key], trail: list[Key]
    ) -> Iterator[tuple[str, list[Key]]]:
        """Where one relationship can lead, the shorter ways first."""
        low, high = relationship["hops"] or (1, 1)
        if len(trail) >= low:
            yield at, trail
        if high is None or len(trail) < high:
            for node, key in self.graph.neighbors(at, relationship["direction"]):
                attributes = self.graph.edges[key][1]
                kinds = relationship["types"]
                if key in used or key in trail or (kinds and attributes.get("type") not in kinds):
                    continue
                if self.fits(relationship, attributes, row):
                    yield from self.trails(relationship, node, row, used, [*trail, key])

    # Clauses

    def rows(self, clauses: list[Tree], rows: list[Row]) -> list[Any]:
        """The rows after some clauses: values in the order of the columns after a ``return``."""
        for clause in clauses:
            match clause:
                case ("match", optional, patterns, condition):
                    self.trails_of.clear()
                    out = []
                    for row in rows:
                        found = [
                            r
                            for r in self.matches(patterns, row, frozenset())
                            if condition is None or checked(self.evaluate(condition, r))
                        ]
                        new = {name: None for pattern in patterns for name in names_of(pattern)}
                        out += found or ([{**new, **row}] if optional else [])
                    rows = out
                case ("unwind", e, name):
                    items = [(row, self.evaluate(e, row)) for row in rows]
                    rows = [
                        {**row, name: x}
                        for row, value in items
                        for x in ([] if value is None else value if isinstance(value, list) else [value])
                    ]
                case ("with", projection):
                    names = [name for _, name in columns(projection)]
                    rows = [dict(zip(names, values, strict=True)) for values in self.project(projection, rows)]
                case ("return", projection):
                    result = self.project(projection, rows)
                    self.peak_rows = max(self.peak_rows, len(result))
                    return result
            self.peak_rows = max(self.peak_rows, len(rows))
        return rows

    def project(self, projection: dict[str, Any], rows: list[Row]) -> list[list[Any]]:
        items = columns(projection)
        grouped = any(has_aggregate(e) for e, _ in items)
        if grouped or projection["distinct"] or projection["order"]:
            # A leading projection can collect the implicit input row even if its page is empty.
            self.peak_rows = max(self.peak_rows, len(rows))
        # Each row of the result with the rows that it comes from.
        out: list[tuple[list[Any], list[Row]]]
        if grouped:
            keys = [e for e, _ in items if not has_aggregate(e)]
            if not grouped_well(items):
                raise QueryError("not a grouping key")
            groups: list[tuple[list[Any], list[Row]]] = [] if keys else [([], [])]
            for row in rows:
                key = [self.evaluate(e, row) for e in keys]
                group = next((members for other, members in groups if same_row(other, key)), None)
                if group is None:
                    groups.append((key, [row]))
                else:
                    group.append(row)
            out = [([self.evaluate(e, g[0] if g else {}, g) for e, _ in items], g) for _, g in groups]
        else:
            out = [([self.evaluate(e, row) for e, _ in items], [row]) for row in rows]
        if projection["distinct"] or projection["order"]:
            self.peak_rows = max(self.peak_rows, len(out))
        if projection["distinct"]:
            out = distinct(out, lambda pair: pair[0])

        def afterwards(e: Tree, values: list[Any], members: list[Row]) -> Any:
            """What ``ORDER BY`` and ``WHERE`` read: the columns, and without grouping also the row before."""
            named = {name: value for (_, name), value in zip(items, values, strict=True)}
            if not grouped and not projection["distinct"]:
                return self.evaluate(e, {**members[0], **named})
            hidden = {name for item, name in items if item != ("var", name)}
            known = [(item, x) for (item, _), x in zip(items, values, strict=True) if not hidden & reads(item)]
            # Patterns also know the variables that are items.
            variables = {item[1]: x for item, x in known if item[0] == "var"}
            return self.evaluate(substitute(e, known), {**variables, **named}, members)

        for e, descending in reversed(projection["order"]):
            order = functools.cmp_to_key(total)
            out.sort(key=lambda pair, e=e, order=order: order(afterwards(e, *pair)), reverse=descending)  # type: ignore[misc]
        first = projection["skip"] or 0
        out = out[first:] if projection["limit"] is None else out[first : first + projection["limit"]]
        where = projection["where"]
        return [values for values, members in out if where is None or checked(afterwards(where, values, members))]


def visited(start: str, trail: list[Key]) -> list[str]:
    nodes = [start]
    for u, v in trail:
        nodes.append(v if u == nodes[-1] else u)
    return nodes


def grouped_well(items: list[tuple[Tree, str]]) -> bool:
    """Whether no row variable is left beside the aggregates when the keys are constants, even on empty input."""
    keys = [(e, None) for e, _ in items if not has_aggregate(e)]
    return not any(has_aggregate(e) and reads(substitute(e, keys)) for e, _ in items)


def substitute(e: Any, known: list[tuple[Tree, Any]]) -> Any:
    """Replace known expressions by their values only where their variables still mean the same thing."""
    if isinstance(e, list):
        return [substitute(x, known) for x in e]
    if not isinstance(e, tuple) or not e or e[0] == "agg":
        return e
    for item, value in known:
        if repr(item) == repr(e):  # 2 and 2.0 are equal, but not the same literal.
            return ("lit", value)
    if e[0] in ("lit", "var", "exists", "count", "pattern", "gather"):
        return e
    if e[0] in ("comprehension", "quantifier"):
        index = 2 if e[0] == "comprehension" else 3
        local = e[index - 1]
        inner = [(item, value) for item, value in known if local not in reads(item)]
        return (*e[:index], substitute(e[index], known), *(substitute(x, inner) for x in e[index + 1 :]))
    return tuple(substitute(x, known) for x in e)


def reads(e: Any, *, within: bool = False) -> set[str]:
    """Free names except inside aggregates, including all names in patterns.

    ``within`` a subquery, also those inside its aggregates."""
    if isinstance(e, dict):
        return reads([*e.values()], within=within) | {e[key] for key in ("name", "path") if e.get(key)}
    if not isinstance(e, (tuple, list)):
        return set()
    if e[:1] == ("agg",) and not within:
        return set()
    if e[:1] == ("var",):
        return {e[1]}
    if e[:1] == ("comprehension",):
        return reads(e[2], within=within) | (reads(e[3:], within=within) - {e[1]})
    if e[:1] == ("quantifier",):
        return reads(e[3], within=within) | (reads(e[4], within=within) - {e[2]})
    within = within or e[:1] in (("exists",), ("count",))
    return set().union(*(reads(x, within=within) for x in e))


def columns(projection: dict[str, Any]) -> list[tuple[Tree, str]]:
    return [*((("var", name), name) for name in projection["star"]), *projection["items"]]


def names_of(pattern: Pattern) -> list[str]:
    first, steps = pattern
    names = [part["name"] for part in [first, *(p for step in steps for p in step)]] + [first.get("path")]
    return [name for name in names if name is not None]


def binary(operator: str, a: Any, b: Any) -> Any:
    if operator == "AND":
        return conjunction([checked(a), checked(b)])
    if operator == "OR":
        return negation(conjunction([negation(checked(a)), negation(checked(b))]))
    if operator == "XOR":
        return None if checked(a) is None or checked(b) is None else a != b
    if operator == "IN":
        if b is None:
            return None
        return negation(conjunction(negation(equal(a, x)) for x in b))
    if operator in ("STARTS WITH", "ENDS WITH", "CONTAINS"):
        if not isinstance(a, str) or not isinstance(b, str):
            return None
        return b in a if operator == "CONTAINS" else a.startswith(b) if operator == "STARTS WITH" else a.endswith(b)
    if a is None or b is None:
        return None
    if isinstance(a, dict) or isinstance(b, dict):
        raise QueryError("no arithmetic with maps")
    if operator in "/%":
        if b == 0:
            raise QueryError("division by zero")
        quotient = abs(a) // abs(b) * sign(a, 0) * sign(b, 0)
        return quotient if operator == "/" else a - quotient * b
    if operator == "^":
        return float(Fraction(a) ** b)
    result = {"+": a + b, "-": a - b, "*": a * b}[operator]
    if isinstance(result, int) and not -(2**63) <= result < 2**63:
        raise QueryError("overflow")
    return result


def aggregate(name: str, values: list[list[Any]]) -> Any:
    terms = [x for [x] in values]
    if name == "count":
        return len(terms)
    if name == "collect":
        return terms
    if name in ("min", "max"):
        order = functools.cmp_to_key(total)
        # Of equal numbers the first one is the minimum, and the last one the maximum.
        return None if not terms else min(terms, key=order) if name == "min" else max(reversed(terms), key=order)
    if not all(map(is_number, terms)):
        raise QueryError("only numbers have a sum")
    if name == "sum":
        return sum(terms)
    if name in ("stDev", "stDevP"):
        if len(terms) < 2:
            return 0.0
        return statistics.stdev(terms) if name == "stDev" else statistics.pstdev(terms)
    return float(sum(map(Fraction, terms)) / len(terms)) if terms else None


def percentile(name: str, values: list[list[Any]], place: float | None) -> Any:
    terms = sorted((x for [x] in values), key=functools.cmp_to_key(total))
    if not terms or place is None:
        return None
    p = Fraction(place)
    if name == "percentileDisc":
        # The first value that has at least this share of the values up to and with itself.
        return next(x for i, x in enumerate(terms, 1) if Fraction(i, len(terms)) >= p)
    low, part = divmod(p * (len(terms) - 1), 1)
    if part == 0:
        return float(terms[low])
    return float(Fraction(terms[low]) * (1 - part) + Fraction(terms[low + 1]) * part)


def to_boolean(x: Any) -> bool | None:
    return {"true": True, "false": False}.get(x.strip().lower()) if isinstance(x, str) else x != 0


FUNCTIONS: dict[str, Callable[..., Any]] = {
    "substring": lambda text, start, length=None: text[start:][:length],
    "left": lambda text, length: text[:length],
    "right": lambda text, length: text[max(0, len(text) - length) :],
    "replace": lambda text, old, new: text.replace(old, new),
    "split": lambda text, by: text.split(by) if by else [*text] or [""],
    "ltrim": str.lstrip,
    "rtrim": str.rstrip,
    "reverse": lambda x: x[::-1],
    "toBoolean": to_boolean,
    "sign": lambda x: sign(x, 0),
    "floor": lambda x: float(math.floor(x)),
    "pi": lambda: math.pi,
    "e": lambda: math.e,
    "exp": math.exp,
    "log": math.log,
    "log10": math.log10,
    "sin": math.sin,
    "cos": math.cos,
    "tan": math.tan,
    "asin": math.asin,
    "acos": math.acos,
    "atan": math.atan,
    "atan2": math.atan2,
    "degrees": math.degrees,
    "radians": math.radians,
    "haversin": lambda x: (1 - math.cos(x)) / 2,
}
"""What the guide says of functions of plain values. None of them is asked with a null."""


# --- random graphs and queries -------------------------------------------------------------------

IDS = ["a", "b", "c", "d", "e", "f", "g", "h", "Z", "é"]
Scope: TypeAlias = dict[str, str]
"""The variables in scope with the kind of their values: ``int``, ``node``, ``edge``, ``ints``, ``nodes``, ..."""


class Generator:
    """Graphs and queries. Names are few, so that they come back after a projection and hide each other.

    With ``failing``, expressions can divide by zero, most often in the properties of patterns. Which of the rows are
    looked at before an error is up to the engine, so such queries are compared with the engine, not with the model.
    With ``exhaustive``, every clause runs to completion, without subqueries or shortest paths, so the lengths of the
    intermediate tables and the numbers of trails give the exact row limit.
    With ``maintained``, there is nothing that a standing query can evaluate from scratch: no subqueries (some of
    them are) and no named or shortest paths.
    """

    def __init__(
        self, rng: random.Random, *, failing: bool = False, exhaustive: bool = False, maintained: bool = False
    ) -> None:
        self.rng = rng
        self.failing = failing
        self.exhaustive = exhaustive
        self.subqueries = not (exhaustive or maintained)
        self.paths = not maintained
        # The variables that a grouped or distinct projection returns. Its ORDER BY and WHERE see them still.
        self.projected: set[str] = set()

    def pick(self, **weights: float) -> str:
        return self.rng.choices(list(weights), list(weights.values()))[0]

    def chance(self, probability: float) -> bool:
        return self.rng.random() < probability

    # Graphs

    def graph(self, *, multigraph: bool = False) -> PropertyGraph:
        rng = self.rng
        graph = PropertyGraph(self.chance(0.7), multigraph)
        # An error of the first version hides those that come with a change, so failing queries start with little.
        for node in rng.sample(IDS, rng.randint(0, 3 if self.failing else 6)):
            graph.nodes[node] = self.node_attributes()
        if graph.nodes:
            for _ in range(rng.randint(0, 2 if self.failing else 9)):
                u, v = rng.choices(list(graph.nodes), k=2)
                if multigraph:
                    # A property of the edge is the parallel edge with this key, a map.
                    key = rng.choice(["0", "1", "k", "x"])
                    graph.add_parallel(u, v, key, rng.randint(0, 4), self.edge_attributes())
                else:
                    graph.edges[graph.key(u, v)] = (rng.randint(0, 4), self.edge_attributes())
        return graph

    def node_attributes(self) -> dict[str, Any]:
        rng = self.rng
        attributes: dict[str, Any] = {}
        if self.chance(0.7):
            attributes["x"] = rng.randint(0, 3)
        if self.chance(0.5):
            attributes["y"] = rng.choice([0, 1, 2, 3, 1, 2, 1.0, 2.0, 1.5, -1])
        if self.chance(0.4):
            attributes["s"] = rng.choice(["", "a", "ab", "b", "é"])
        if self.chance(0.3):
            attributes["l"] = rng.choices([1, 2, 3], k=rng.randint(0, 3))
        kind = self.pick(label=3, labels=3, neither=4)
        if kind == "label":
            attributes["label"] = rng.choice("AB")
        elif kind == "labels":
            attributes["labels"] = rng.sample("ABC", rng.randint(1, 2))
        return attributes

    def edge_attributes(self) -> dict[str, Any]:
        attributes: dict[str, Any] = {"type": self.rng.choice("RS")} if self.chance(0.8) else {}
        return attributes | ({"x": self.rng.randint(0, 3)} if self.chance(0.5) else {})

    # Expressions

    def fresh(self, scope: Iterable[str]) -> str:
        """A name that is not in scope, mostly one of the first."""
        free = [name for name in ("a", "b", "c", "d", *(f"v{i}" for i in range(40))) if name not in scope]
        return self.rng.choice(free[:4] if self.chance(0.8) else free)

    def known(self, scope: Scope, *kinds: str) -> Tree | None:
        names = [name for name, kind in scope.items() if kind in kinds]
        return ("var", self.rng.choice(names)) if names else None

    def integer(self, scope: Scope, depth: int = 2) -> Tree:
        rng = self.rng
        name, node, edge, path = (self.known(scope, kind) for kind in ("int", "node", "edge", "path"))
        what = "constant"
        if depth > 0:
            what = self.pick(
                constant=20, name=20 * bool(name), property=25 * bool(node), edge=7 * bool(edge), degree=4 * bool(node),
                calculate=6, coalesce=4, size=4, choose=3, element=4, negate=3, divide=3 * self.failing, sign=2, text=2,
                path=15 * bool(path), gather=4 * (depth > 1 and self.subqueries),
                count=4 * (depth > 1 and self.subqueries),
            )  # fmt: skip
        match what:
            case "name":
                assert name is not None
                return name
            case "property":
                assert node is not None
                return ("prop", node, "x")
            case "edge":
                assert edge is not None
                return ("prop", edge, "x") if self.chance(0.6) else ("fn", "weight", [edge])
            case "degree":
                assert node is not None
                return ("fn", rng.choice(["degree", "out_degree", "in_degree"]), [node])
            case "path":
                assert path is not None
                return ("fn", "length", [path])
            case "gather":
                return ("fn", "size", [self.gather(scope, depth - 1)])
            case "count":
                pattern = self.pattern(within := dict(scope), steps=(1, 1, 2))
                condition = self.boolean(within, depth - 1, where=True) if self.chance(0.4) else None
                return ("count", [("match", False, [pattern], condition), *self.returned(within)])
            case "calculate":
                return ("bin", rng.choice("+-*"), self.integer(scope, depth - 1), self.integer(scope, depth - 1))
            case "coalesce":
                return ("fn", "coalesce", [self.integer(scope, depth - 1), ("lit", 7)])
            case "size":
                items = self.known(scope, "nodes", "trail")
                return ("fn", "size", [items if items and self.chance(0.7) else self.integers(scope, depth - 1)])
            case "choose":
                otherwise = self.integer(scope, depth - 1) if self.chance(0.6) else None
                return ("case", [(self.boolean(scope, depth - 1), self.integer(scope, depth - 1))], otherwise)
            case "element":
                items = self.integers(scope, depth - 1)
                if self.chance(0.5):
                    return ("fn", rng.choice(["head", "last"]), [items])
                return ("index", items, ("lit", rng.choice([0, 1, -1])))
            case "negate":
                return ("neg", self.integer(scope, depth - 1))
            case "divide":
                return ("bin", "/", self.integer(scope, depth - 1), self.integer(scope, depth - 1))
            case "sign":
                return ("fn", "sign", [self.number(scope, depth - 1)])
            case "text":
                return ("fn", "size", [self.string(scope) if self.chance(0.5) else self.parts(scope)])
        return ("lit", rng.choice([0, 1, 2, 3, None if self.chance(0.3) else -1]))

    def gather(self, scope: Scope, depth: int) -> Tree:
        """A pattern comprehension of integers."""
        within = dict(scope)
        pattern = self.pattern(within, steps=(1, 1, 2))
        where = self.boolean(within, depth, where=True) if self.chance(0.4) else None
        if self.chance(0.2):
            inner = self.pattern(names := dict(within), steps=(1,))
            return ("gather", pattern, where, ("fn", "size", [("gather", inner, None, self.integer(names, 0))]))
        return ("gather", pattern, where, self.integer(within, depth))

    def integers(self, scope: Scope, depth: int = 1) -> Tree:
        rng = self.rng
        name, node = self.known(scope, "ints"), self.known(scope, "node")
        what = self.pick(
            constant=20, name=50 * bool(name), property=15 * bool(node), range=5,
            gather=10 * (depth > 0 and self.subqueries), comprehension=15 * (depth > 0),
            slice=8 * (depth > 0), reverse=4 * (depth > 0),
        )  # fmt: skip
        match what:
            case "name":
                assert name is not None
                return name
            case "property":
                assert node is not None
                return ("prop", node, "l")
            case "range":
                return ("fn", "range", [("lit", rng.randint(0, 2)), ("lit", rng.randint(0, 3))])
            case "comprehension":
                local, inner = self.local(scope)
                where = self.boolean(inner, depth - 1) if self.chance(0.6) else None
                result = self.integer(inner, depth - 1) if self.chance(0.6) else None
                return ("comprehension", local, self.integers(scope, depth - 1), where, result)
            case "gather":
                return self.gather(scope, depth - 1)
            case "slice":
                bounds = [("lit", rng.choice([0, 1, 2, -1, -2])) if self.chance(0.7) else None for _ in range(2)]
                return ("slice", self.integers(scope, depth - 1), *bounds)
            case "reverse":
                return ("fn", "reverse", [self.integers(scope, depth - 1)])
        return ("list", [self.integer(scope, depth - 1) for _ in range(rng.randint(0, 3))])

    def local(self, scope: Scope) -> tuple[str, Scope]:
        """A name for the elements of a list, which may hide a variable."""
        name = self.rng.choice([*scope]) if scope and self.chance(0.5) else self.fresh(scope)
        return name, {**scope, name: "int"}

    def string(self, scope: Scope, depth: int = 1) -> Tree:
        name, node = self.known(scope, "str"), self.known(scope, "node")
        what = self.pick(
            constant=20, name=30 * bool(name), property=30 * bool(node), id=20 * bool(node), function=15 * (depth > 0)
        )
        if what == "name" and name:
            return name
        if what == "property" and node:
            return ("prop", node, "s")
        if what == "id" and node:
            return ("fn", "id", [node])
        if what == "function":
            return self.part(scope, depth - 1)
        return ("lit", self.rng.choice(["", "a", "ab", "b", "é", "c", " aéb ", "abab"]))

    def part(self, scope: Scope, depth: int) -> Tree:
        """A text made from another one."""
        text = self.string(scope, depth)
        which = self.rng.choice(["substring", "left", "right", "replace", "ltrim", "rtrim", "reverse"])
        if which == "replace":
            return ("fn", which, [text, self.string(scope, 0), self.string(scope, 0)])
        counts = {"substring": self.rng.choice([1, 2]), "left": 1, "right": 1}.get(which, 0)
        return ("fn", which, [text, *(("lit", self.rng.choice([0, 1, 2, 3, None])) for _ in range(counts))])

    def parts(self, scope: Scope) -> Tree:
        return ("fn", "split", [self.string(scope), ("lit", self.rng.choice(["", "a", "b", " ", "ab", None]))])

    def number(self, scope: Scope, depth: int = 1) -> Tree:
        """A number that can be a float."""
        node = self.known(scope, "node")
        if node and self.chance(0.5):
            return ("prop", node, "y")
        what = self.pick(float=20, power=8 * (depth > 0), function=6 * (depth > 0), integer=70)
        if what == "power":
            power: Tree = ("bin", "^", self.number(scope, depth - 1), ("lit", self.rng.randint(0, 3)))
            return self.rng.choice([
                power,
                ("bin", "^", power, ("lit", 2)),
                ("bin", self.rng.choice("+-*"), self.integer(scope, 0), power),
                ("bin", self.rng.choice("+-*"), power, self.integer(scope, 0)),
            ])  # fmt: skip
        if what == "function":
            return self.function(scope, depth - 1)
        return ("lit", self.rng.choice([0.5, 1.0, 1.5, 2.0])) if what == "float" else self.integer(scope, depth)

    def function(self, scope: Scope, depth: int) -> Tree:
        """A transcendental function to three digits: two libraries may differ in the last bit."""
        rng = self.rng
        small: Tree = ("bin", "%", self.integer(scope, depth), ("lit", 4))
        which = rng.choice(["exp", "sin", "cos", "tan", "atan", "atan2", "degrees", "radians", "haversin", "log",
                            "log10", "asin", "acos", "pi", "e"])  # fmt: skip
        arguments: list[Tree] = [small]
        if which in ("log", "log10"):
            arguments = [("bin", "+", small, ("lit", 4))]
        elif which in ("asin", "acos"):
            arguments = [("fn", "sign", [small])] if self.chance(0.7) else [("lit", rng.choice([0.5, -0.25]))]
        elif which == "atan2":
            arguments.append(self.integer(scope, 0))
        elif which in ("pi", "e"):
            arguments = []
        # The half keeps results that are whole numbers away from the border between two of them.
        scaled = ("bin", "+", ("bin", "*", ("fn", which, arguments), ("lit", 1000)), ("lit", 0.5))
        return ("fn", "floor", [scaled])

    def boolean(self, scope: Scope, depth: int = 2, *, where: bool = False) -> Tree:
        rng = self.rng
        node, nodes, edge = (self.known(scope, kind) for kind in ("node", "nodes", "edge"))
        inner = depth > 0
        what = self.pick(
            numbers=25, strings=5, text=4, label=5 * bool(node), type=3 * bool(edge), convert=2, nodes=4 * bool(node),
            null=2,
            connect=20 * inner, negate=5 * inner, member=8 * inner, node_in=2 * bool(inner and node and nodes),
            quantifier=5 * inner, joined=7 * bool(inner and node and self.subqueries),
            exists=5 * (inner and self.subqueries), guard=5 * inner,
        )  # fmt: skip
        operators = ["=", "<>", "<", "<=", ">", ">="]
        match what:
            case "strings":
                return ("cmp", self.string(scope), [(rng.choice(operators), self.string(scope))])
            case "text":
                operator = rng.choice(["STARTS WITH", "ENDS WITH", "CONTAINS"])
                return ("bin", operator, self.string(scope), self.string(scope))
            case "label":
                return ("label", node, rng.sample("ABC", 1 if self.chance(0.8) else 2))
            case "type":
                return ("label", edge, rng.choices("RS", k=1 if self.chance(0.8) else 2))
            case "convert":
                text: Tree = ("lit", rng.choice(["true", " False ", "TRUE", "no", "1"]))
                return ("fn", "toBoolean", [rng.choice([text, self.string(scope), self.integer(scope, depth - 1)])])
            case "nodes":
                return ("cmp", node, [(rng.choice(operators[:2]), self.known(scope, "node"))])
            case "null":
                return ("isnull", self.integer(scope, depth - 1), self.chance(0.5))
            case "connect":
                sides = [self.boolean(scope, depth - 1, where=where) for _ in range(2)]
                return ("bin", rng.choice(["AND", "AND", "OR", "XOR"]), *sides)
            case "guard":
                # Without the first condition, the second one would divide by zero.
                divisor = self.integer(scope, depth - 1)
                share = ("bin", rng.choice("/%"), ("lit", 6), divisor)
                condition = ("cmp", share, [(rng.choice(operators), ("lit", rng.randint(-1, 3)))])
                connective, relation = rng.choice([("AND", "<>"), ("OR", "=")])
                return ("bin", connective, ("cmp", divisor, [(relation, ("lit", 0))]), condition)
            case "negate":
                return ("not", self.boolean(scope, depth - 1, where=where))
            case "member":
                return ("bin", "IN", self.integer(scope, depth - 1), self.integers(scope, depth - 1))
            case "node_in":
                return ("bin", "IN", node, nodes)
            case "quantifier":
                local, within = self.local(scope)
                which = rng.choice(["all", "any", "none", "single"])
                return ("quantifier", which, local, self.integers(scope, depth - 1), self.boolean(within, depth - 1))
            case "joined":
                pattern = self.pattern(dict(scope), new=False)
                return ("pattern", pattern) if where else ("exists", [("match", False, [pattern], None)])
            case "exists":
                within = dict(scope)
                patterns = [self.pattern(within, steps=(1, 1, 2))]
                predicate = self.boolean(within, depth - 1, where=True) if self.chance(0.5) else None
                return ("exists", [("match", False, patterns, predicate), *self.returned(within)])
        others = [(rng.choice(operators), self.number(scope, depth - 1)) for _ in range(1 if self.chance(0.8) else 2)]
        return ("cmp", self.number(scope, depth - 1), others)

    # Patterns

    def pattern(
        self,
        scope: Scope,
        *,
        new: bool = True,
        steps: Sequence[int] = (0, 1, 1, 2, 2, 3),
        shortest: str | None = None,
    ) -> Pattern:
        """A pattern, whose new variables are added to the scope. Its properties can only use those before it."""
        rng = self.rng
        before = dict(scope)

        def properties(node: bool, often: bool = False) -> list[tuple[str, Tree]]:
            if not new and self.chance(0.15):
                # A pattern predicate cannot bind new names, but its subquery can.
                pattern = self.pattern(dict(before), steps=(1,))
                condition = ("exists", [("match", False, [pattern], None)])
                return [("x", ("case", [(condition, ("lit", rng.randint(0, 3)))], ("lit", 0)))]
            if not self.chance(0.8 if often else 0.3 if self.failing else 0.15):
                return []
            if self.failing and self.chance(0.8):
                divisor = ("lit", 0) if self.chance(0.5) else self.integer(before, 1)
                return [("x", ("bin", "/", ("lit", 1), divisor))]
            key = rng.choice("xsy") if node else "x"
            # In a MATCH avoid EXISTS, whose names could be those of a later part of the clause.
            return [
                (
                    key,
                    {
                        "x": lambda: self.integer(before, 1),
                        "s": lambda: self.string(before),
                        "y": lambda: self.number(before),
                    }[key](),
                )
            ]

        def node() -> dict[str, Any]:
            bound = self.known(scope, "node")
            what = self.pick(bound=45 * bool(bound), new=45 * new, anonymous=10)
            name = None
            if what == "bound" and bound:
                name = bound[1]
            elif what == "new":
                name = self.fresh(scope)
                scope[name] = "node"
            return {"name": name, "labels": rng.sample("AB", int(self.chance(0.2))), "properties": properties(True)}

        def relationship() -> dict[str, Any]:
            lengths = [(1, 2), (0, 1), (2, 2), (0, 2), (1, None), (2, 3), (0, 0)]
            if self.failing:
                lengths += [(2, 2), (2, 3), (3, 3)]
            if shortest:
                lengths = [(1, None), (1, None), (0, None), (1, 2), (0, 2), (1, 3), (0, 0)]
            variable = self.chance(0.9 if shortest else 0.4 if self.failing else 0.2)
            hops = rng.choice(lengths) if variable else None
            kind = "trail" if hops else "edge"
            # An edge of another type can make a graph large enough for a trail that fails at the edges before it.
            often = self.failing and hops is not None
            bound = self.known(scope, kind)
            what = self.pick(bound=10 * bool(bound and new), new=45 * new, anonymous=45)
            name = None
            if what == "bound" and bound:
                name = bound[1]
            elif what == "new":
                name = self.fresh(scope)
                scope[name] = kind
            return {
                "name": name,
                "types": rng.sample("RS", rng.choice([1, 1, 2])) if self.chance(0.7 if often else 0.3) else [],
                "properties": properties(False, often),
                "direction": rng.choice(["out", "out", "in", "both"]),
                "hops": hops,
            }

        first = node()
        length = rng.choice(steps if new else (1, 1, 2))
        others = [(relationship(), node()) for _ in range(length)]
        if shortest:
            first["shortest"] = shortest
        if new and self.paths and self.chance(0.6 if shortest else 0.12):
            first["path"] = self.fresh({*scope, *self.projected})
            scope[first["path"]] = "path"
        return (first, others)

    # Clauses

    def item(self, scope: Scope) -> tuple[Tree, str]:
        """An expression and the kind of its values."""
        node, path = self.known(scope, "node"), self.known(scope, "path")
        what = self.pick(
            along=15 * bool(path),
            name=50 * bool(scope),
            int=20,
            str=8,
            bool=7,
            ints=7,
            labels=4 * bool(node),
            pair=2 * bool(node),
            num=6,
            parts=3,
        )
        match what:
            case "name":
                name = self.rng.choice([*scope])
                return ("var", name), scope[name]
            case "along":
                which, kind = self.rng.choice([("nodes", "nodes"), ("relationships", "trail")])
                return ("fn", which, [path]), kind
            case "labels":
                return ("fn", "labels", [node]), "any"
            case "pair":
                return ("list", [node, ("lit", None)]), "any"
            case "parts":
                return self.parts(scope), "any"
        makers: dict[str, Any] = {
            "int": self.integer,
            "str": self.string,
            "bool": self.boolean,
            "ints": self.integers,
            "num": self.number,
        }
        return makers[what](scope), what

    def aggregate(self, scope: Scope) -> tuple[Tree, str]:
        node = self.known(scope, "node")
        only_distinct = self.chance(0.3)
        what = self.pick(
            rows=25, count=20, sum=15, extreme=15, nodes=15 * bool(node), collect=5, avg=5, spread=4, percentile=6
        )
        match what:
            case "rows":
                return ("agg", "count", None, False), "int"
            case "count":
                return ("agg", "count", self.item(scope)[0], only_distinct), "int"
            case "extreme":
                e, kind = (self.integer(scope), "int") if self.chance(0.7) else (self.item(scope)[0], "any")
                return ("agg", self.rng.choice(["min", "max"]), e, only_distinct), kind
            case "nodes":
                return ("agg", "collect", node, only_distinct), "nodes"
            case "collect":
                return ("agg", "collect", self.integer(scope), only_distinct), "ints"
            case "avg":
                return ("agg", "avg", self.number(scope), only_distinct), "num"
            case "spread":
                return ("agg", self.rng.choice(["stDev", "stDevP"]), self.number(scope), only_distinct), "num"
            case "percentile":
                which = self.rng.choice(["percentileDisc", "percentileCont"])
                place = ("lit", self.rng.choice([0, 0.25, 0.3, 0.5, 0.9, 1, 1.0, None]))
                return ("agg", which, self.number(scope), only_distinct, place), "num"
        return ("agg", "sum", self.integer(scope), only_distinct), "int"

    def grouped_pair(self, scope: Scope, names: list[str]) -> list[tuple[Tree, str]]:
        """A grouping key used again under a binder that may hide one of its variables."""
        rng = self.rng
        a, b = rng.sample(names, 2)

        def number(name: str) -> Tree:
            var = ("var", name)
            return ("prop", var, "x") if scope[name] in ("node", "edge") else var

        key = ("bin", rng.choice("+-*"), number(a), number(b))
        body: Tree = key if self.chance(0.5) else ("bin", "+", key, ("lit", 1))
        local = rng.choice([a, b, self.fresh(scope)])
        source = ("list", [("lit", None if scope.get(local) in ("node", "edge") else rng.randint(0, 3))])
        count = ("agg", "count", None, False)
        result: Tree
        if self.chance(0.5):
            mapped = ("comprehension", local, source, None, body)
            result = ("bin", "+", ("fn", "head", [mapped]), count)
        else:
            test = ("quantifier", rng.choice(["all", "any"]), local, source, ("isnull", body, False))
            result = ("case", [(test, count)], ("lit", 0))
        return [(key, "int"), (result, "int")]

    def over_item(self, item: Tree, alias: str, *, predicate: bool) -> Tree:
        """Read an item by its expression in the list and, where still visible, in the body."""
        names = sorted(reads(item))
        local = self.rng.choice([alias, *names, self.fresh([alias, *names])])
        source = ("list", [item, ("lit", self.rng.randint(0, 3))])
        body = ("var", local) if local == alias or local in names else item
        test = ("cmp", ("var", local), [("=", body)])
        if predicate:
            return ("quantifier", self.rng.choice(["any", "all", "none", "single"]), local, source, test)
        return ("comprehension", local, source, test, body)

    def projection(self, scope: Scope, *, last: bool, width: int | None) -> tuple[dict[str, Any], Scope]:
        """A projection and what is in scope after it."""
        rng = self.rng
        star = [*scope] if width is None and scope and self.chance(0.08) else []
        after: Scope = {name: scope[name] for name in star}
        items: list[tuple[Tree, str]] = []
        grouped = self.chance(0.35)
        size = width or rng.randint(1, 3)
        numeric = [name for name, kind in scope.items() if kind in ("int", "node", "edge")]
        pair = []
        if grouped and not star and size == 2 and len(numeric) >= 2 and self.chance(0.4):
            pair = self.grouped_pair(scope, numeric)
        for i in range(size):
            if pair:
                e, kind = pair[i]
            elif grouped and (i == 0 or self.chance(0.5)):
                e, kind = self.aggregate(scope)
                if kind == "int" and self.chance(0.2):
                    e = ("bin", "+", e, ("lit", 1))
            else:
                e, kind = self.item(scope)
            if width:
                name = f"column{i}"
            elif e[0] == "var" and e[1] not in after and self.chance(0.6):
                name = e[1]
            else:
                name = self.fresh(after)
            items.append((e, name))
            after[name] = kind
        only_distinct = self.chance(0.25)
        # After grouping or DISTINCT only the columns are left.
        visible = after if grouped or only_distinct else {**scope, **after}
        hidden = {name for e, name in items if e != ("var", name)}
        if grouped or only_distinct:
            self.projected = {e[1] for e, _ in items if e[0] == "var"}
        order = []
        for _ in range(rng.randint(1, 2) if self.chance(0.5) else 0):
            what = self.pick(column=60, special=20, other=20)
            if what == "special" and grouped:
                e = self.aggregate(scope)[0]
            elif what == "special" and only_distinct and not hidden & reads(choice := rng.choice(items)[0]):
                e = choice
            else:
                e = ("var", rng.choice([*after])) if what == "column" else self.item(visible)[0]
            order.append((e, self.chance(0.4)))
        projection = {
            "distinct": only_distinct,
            "star": star,
            "items": items,
            "order": order,
            "skip": rng.randint(0, 2) if self.chance(0.15) else None,
            "limit": rng.randint(0, 4) if not self.exhaustive and self.chance(0.2) else None,
            "where": self.boolean(visible, 1, where=True) if not last and self.chance(0.3) else None,
        }
        if grouped or only_distinct:
            reusable = [(e, name) for e, name in items if e[0] in ("var", "prop") and not hidden & reads(e)]
            if reusable and self.chance(0.5):
                item, alias = rng.choice(reusable)
                if not last and self.chance(0.5):
                    projection["where"] = self.over_item(item, alias, predicate=True)
                else:
                    order.append((self.over_item(item, alias, predicate=self.chance(0.35)), self.chance(0.4)))
        self.projected = set()
        return projection, after

    def returned(self, scope: Scope) -> list[Tree]:
        """At times a ``RETURN`` at the end of a subquery, with ``DISTINCT``, aggregates and a page."""
        if not self.chance(0.4):
            return []
        projected = self.projected
        self.projected = set()
        projection, _ = self.projection(dict(scope), last=True, width=None)
        self.projected = projected
        # The engine refuses the others before it knows whether anything asks the subquery.
        return [("return", projection)] if grouped_well(columns(projection)) else []

    def query(self, width: int | None = None) -> list[Tree]:
        """A query; with a ``width``, one with so many columns ``column0``, ... for a union."""
        rng = self.rng
        scope: Scope = {}
        clauses: list[Tree] = []
        for i in range(rng.randint(1, 2 if self.failing else 4)):
            what = self.pick(match=85 if i == 0 else 50, unwind=5 if i == 0 else 15, project=10 if i == 0 else 35)
            if what == "match":
                optional = self.chance(0.3 if i else 0.1)
                patterns = [
                    self.pattern(scope, steps=(1,), shortest=rng.choice(["shortestPath", "allShortestPaths"]))
                    if not self.exhaustive and self.paths and self.chance(0.1)
                    else self.pattern(scope)
                    for _ in range(1 if self.chance(0.75) else 2)
                ]
                # (Where a condition is checked says from which nodes trails are looked for, and how many count.)
                plain = not self.exhaustive or not any(r["hops"] for _, steps in patterns for r, _ in steps)
                condition = self.boolean(scope, where=True) if plain and self.chance(0.5) else None
                clauses.append(("match", optional, patterns, condition))
            elif what == "unwind":
                items = self.known(scope, "nodes", "trail", "ints") if self.chance(0.7) else None
                kind = {"nodes": "node", "trail": "edge", "ints": "int"}[scope[items[1]]] if items else "int"
                name = self.fresh(scope)
                clauses.append(("unwind", items or self.integers(scope), name))
                scope[name] = kind
            else:
                projection, scope = self.projection(scope, last=False, width=None)
                clauses.append(("with", projection))
        clauses.append(("return", self.projection(scope, last=True, width=width)[0]))
        return clauses


# --- texts ---------------------------------------------------------------------------------------


def write_value(value: Any) -> str:
    if value is None or isinstance(value, bool):
        return {None: "null", True: "true", False: "false"}[value]
    if isinstance(value, str):
        return f"'{value}'"
    return f"({value})" if value < 0 else str(value)


def write_expression(e: Tree) -> str:
    text = write_expression
    match e:
        case ("lit", value):
            return write_value(value)
        case ("var", name):
            return str(name)
        case ("prop", operand, key):
            return f"{text(operand)}.{key}"
        case ("cmp", first, others):
            return f"({text(first)}{''.join(f' {operator} {text(x)}' for operator, x in others)})"
        case ("bin", operator, a, b):
            # A power needs no parentheses beside another operator of arithmetic, nor on the left of a power.
            sides = [text(x) for x in (a, b)]
            if a[:2] == ("bin", "^") and operator in "^*/%+-":
                sides[0] = sides[0][1:-1]
            if b[:2] == ("bin", "^") and operator in "*/%+-":
                sides[1] = sides[1][1:-1]
            return f"({sides[0]} {operator} {sides[1]})"
        case ("not" | "neg" as operator, operand):
            return f"({'NOT ' if operator == 'not' else '-'}{text(operand)})"
        case ("isnull", operand, negated):
            return f"({text(operand)} IS {'NOT ' if negated else ''}NULL)"
        case ("label", operand, labels):
            return f"({text(operand)}:{':'.join(labels)})"
        case ("list", operands):
            return f"[{', '.join(map(text, operands))}]"
        case ("index", operand, position):
            return f"{text(operand)}[{text(position)}]"
        case ("slice", operand, low, high):
            return f"{text(operand)}[{'' if low is None else text(low)}..{'' if high is None else text(high)}]"
        case ("case", branches, otherwise):
            parts = "".join(f"WHEN {text(condition)} THEN {text(result)} " for condition, result in branches)
            return f"(CASE {parts}{'' if otherwise is None else f'ELSE {text(otherwise)} '}END)"
        case ("fn", name, operands):
            return f"{name}({', '.join(map(text, operands))})"
        case ("agg", name, operand, only_distinct, *second):
            arguments = ", ".join(["*" if operand is None else text(operand), *map(text, second)])
            return f"{name}({'DISTINCT ' if only_distinct else ''}{arguments})"
        case ("comprehension", name, operand, where, result):
            condition = "" if where is None else f" WHERE {text(where)}"
            return f"[{name} IN {text(operand)}{condition}{'' if result is None else f' | {text(result)}'}]"
        case ("quantifier", which, name, operand, where):
            return f"{which}({name} IN {text(operand)} WHERE {text(where)})"
        case ("exists", clauses):
            return f"EXISTS {{ {write_query(clauses)} }}"
        case ("count", clauses):
            return f"COUNT {{ {write_query(clauses)} }}"
        case ("pattern", pattern):
            return write_pattern(pattern)
        case ("gather", pattern, where, result):
            condition = "" if where is None else f" WHERE {text(where)}"
            return f"[{write_pattern(pattern)}{condition} | {text(result)}]"
    raise AssertionError(e)


def write_pattern(pattern: Pattern) -> str:
    def properties(part: dict[str, Any]) -> str:
        pairs = ", ".join(f"{key}: {write_expression(e)}" for key, e in part["properties"])
        return f" {{{pairs}}}" if pairs else ""

    def node(part: dict[str, Any]) -> str:
        return f"({part['name'] or ''}{''.join(f':{label}' for label in part['labels'])}{properties(part)})"

    def hops(low: int, high: int | None) -> str:
        if low == high or high is None:
            return f"*{low}" if low == high else "*0.." if low == 0 else "*"
        return f"*{low if low != 1 else ''}..{high}"

    first, steps = pattern
    out = node(first)
    for part, end in steps:
        inner = f"{part['name'] or ''}{':' if part['types'] else ''}{'|'.join(part['types'])}"
        inner += (hops(*part["hops"]) if part["hops"] else "") + properties(part)
        body = f"-[{inner}]-" if inner else "--"
        out += {"out": f"{body}>", "in": f"<{body}", "both": body}[part["direction"]] + node(end)
    if shortest := first.get("shortest"):
        out = f"{shortest}({out})"
    return f"{path} = {out}" if (path := first.get("path")) else out


def write_projection(projection: dict[str, Any]) -> str:
    items = ["*"] * bool(projection["star"]) + [f"{write_expression(e)} AS {name}" for e, name in projection["items"]]
    text = ("DISTINCT " if projection["distinct"] else "") + ", ".join(items)
    if projection["order"]:
        keys = (f"{write_expression(e)}{' DESC' if descending else ''}" for e, descending in projection["order"])
        text += f" ORDER BY {', '.join(keys)}"
    for key in ("skip", "limit"):
        if projection[key] is not None:
            text += f" {key.upper()} {projection[key]}"
    return text + ("" if projection["where"] is None else f" WHERE {write_expression(projection['where'])}")


def write_query(clauses: list[Tree]) -> str:
    out = []
    for what, *rest in clauses:
        if what == "match":
            optional, patterns, condition = rest
            where = "" if condition is None else f" WHERE {write_expression(condition)}"
            out.append(f"{'OPTIONAL ' if optional else ''}MATCH {', '.join(map(write_pattern, patterns))}{where}")
        elif what == "unwind":
            out.append(f"UNWIND {write_expression(rest[0])} AS {rest[1]}")
        else:
            out.append(f"{what.upper()} {write_projection(rest[0])}")
    return " ".join(out)
