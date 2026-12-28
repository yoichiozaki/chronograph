"""Where the functions of a Rust source have their bodies.

This reads the tokens and no grammar: comments, strings, characters and lifetimes, words and brackets. That is enough
to find the braces that belong to `fn name(...) { ... }`, whatever stands in the texts and comments between them."""

from __future__ import annotations

import re
from collections.abc import Iterator
from dataclasses import dataclass

TOKEN = re.compile(
    r"""
    (?P<line>//[^\n]*)
  | (?P<block>/\*)
  | (?P<raw>\b[bc]?r(?P<hashes>\#*)")
  | (?P<string>(?:\b[bc])?")
  | (?P<char>(?:\bb)?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[^xu])|[^\\'\n])')
  | (?P<lifetime>'\w+)
  | (?P<word>[^\W\d]\w*)
  | (?P<mark>[{}()\[\];])
    """,
    re.VERBOSE | re.DOTALL,
)
STRING_END = re.compile(r'(?:[^"\\]|\\.)*"', re.DOTALL)
BLOCK = re.compile(r"/\*|\*/")
# What can stand between `const` and `fn`.
MODIFIERS = {"const", "async", "unsafe", "safe", "extern"}


@dataclass(frozen=True, order=True)
class Body:
    """The body of a function: from its opening brace to behind the closing one. The compiler may evaluate the body of
    a `const fn`."""

    start: int
    end: int
    const: bool


def tokens(text: str) -> Iterator[tuple[str, int, int]]:
    """The words and brackets of a source with their places, without those in comments and texts."""
    at = 0
    while found := TOKEN.search(text, at):
        at = found.end()
        if found["block"]:
            depth = 1
            while depth:
                edge = BLOCK.search(text, at)
                if edge is None:
                    raise ValueError("a comment without an end")
                depth += 1 if edge[0] == "/*" else -1
                at = edge.end()
        elif found["raw"]:
            at = text.index('"' + found["hashes"], at) + 1 + len(found["hashes"])
        elif found["string"]:
            end = STRING_END.match(text, at)
            if end is None:
                raise ValueError("a string without an end")
            at = end.end()
        elif found["word"] or found["mark"]:
            yield found[0], found.start(), at


def function_bodies(text: str) -> list[Body]:
    """The bodies of the functions that are in no other function, in their order."""
    bodies = []
    # For every open bracket whether it opens the body of a function, and whether that is a `const fn`.
    stack: list[tuple[str, int, bool | None]] = []
    # The function whose body comes next, unless it has none: whether it is a `const fn`, and the depth it stands at.
    header: tuple[bool, int] | None = None
    before: list[str] = []
    for token, start, end in tokens(text):
        if token in ("(", "["):
            stack.append((token, start, None))
        elif token == "{":
            opens = header is not None and header[1] == len(stack)
            stack.append((token, start, header[0] if header and opens else None))
            if opens:
                header = None
        elif token in (")", "]", "}"):
            opening, begin, const = stack.pop()
            if opening + token not in ("()", "[]", "{}"):
                raise ValueError(f"{opening} at {begin} is closed by {token} at {start}")
            if const is not None and not any(outer[2] is not None for outer in stack):
                bodies.append(Body(begin, end, const))
        elif token == ";":
            if header is not None and header[1] == len(stack):
                header = None  # declared in a trait, without a body
        elif before[-1:] == ["fn"]:  # its name; the type of a pointer to a function has none
            header = ("const" in before, len(stack))
        before = [*before, token] if token in MODIFIERS or token == "fn" else []
    if stack:
        raise ValueError(f"{stack[-1][0]} at {stack[-1][1]} is not closed")
    return bodies
