"""Type aliases for attribute values (see :meth:`chronograph.Graph.set_node_attr`)."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import TypeAlias

__all__ = ["AttrInput", "AttrValue"]

#: An attribute value as chronograph returns it. ``None`` occurs only inside lists and dicts:
#: an attribute that is not set is absent, never ``None``.
AttrValue: TypeAlias = bool | int | float | str | list["AttrValue | None"] | dict[str, "AttrValue | None"]

#: An attribute value chronograph accepts: sequences (``list``, ``tuple``, ...; not bytes) are
#: stored as lists and mappings with ``str`` keys as dicts.
AttrInput: TypeAlias = bool | int | float | str | Sequence["AttrInput | None"] | Mapping[str, "AttrInput | None"]
