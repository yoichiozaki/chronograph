"""Type aliases for attribute values (see :meth:`chronograph.Graph.set_node_attr`), and the
counters of the indexes that Python classes wrap. They exist at run time, unlike the types of the
stubs, so that ``typing.get_type_hints`` resolves the annotations that use them."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Literal, TypeAlias, TypedDict

__all__ = ["AttrInput", "AttrValue", "DatalogStats", "StandingStats"]

#: An attribute value as chronograph returns it. ``None`` occurs only inside lists and dicts:
#: an attribute that is not set is absent, never ``None``.
AttrValue: TypeAlias = bool | int | float | str | list["AttrValue | None"] | dict[str, "AttrValue | None"]

#: An attribute value chronograph accepts: sequences (``list``, ``tuple``, ...; not bytes) are
#: stored as lists and mappings with ``str`` keys as dicts.
AttrInput: TypeAlias = bool | int | float | str | Sequence["AttrInput | None"] | Mapping[str, "AttrInput | None"]


class DatalogStats(TypedDict):
    """The counters of :attr:`chronograph.Datalog.stats` and :attr:`chronograph.ontology.Reasoner.stats`."""

    mode: Literal["build", "incremental", "rebuild"]
    reason: str | None
    version_steps: int
    changed_facts: int
    inserted_facts: int
    deleted_facts: int
    overdeleted_facts: int
    rederived_facts: int
    derivations: int
    iterations: int
    work: int
    copied_blocks: int


class StandingStats(TypedDict):
    """The counters of :attr:`chronograph.StandingQuery.stats`."""

    mode: Literal["build", "incremental", "rebuild"]
    reason: str | None
    version_steps: int
    changed_nodes: int
    changed_edges: int
    seeds: int
    delta_rows: int
    added_rows: int
    removed_rows: int
    affected_groups: int
    work: int
    copied_blocks: int
