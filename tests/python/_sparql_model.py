"""SPARQL as the Recommendation defines it, for tests with random queries (not a test module).

:class:`Model` evaluates a query as sections 17 and 18 of SPARQL 1.1 read: with lists of solutions and nested loops,
without an index, a plan or a shortcut. :class:`Generator` makes random datasets and queries, and :func:`write_query`
gives their text. What the Recommendation leaves open is decided as in docs/sparql.md: the order of terms that ``<``
does not compare, and that a string with a language differs from every literal of an unknown value.

A term is the string that a snapshot has for it: ``http://ex/a``, ``_:b`` or ``"1"^^<http://...#integer>``. A query is a
tree of tuples, each with the name of its operator first:

- expressions: ``var name``, ``const term``, ``and``/``or`` with their operands, ``not e``, ``cmp op a b``,
  ``arith op a b``, ``neg e``, ``in``/``notin e [e]``, ``bound name``, ``if e e e``, ``coalesce [e]``,
  ``exists``/``notexists group``, ``call function [e]``, and ``aggregate function distinct e``, where ``e`` is ``None``
  for ``COUNT(*)``;
- paths: ``iri term``, ``inverse p``, ``sequence p p``, ``alternative p p``, ``not [iri or inverse]``, and ``?``, ``*``
  and ``+`` with a path;
- a group is a list of ``triples [(s, p, o)]``, ``path s p o``, ``optional group``, ``minus group``, ``union [group]``,
  ``group group``, ``graph term group``, ``values names rows``, ``bind e name``, ``filter e`` and ``select query``.
"""

from __future__ import annotations

import functools
import math
import random
import re
from collections.abc import Iterable, Sequence
from decimal import Context, Decimal
from fractions import Fraction
from typing import Any, NamedTuple, TypeAlias

XSD = "http://www.w3.org/2001/XMLSchema#"
STRING, INTEGER, DECIMAL, DOUBLE, BOOLEAN, DATE = (
    XSD + name for name in ("string", "integer", "decimal", "double", "boolean", "date")
)
LANG_STRING = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"

Tree: TypeAlias = tuple[Any, ...]
Group: TypeAlias = list[Tree]
Solution: TypeAlias = dict[str, str]
Triple: TypeAlias = tuple[str, str, str]
Dataset: TypeAlias = dict[str | None, set[Triple]]


class ExpressionError(Exception):
    """An error in an expression, which is a value of its own in section 17.2."""


class TooMuch(Exception):
    """Without an index and a plan this query would take too long."""


# --- terms ---------------------------------------------------------------------------------------


class Literal(NamedTuple):
    text: str
    datatype: str
    language: str | None


@functools.cache
def literal(term: str) -> Literal | None:
    """The parts of a literal, or ``None`` for an IRI and a blank node."""
    m = re.fullmatch(r'"((?:[^"\\]|\\.)*)"(?:@([A-Za-z0-9-]+)|\^\^<([^>]*)>)?', term, re.DOTALL)
    if m is None:
        return None
    text = re.sub(r"\\(.)", lambda e: {"n": "\n", "t": "\t", "r": "\r"}.get(e[1], e[1]), m[1])
    return Literal(text, LANG_STRING if m[2] else m[3] or STRING, m[2])


def make(text: str, datatype: str = STRING, language: str | None = None) -> str:
    for character, escape in ("\\", "\\\\"), ('"', '\\"'), ("\n", "\\n"), ("\t", "\\t"), ("\r", "\\r"):
        text = text.replace(character, escape)
    if language:
        return f'"{text}"@{language}'
    return f'"{text}"' if datatype == STRING else f'"{text}"^^<{datatype}>'


def boolean(value: bool) -> str:
    return make("true" if value else "false", BOOLEAN)


def count(n: int) -> str:
    return make(str(n), INTEGER)


class Number(NamedTuple):
    rank: int
    """0 for an integer, 1 for a decimal and 2 for a double: a result has the larger one of its operands."""
    value: Fraction | float


@functools.cache
def number(term: str) -> Number | None:
    """The value of a number, ``None`` for every other term and for a text that does not fit its datatype."""
    parts = literal(term)
    if parts is None:
        return None
    text, datatype, _ = parts
    if datatype == INTEGER and re.fullmatch(r"[+-]?\d+", text):
        return Number(0, Fraction(text))
    if datatype == DECIMAL and re.fullmatch(r"[+-]?(\d+(\.\d*)?|\.\d+)", text):
        return Number(1, Fraction(text))
    if datatype == DOUBLE and re.fullmatch(r"[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?|-?INF|NaN", text):
        return Number(2, float(text.replace("INF", "inf")))
    return None


def write(n: Number) -> str:
    """A calculated number in its canonical form."""
    if n.rank == 0:
        return count(int(n.value))
    if n.rank == 1:
        value = Fraction(n.value)
        # Exact, or 28 digits if the quotient has no end.
        digits = Context(prec=28).divide(Decimal(value.numerator), Decimal(value.denominator))
        text = format(digits.normalize(Context(prec=28)), "f")
        return make(text if "." in text else text + ".0", DECIMAL)
    x = float(n.value)
    if not math.isfinite(x):
        return make("NaN" if x != x else "INF" if x > 0 else "-INF", DOUBLE)
    sign = "-" if math.copysign(1, x) < 0 else ""
    if x == 0:
        return make(sign + "0.0E0", DOUBLE)
    _, shortest, exponent = Decimal(repr(abs(x))).normalize().as_tuple()
    assert isinstance(exponent, int)
    head, *tail = map(str, shortest)
    return make(f"{sign}{head}.{''.join(tail) or '0'}E{exponent + len(tail)}", DOUBLE)


def promoted(a: Number, b: Number) -> tuple[int, Any, Any]:
    rank = max(a.rank, b.rank)
    return (rank, float(a.value), float(b.value)) if rank == 2 else (rank, a.value, b.value)


def truth(term: str) -> bool:
    """The effective boolean value (17.2.2)."""
    parts = literal(term)
    if parts is None:
        raise ExpressionError
    if parts.datatype == BOOLEAN:
        return parts.text in ("true", "1")
    if parts.datatype in (STRING, LANG_STRING):
        return parts.text != ""
    if parts.datatype in (INTEGER, DECIMAL, DOUBLE):
        n = number(term)
        return n is not None and n.value == n.value and n.value != 0
    raise ExpressionError


def kind(term: str) -> str:
    """The space of values to which a literal belongs."""
    parts = literal(term)
    assert parts is not None
    if number(term):
        return "number"
    if parts.language:
        return "language"
    if parts.datatype == STRING:
        return "string"
    if parts.datatype == BOOLEAN and parts.text in ("true", "false", "1", "0"):
        return "boolean"
    if parts.datatype == DATE and re.fullmatch(r"\d{4}-\d\d-\d\d", parts.text):
        return "date"
    return "unknown"


def is_nan(term: str) -> bool:
    n = number(term)
    return n is not None and n.value != n.value


def equal(a: str, b: str) -> bool:
    if a == b:
        return not is_nan(a)
    if literal(a) is None or literal(b) is None:
        return False
    x, y = number(a), number(b)
    if x and y:
        _, p, q = promoted(x, y)
        return bool(p == q)
    kinds = {kind(a), kind(b)}
    if "unknown" in kinds and "language" not in kinds:
        raise ExpressionError
    return kinds == {"boolean"} and truth(a) == truth(b)


def less(a: str, b: str) -> bool:
    s, t = literal(a), literal(b)
    if s is None or t is None:
        raise ExpressionError
    x, y = number(a), number(b)
    if x and y:
        _, p, q = promoted(x, y)
        return bool(p < q)
    if kind(a) != kind(b) or kind(a) not in ("string", "boolean", "date"):
        raise ExpressionError
    return truth(a) < truth(b) if kind(a) == "boolean" else s.text < t.text


def compare(operator: str, a: str, b: str) -> bool:
    if operator in ("=", "!="):
        return equal(a, b) == (operator == "=")
    if operator in (">", "<="):
        a, b = b, a
    before = less(a, b)
    return before if operator in ("<", ">") else not before and not is_nan(a) and not is_nan(b)


def position(term: str) -> tuple[Any, ...]:
    """The place of a term in the order of ``ORDER BY``, ``MIN`` and ``MAX``. Equal values have the same one."""
    parts = literal(term)
    if parts is None:
        return (1 if term.startswith("_:") else 2, term)
    n = number(term)
    if n:
        return (3, True) if is_nan(term) else (3, False, n.value)
    of = kind(term)
    if of == "boolean":
        return (4, truth(term))
    rank = {"date": 5, "string": 6, "language": 7, "unknown": 8}[of]
    return (rank, parts.datatype, parts.text) if of == "unknown" else (rank, parts.text, parts.language or "")


# --- evaluation ----------------------------------------------------------------------------------


def compatible(a: Solution, b: Solution) -> bool:
    return all(b.get(name, term) == term for name, term in a.items())


def has_aggregate(e: Any) -> bool:
    return isinstance(e, tuple) and (e[0] == "aggregate" or any(map(has_aggregate, e)))


def translate(group: Group) -> Tree:
    """Section 18.2.2: a group as an operator of the algebra."""
    result: Tree = ("table", (), [()])
    filters = []
    triples: list[Tree] = []
    for name, *rest in [*group, ("end",)]:
        if name == "filter":
            filters.append(rest[0])
        elif name == "triples":
            triples += rest[0]
        else:
            if triples:
                result, triples = ("join", result, ("triples", triples)), []
            if name == "optional":
                inner = translate(rest[0])
                conditions, inner = (inner[1], inner[2]) if inner[0] == "filter" else ([], inner)
                result = ("left join", result, inner, conditions)
            elif name == "minus":
                result = ("minus", result, translate(rest[0]))
            elif name == "bind":
                result = ("extend", result, *rest)
            elif name == "union":
                result = ("join", result, ("union", [translate(branch) for branch in rest[0]]))
            elif name == "group":
                result = ("join", result, translate(rest[0]))
            elif name == "graph":
                result = ("join", result, ("graph", rest[0], translate(rest[1])))
            elif name == "values":
                result = ("join", result, ("table", *rest))
            elif name in ("path", "select"):
                result = ("join", result, (name, *rest))
    return ("filter", filters, result) if filters else result


def substitute(tree: Any, solution: Solution) -> Any:
    """Section 18.6: a pattern with the values of a solution in place of its variables."""
    if isinstance(tree, dict):
        # The names of the columns stay; there is no value for them outside.
        return {k: v if k == "items" else substitute(v, solution) for k, v in tree.items()} | {
            "items": [(name, substitute(e, solution)) for name, e in tree["items"]]
        }
    if isinstance(tree, list):
        return [substitute(part, solution) for part in tree]
    if not isinstance(tree, tuple):
        return tree
    if tree and tree[0] == "var":
        return ("const", solution[tree[1]]) if tree[1] in solution else tree
    if tree and tree[0] == "bound" and tree[1] in solution:
        return ("const", boolean(True))
    return tuple(substitute(part, solution) for part in tree)


class Model:
    """Answers queries on one dataset."""

    def __init__(self, data: Dataset, *, steps: int = 200_000) -> None:
        self.graphs = {name: sorted(triples) for name, triples in data.items() if triples}
        self.steps = steps

    def step(self, n: int = 1) -> None:
        self.steps -= n
        if self.steps < 0:
            raise TooMuch

    # Expressions (section 17)

    def evaluate(self, e: Tree, solution: Solution, graph: str | None, rows: list[Solution] | None = None) -> str:
        """The value of an expression; that of an aggregate over the ``rows`` of a group."""

        def value(part: Tree) -> str:
            return self.evaluate(part, solution, graph, rows)

        match e:
            case ("var", name):
                if name not in solution:
                    raise ExpressionError
                return solution[name]
            case ("const", term):
                return str(term)
            case ("and" | "or" as operator, *operands):
                # Three values: an operand that decides it does so also beside an error.
                decisive = operator == "or"
                failed = False
                for operand in operands:
                    try:
                        if truth(value(operand)) == decisive:
                            return boolean(decisive)
                    except ExpressionError:
                        failed = True
                if failed:
                    raise ExpressionError
                return boolean(not decisive)
            case ("not", operand):
                return boolean(not truth(value(operand)))
            case ("cmp", operator, a, b):
                return boolean(compare(operator, value(a), value(b)))
            case ("in" | "notin" as operator, member, terms):
                # `?x = a || ?x = b`
                found = self.evaluate(
                    ("or", ("const", boolean(False)), *(("cmp", "=", member, t) for t in terms)), solution, graph, rows
                )
                value(member)
                return boolean(truth(found) == (operator == "in"))
            case ("arith", operator, a, b):
                return arithmetic(operator, value(a), value(b))
            case ("neg", operand):
                n = number(value(operand))
                if n is None:
                    raise ExpressionError
                return write(Number(n.rank, -n.value))
            case ("bound", name):
                return boolean(name in solution)
            case ("if", condition, yes, no):
                return value(yes if truth(value(condition)) else no)
            case ("coalesce", operands):
                for operand in operands:
                    try:
                        return value(operand)
                    except ExpressionError:
                        pass
                raise ExpressionError
            case ("exists" | "notexists" as operator, group):
                found_any = bool(self.group(substitute(group, solution), graph))
                return boolean(found_any == (operator == "exists"))
            case ("call", function, arguments):
                return call(function, [value(a) for a in arguments])
            case ("aggregate", function, distinct, operand):
                assert rows is not None
                return self.aggregate(function, distinct, operand, rows, graph)
        raise AssertionError(e)

    def holds(self, e: Tree, solution: Solution, graph: str | None, rows: list[Solution] | None = None) -> bool:
        try:
            return truth(self.evaluate(e, solution, graph, rows))
        except ExpressionError:
            return False

    def optional_value(
        self, e: Tree, solution: Solution, graph: str | None, rows: list[Solution] | None = None
    ) -> str | None:
        try:
            return self.evaluate(e, solution, graph, rows)
        except ExpressionError:
            return None

    def aggregate(
        self, function: str, distinct: bool, operand: Tree | None, rows: list[Solution], graph: str | None
    ) -> str:
        """Section 18.5.1: an error is one of the values."""
        if operand is None:
            return count(len({tuple(sorted(row.items())) for row in rows}) if distinct else len(rows))
        values = [self.optional_value(operand, row, graph) for row in rows]
        if distinct:
            values = list(dict.fromkeys(values))
        terms = [v for v in values if v is not None]
        if function == "COUNT":
            return count(len(terms))
        if function == "AVG" and not terms:
            return count(0)
        if function == "MAX" and terms:
            return max(terms, key=position)
        if len(terms) < len(values):
            raise ExpressionError
        if function == "SUM" or function == "AVG":
            total = functools.reduce(lambda a, b: arithmetic("+", a, b), terms, count(0))
            return total if function == "SUM" else arithmetic("/", total, count(len(terms)))
        if not terms:
            raise ExpressionError
        return min(terms, key=position)

    # Patterns (section 18)

    def group(self, group: Group, graph: str | None = None) -> list[Solution]:
        return self.pattern(translate(group), graph)

    def pattern(self, p: Tree, graph: str | None) -> list[Solution]:
        match p:
            case ("table", names, rows):
                return [{n: t for n, t in zip(names, row, strict=True) if t is not None} for row in rows]
            case ("triples", triples):
                # The blank nodes of a query are variables that nobody can ask for.
                found: list[Solution] = [{}]
                for triple in triples:
                    found = [
                        extended
                        for s in found
                        for fact in self.graphs.get(graph, [])
                        if (extended := self.fits(triple, fact, s)) is not None
                    ]
                return [{n: t for n, t in s.items() if not n.startswith("_:")} for s in found]
            case ("path", s, path, o):
                start, end = (t[1] if t[0] == "const" else None for t in (s, o))
                pairs = self.path(path, start, end, graph)
                found = [x for pair in pairs if (x := self.fits((s, o), pair, {})) is not None]
                return [{n: t for n, t in s.items() if not n.startswith("_:")} for s in found]
            case ("join", left, right):
                return self.join(self.pattern(left, graph), self.pattern(right, graph))
            case ("left join", left, right, conditions):
                out = []
                others = self.pattern(right, graph)
                for s in self.pattern(left, graph):
                    joined = [x for x in self.join([s], others) if all(self.holds(c, x, graph) for c in conditions)]
                    out += joined or [s]
                return out
            case ("minus", left, right):
                others = self.pattern(right, graph)
                kept = self.pattern(left, graph)
                self.step(len(kept) * len(others))
                return [s for s in kept if not any(s.keys() & o.keys() and compatible(s, o) for o in others)]
            case ("union", branches):
                return [s for branch in branches for s in self.pattern(branch, graph)]
            case ("filter", conditions, inner):
                return [s for s in self.pattern(inner, graph) if all(self.holds(c, s, graph) for c in conditions)]
            case ("extend", inner, e, name):
                solutions = self.pattern(inner, graph)
                values = [self.optional_value(e, s, graph) for s in solutions]
                return [s if v is None else {**s, name: v} for s, v in zip(solutions, values, strict=True)]
            case ("graph", ("const", name), inner):
                return self.pattern(inner, name) if name in self.graphs else []
            case ("graph", ("var", variable), inner):
                return [
                    s
                    for name in self.graphs
                    if name is not None
                    for s in self.join(self.pattern(inner, name), [{variable: name}])
                ]
            case ("select", query):
                return self.select(query, graph)
        raise AssertionError(p)

    def join(self, left: list[Solution], right: list[Solution]) -> list[Solution]:
        self.step(len(left) * len(right))
        return [{**a, **b} for a in left for b in right if compatible(a, b)]

    def fits(self, pattern: Sequence[Tree], terms: Sequence[str], solution: Solution) -> Solution | None:
        """The solution with what the variables of a pattern stand for, if the terms fit it."""
        self.step()
        new = dict(solution)
        for (what, x), term in zip(pattern, terms, strict=True):
            if (x if what == "const" else new.setdefault(x, term)) != term:
                return None
        return new

    def path(self, p: Tree, s: str | None, o: str | None, graph: str | None) -> list[tuple[str, str]]:
        """Section 18.4: the pairs of ends, with repetitions, between ``s`` and ``o`` where they are given."""
        facts = self.graphs.get(graph, [])
        self.step(len(facts) + 1)

        def between(pairs: Iterable[tuple[str, str]]) -> list[tuple[str, str]]:
            return [(x, y) for x, y in pairs if s in (None, x) and o in (None, y)]

        match p:
            case ("iri", predicate):
                return between((x, y) for x, q, y in facts if q == predicate)
            case ("inverse", inner):
                return [(x, y) for y, x in self.path(inner, o, s, graph)]
            case ("sequence", first, second):
                left, right = self.path(first, s, None, graph), self.path(second, None, o, graph)
                self.step(len(left) * len(right))
                return [(x, z) for x, y in left for m, z in right if m == y]
            case ("alternative", first, second):
                return self.path(first, s, o, graph) + self.path(second, s, o, graph)
            case ("not", parts):
                forward = {x[1] for x in parts if x[0] == "iri"}
                backward = {x[1][1] for x in parts if x[0] == "inverse"}
                pairs = {(x, y) for x, q, y in facts if q not in forward} if forward else set()
                back = {(y, x) for x, q, y in facts if q not in backward} if backward else set()
                return between([*pairs, *back])
            case ("?" | "*" | "+" as repetition, inner):
                if s is None and o is not None:
                    return [(x, y) for y, x in self.path((repetition, ("inverse", inner)), o, None, graph)]
                starts = [s] if s is not None else sorted({x for f in facts for x in (f[0], f[2])})
                out = []
                for start in starts:
                    reached = {start} if repetition != "+" else set()
                    new = {start}
                    while new:
                        new = {y for x in new for _, y in self.path(inner, x, None, graph)} - reached
                        reached |= new
                        if repetition == "?":
                            break
                    out += [(start, end) for end in reached]
                return between(out)
        raise AssertionError(p)

    # Queries

    def select(self, query: dict[str, Any], graph: str | None = None) -> list[Solution]:
        solutions = self.group(query["where"], graph)
        keys = query.get("group")
        grouped: list[tuple[Solution, list[Solution] | None]]
        if keys is not None or any(has_aggregate(e) for _, e in query["items"]):
            groups: dict[tuple[str | None, ...], list[Solution]] = {} if keys else {(): []}
            for s in solutions:
                groups.setdefault(tuple(self.optional_value(e, s, graph) for e, _ in keys or ()), []).append(s)
            grouped = [
                ({n: t for (_, n), t in zip(keys or (), key, strict=True) if t is not None}, rows)
                for key, rows in groups.items()
            ]
        else:
            grouped = [(dict(s), None) for s in solutions]
        rows = []
        for solution, members in grouped:
            if all(self.holds(e, solution, graph, members) for e in query.get("having", ())):
                for name, e in query["items"]:
                    value = None if e is None else self.optional_value(e, solution, graph, members)
                    if value is not None:
                        solution[name] = value
                rows.append(solution)
        for e, descending in reversed(query.get("order", ())):
            rows.sort(key=lambda s, e=e: self.key(e, s, graph), reverse=descending)  # type: ignore[misc]
        out = [{name: s[name] for name, _ in query["items"] if name in s} for s in rows]
        if query.get("distinct"):
            out = [dict(row) for row in dict.fromkeys(tuple(row.items()) for row in out)]
        first, limit = query.get("offset", 0), query.get("limit")
        return out[first:] if limit is None else out[first : first + limit]

    def key(self, e: Tree, solution: Solution, graph: str | None) -> tuple[Any, ...]:
        value = self.optional_value(e, solution, graph)
        return (0,) if value is None else position(value)


def arithmetic(operator: str, a: str, b: str) -> str:
    x, y = number(a), number(b)
    if x is None or y is None:
        raise ExpressionError
    rank, p, q = promoted(x, y)
    if operator == "/":
        if q == 0 and rank < 2:
            raise ExpressionError
        if q == 0:
            return write(Number(2, math.nan if p == 0 or p != p else math.copysign(math.inf, p) * math.copysign(1, q)))
        return write(Number(max(rank, 1), p / q))
    return write(Number(rank, {"+": p + q, "-": p - q, "*": p * q}[operator]))


def call(function: str, arguments: list[str]) -> str:
    """The functions of section 17.4 that the generator uses."""
    term = arguments[0]
    parts = literal(term)
    if function == "sameTerm":
        return boolean(term == arguments[1])
    if function == "isBLANK":
        return boolean(term.startswith("_:"))
    if function == "isIRI":
        return boolean(parts is None and not term.startswith("_:"))
    if function == "isLITERAL":
        return boolean(parts is not None)
    if function == "isNUMERIC":
        return boolean(number(term) is not None)
    if function == "STR":
        if term.startswith("_:"):
            raise ExpressionError
        return make(parts.text if parts else term)
    if parts is None:
        raise ExpressionError
    if function == "LANG":
        return make(parts.language or "")
    if function == "DATATYPE":
        return parts.datatype
    strings = [p for p in map(literal, arguments) if p is not None and p.datatype in (STRING, LANG_STRING)]
    if len(strings) < len(arguments):
        raise ExpressionError
    if function == "STRLEN":
        return count(len(parts.text))
    if function == "UCASE":
        return make(parts.text.upper(), language=parts.language)
    assert function == "CONCAT"
    languages = {p.language for p in strings}
    return make("".join(p.text for p in strings), language=languages.pop() if len(languages) == 1 else None)


# --- random datasets and queries -----------------------------------------------------------------

EX = "http://ex/"
NODES = [EX + name for name in "abcdef"]
PREDICATES = [EX + name for name in "pqr"]
GRAPHS = [EX + "g1", EX + "g2", "_:graph"]
# Several spellings of one value, values of several types with one text, and texts that do not fit their datatype.
LITERALS = [
    *(make(text, INTEGER) for text in ("0", "1", "01", "2", "abc")),
    *(make(text, DECIMAL) for text in ("1.0", "-3.5")),
    *(make(text, DOUBLE) for text in ("1.0E0", "NaN")),
    *(make(text) for text in ("", "1", "x", "X")),
    *(make(text, language="en") for text in ("x", "ab")),
    *(make(text, BOOLEAN) for text in ("true", "false")),
    *(make(text, DATE) for text in ("2020-01-01", "2021-01-01")),
    *(make(text, EX + "datatype") for text in ("y", "z")),
]
FUNCTIONS = ["STR", "LANG", "DATATYPE", "isIRI", "isBLANK", "isLITERAL", "isNUMERIC", "STRLEN", "UCASE"]


class Generator:
    """Datasets and queries over the same few terms, so that many queries have solutions."""

    def __init__(self, rng: random.Random) -> None:
        self.rng = rng
        self.depth = rng.choice([4, 5, 5, 6, 6, 7])
        self.nodes = rng.sample(NODES, rng.randint(2, 6))
        self.predicates = rng.sample(PREDICATES, rng.randint(1, 3))
        self.literals = rng.sample(LITERALS, rng.randint(2, 7))
        self.variables = [f"v{i}" for i in range(rng.randint(3, 6))]
        self.blanks = 0
        self.within_exists = 0

    def pick(self, **weights: float) -> str:
        return self.rng.choices(list(weights), list(weights.values()))[0]

    def chance(self, probability: float) -> bool:
        return self.rng.random() < probability

    def dataset(self) -> Dataset:
        rng = self.rng
        names = [None, *rng.sample(GRAPHS, rng.randint(1, 3))]
        objects = [*self.nodes, *self.nodes, "_:n0", "_:n1", *self.literals]
        return {
            name: {
                (rng.choice([*self.nodes, "_:n0"]), rng.choice(self.predicates), rng.choice(objects))
                for _ in range(rng.choice([1, 3, 5, 8]))
            }
            for name in names
        }

    # Expressions

    def variable(self, scope: Iterable[str]) -> Tree:
        known = sorted(scope)
        return ("var", self.rng.choice(known if known and self.chance(0.9) else self.variables))

    def constant(self) -> Tree:
        return ("const", self.rng.choice([*self.literals, *self.literals, *self.nodes]))

    def expression(self, scope: set[str], level: int = 0) -> Tree:
        def part() -> Tree:
            return self.expression(scope, level + 1)

        rng = self.rng
        what = self.pick(variable=22, constant=13)
        if level < 3:
            what = self.pick(
                variable=22, constant=13, compare=15, connect=7, negate=5, bound=6, calculate=8, choose=4, coalesce=4,
                member=4, exists=5 if self.depth > 0 else 0, call=7,
            )  # fmt: skip
        match what:
            case "variable":
                return self.variable(scope)
            case "constant":
                return self.constant()
            case "compare":
                return ("cmp", rng.choice(["=", "=", "!=", "<", ">", "<=", ">="]), part(), part())
            case "connect":
                return (rng.choice(["and", "or"]), *(part() for _ in range(rng.choice([2, 2, 3]))))
            case "negate":
                return ("not", part())
            case "bound":
                return ("bound", self.variable(scope)[1])
            case "calculate":
                return ("neg", part()) if self.chance(0.2) else ("arith", rng.choice("+-*/"), part(), part())
            case "choose":
                return ("if", part(), part(), part())
            case "coalesce":
                return ("coalesce", [part() for _ in range(rng.randint(1, 3))])
            case "member":
                terms = [part() if self.chance(0.4) else self.constant() for _ in range(rng.randint(0, 4))]
                return (rng.choice(["in", "notin"]), part(), terms)
            case "exists":
                return self.exists()
        function = rng.choice([*FUNCTIONS, "sameTerm", "CONCAT"])
        return ("call", function, [part() for _ in range(2 if function in ("sameTerm", "CONCAT") else 1)])

    def exists(self) -> Tree:
        self.within_exists += 1
        group = self.group()
        self.within_exists -= 1
        return (self.rng.choice(["exists", "notexists"]), group)

    def condition(self, scope: set[str]) -> Tree:
        what = self.pick(exists=30 if self.depth > 0 else 0, compare=45, any=25)
        if what == "exists":
            return self.exists()
        if what == "any":
            return self.expression(scope)
        other = self.variable(scope) if self.chance(0.4) else self.constant()
        return ("cmp", self.rng.choice(["=", "=", "!=", "<", ">="]), self.variable(scope), other)

    # Patterns

    def term(self, others: Sequence[str], *, blank: bool = True) -> Tree:
        what = self.pick(variable=70, blank=6 if blank else 0, constant=24)
        if what == "variable":
            return ("var", self.rng.choice(self.variables))
        if what == "blank":
            self.blanks += 1
            return ("var", f"_:b{self.blanks}")
        return ("const", self.rng.choice(others))

    def triple(self) -> Tree:
        predicate = self.predicate() if self.chance(0.3) else ("const", self.rng.choice(self.predicates))
        return (self.term(self.nodes), predicate, self.term([*self.nodes, *self.nodes, *self.literals]))

    def predicate(self) -> Tree:
        return self.term(self.predicates, blank=False)

    def path(self, level: int = 0) -> Tree:
        def part() -> Tree:
            return self.path(level + 1)

        rng = self.rng
        what = (
            self.pick(iri=30, inverse=10, sequence=15, alternative=13, negated=10, repeated=22) if level < 3 else "iri"
        )
        if what == "inverse":
            return ("inverse", part())
        if what in ("sequence", "alternative"):
            return (what, part(), part())
        if what == "repeated":
            return (rng.choice("?*+"), part())
        if what == "negated":
            iris = [("iri", p) for p in rng.sample(self.predicates, rng.randint(1, len(self.predicates)))]
            return ("not", [p if self.chance(0.6) else ("inverse", p) for p in iris])
        return ("iri", rng.choice(self.predicates))

    def group(self) -> Group:
        """The elements of a group. A pattern of triples comes first in most of them, so that there is a solution."""
        rng = self.rng
        self.depth -= 1
        nested = self.depth > 0
        group: Group = []
        for i in range(rng.choice([1, 1, 2, 2, 3, 4]) if nested else 1):
            what = self.pick(
                triples=40, path=5, values=5, bind=7, filter=9, optional=10 * nested, union=6 * nested,
                minus=6 * nested, group=5 * nested, graph=3 * nested, select=4 * nested,
            )  # fmt: skip
            if i == 0 and self.chance(0.5):
                what = "triples"
            element = self.element(what, in_scope(group))
            if element is not None:
                group.append(element)
        self.depth += 1
        return group

    def element(self, what: str, scope: set[str]) -> Tree | None:
        rng = self.rng
        # EXISTS puts values in place of variables, so what assigns to one takes a name of its own there.
        assigned = [f"w{i}" for i in range(4)] if self.within_exists else self.variables
        match what:
            case "triples":
                return ("triples", [self.triple() for _ in range(rng.choice([1, 1, 2]))])
            case "path":
                return ("path", self.term(self.nodes), self.path(), self.term([*self.nodes, *self.literals]))
            case "values":
                names = rng.sample(assigned, rng.randint(1, 2))
                if len(names) == 1 and self.chance(0.25):
                    return ("values", names, [[make("x")], [make(rng.choice(["", "1"]))]])
                terms = [*self.nodes, *self.literals]
                rows = [
                    [None if self.chance(0.2) else rng.choice(terms) for _ in names] for _ in range(rng.randint(0, 3))
                ]
                return ("values", names, rows)
            case "optional" | "minus" | "group":
                return (what, self.group())
            case "union":
                return ("union", [self.group() for _ in range(rng.choice([1, 2, 2, 3]))])
            case "graph":
                name = ("const", rng.choice([*GRAPHS[:2], EX + "none"])) if self.chance(0.4) else self.variable(())
                return ("graph", name, self.group())
            case "select":
                return ("select", self.query(within=True))
            case "bind":
                free = [name for name in assigned if name not in scope]
                return ("bind", self.expression(scope), rng.choice(free)) if free else None
        return ("filter", self.condition(scope | set(self.variables) if self.chance(0.2) else scope))

    # Queries

    def query(self, *, within: bool = False) -> dict[str, Any]:
        rng = self.rng
        where = self.group()
        known = sorted(in_scope(where))
        query: dict[str, Any] = {"where": where, "items": []}
        free = [name for name in (f"e{i}" for i in range(10)) if name not in known]
        rng.shuffle(free)
        if self.chance(0.25):
            keys = [(("var", name), name) for name in rng.sample(known, min(len(known), rng.choice([0, 1, 1, 2])))]
            if self.chance(0.2):
                keys.append((self.expression(set(known)), free.pop()))
            if keys:
                query["group"] = keys
                if self.chance(0.2):
                    enough = ("cmp", rng.choice("<>="), ("aggregate", "COUNT", False, None), ("const", count(1)))
                    query["having"] = [enough]
            query["items"] = [(name, None) for _, name in keys]
            for _ in range(rng.randint(0 if keys else 1, 2)):
                query["items"].append((free.pop(), self.aggregate(set(known), compared=within)))
        else:
            chosen = rng.sample(known or self.variables, rng.randint(1, len(known or self.variables)))
            query["items"] = [(name, None) for name in chosen]
            if self.chance(0.3):
                query["items"].append((free.pop(), self.expression(set(known))))
        query["distinct"] = self.chance(0.2)
        if self.chance(0.5 if within else 0.15):
            names = [name for name, _ in query["items"]]
            rng.shuffle(names)
            query["order"] = [(("var", name), self.chance(0.3)) for name in names]
            if self.chance(0.7):
                # Which rows come first has to be decided by them alone: equal numbers may look different.
                looks = [("call", function, [("var", name)]) for name in names for function in ("STR", "DATATYPE")]
                query["order"] += [(look, False) for look in looks]
                query["limit"] = rng.randint(0, 4)
                query["offset"] = rng.choice([0, 0, 1, 2, 3])
        return query

    def aggregate(self, scope: set[str], *, compared: bool) -> Tree:
        rng = self.rng
        function = rng.choice(["COUNT", "COUNT", "SUM", "AVG", "MIN", "MAX"])
        everything = function == "COUNT" and self.chance(0.4)
        aggregate = ("aggregate", function, self.chance(0.3), None if everything else self.expression(scope, 2))
        # Of equal numbers, MIN and MAX give the first one, so nothing else may depend on how it looks.
        if self.chance(0.2) or (compared and function in ("MIN", "MAX")):
            return ("cmp", rng.choice("<="), aggregate, ("const", count(1)))
        return aggregate


def in_scope(group: Group) -> set[str]:
    """The variables that a group can bind (section 18.2.1)."""
    names: set[str] = set()
    for what, *rest in group:
        if what == "triples":
            names |= {x for triple in rest[0] for kind_, x in triple if kind_ == "var"}
        elif what == "path":
            names |= {x for kind_, x in (rest[0], rest[2]) if kind_ == "var"}
        elif what in ("optional", "group"):
            names |= in_scope(rest[0])
        elif what == "union":
            names = names.union(*map(in_scope, rest[0]))
        elif what == "graph":
            names |= in_scope(rest[1]) | ({rest[0][1]} if rest[0][0] == "var" else set())
        elif what == "values":
            names |= set(rest[0])
        elif what == "bind":
            names.add(rest[1])
        elif what == "select":
            names |= {name for name, _ in rest[0]["items"]}
    return {name for name in names if not name.startswith("_:")}


# --- texts ---------------------------------------------------------------------------------------


def write_term(term: str) -> str:
    return term if term.startswith(("_:", '"')) else f"<{term}>"


def write_variable(name: str) -> str:
    return name if name.startswith("_:") else f"?{name}"


def write_dataset(data: Dataset) -> str:
    """N-Quads."""
    return "".join(
        " ".join(map(write_term, [*triple, *([name] if name is not None else [])])) + " .\n"
        for name, triples in data.items()
        for triple in sorted(triples)
    )


def write_expression(e: Tree) -> str:
    def join(parts: Iterable[Tree], between: str = ", ") -> str:
        return between.join(map(write_expression, parts))

    match e:
        case ("var", name):
            return write_variable(name)
        case ("const", term):
            return write_term(term)
        case ("and" | "or" as operator, *operands):
            return f"({join(operands, ' && ' if operator == 'and' else ' || ')})"
        case ("not" | "neg" as operator, operand):
            return f"({'!' if operator == 'not' else '-'} {write_expression(operand)})"
        case ("cmp" | "arith", operator, a, b):
            return f"({write_expression(a)} {operator} {write_expression(b)})"
        case ("in" | "notin" as operator, member, terms):
            return f"({write_expression(member)} {'IN' if operator == 'in' else 'NOT IN'} ({join(terms)}))"
        case ("bound", name):
            return f"BOUND(?{name})"
        case ("if", *operands):
            return f"IF({join(operands)})"
        case ("coalesce", operands):
            return f"COALESCE({join(operands)})"
        case ("exists" | "notexists" as operator, group):
            return ("EXISTS " if operator == "exists" else "NOT EXISTS ") + write_group(group)
        case ("call", function, operands):
            return f"{function}({join(operands)})"
        case ("aggregate", function, distinct, operand):
            inner = "*" if operand is None else write_expression(operand)
            return f"{function}({'DISTINCT ' if distinct else ''}{inner})"
    raise AssertionError(e)


def write_path(p: Tree) -> str:
    match p:
        case ("iri", iri):
            return write_term(iri)
        case ("inverse", inner):
            return f"^({write_path(inner)})" if inner[0] != "iri" else f"^{write_path(inner)}"
        case ("sequence" | "alternative" as operator, first, second):
            return f"({write_path(first)}{'/' if operator == 'sequence' else '|'}{write_path(second)})"
        case ("not", parts):
            return f"!({'|'.join(map(write_path, parts))})"
    return f"({write_path(p[1])}){p[0]}"


def write_group(group: Group) -> str:
    def terms(pattern: Iterable[Tree]) -> str:
        return " ".join(map(write_expression, pattern))

    def write_element(what: str, *rest: Any) -> str:
        match what:
            case "triples":
                return " ".join(f"{terms(triple)} ." for triple in rest[0])
            case "path":
                return f"{write_expression(rest[0])} {write_path(rest[1])} {write_expression(rest[2])} ."
            case "optional" | "minus":
                return f"{what.upper()} {write_group(rest[0])}"
            case "group":
                return write_group(rest[0])
            case "union":
                return " UNION ".join(map(write_group, rest[0]))
            case "graph":
                return f"GRAPH {write_expression(rest[0])} {write_group(rest[1])}"
            case "values":
                rows = (" ".join("UNDEF" if t is None else write_term(t) for t in row) for row in rest[1])
                names = " ".join(map(write_variable, rest[0]))
                if len(rest[0]) == 1 and len(rest[1]) == 2 and rest[1][0] == [make("x")]:
                    first, second = rows
                    return f'VALUES {names} {{ ""{first}""{second} }}'
                return f"VALUES ({names}) {{ {' '.join(f'({row})' for row in rows)} }}"
            case "bind":
                return f"BIND({write_expression(rest[0])} AS ?{rest[1]})"
            case "filter":
                return f"FILTER({write_expression(rest[0])})"
        return f"{{ {write_query(rest[0])} }}"

    return "{ " + " ".join(write_element(*element) for element in group) + " }"


def write_query(query: dict[str, Any]) -> str:
    def named(name: str, e: Tree | None) -> str:
        return f"?{name}" if e is None or e == ("var", name) else f"({write_expression(e)} AS ?{name})"

    parts = ["SELECT DISTINCT" if query.get("distinct") else "SELECT"]
    parts += [named(name, e) for name, e in query["items"]]
    parts.append(write_group(query["where"]))
    if query.get("group"):
        parts += ["GROUP BY", *(named(name, e) for e, name in query["group"])]
    if query.get("having"):
        parts += ["HAVING", *map(write_expression, query["having"])]
    if query.get("order"):
        parts += ["ORDER BY", *(f"{'DESC' if down else 'ASC'}({write_expression(e)})" for e, down in query["order"])]
    if query.get("limit") is not None:
        parts.append(f"LIMIT {query['limit']}")
    if query.get("offset"):
        parts.append(f"OFFSET {query['offset']}")
    return " ".join(parts)
