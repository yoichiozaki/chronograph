"""The Python API reference of the documentation site: every public name with its signature, types,
defaults and description, read from the sources without importing or building the package.

Signatures come from the stubs of the native module (``python/chronograph/_native.pyi``, which
stubtest compares with the compiled module) and from the Python modules, descriptions from
docstrings and from the doc comments of the Rust functions and methods that PyO3 exposes. Used by
``scripts/build_site.py``; ``python scripts/api_reference.py`` lists what has no description.
"""

from __future__ import annotations

import ast
import functools
import html
import re
import sys
from collections.abc import Iterable, Iterator
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = ROOT / "python" / "chronograph"
BINDINGS = ROOT / "crates" / "chronograph-python" / "src"
MODULES = ("chronograph", "algorithms", "generators", "rdf", "sparql", "shacl", "ontology", "typing")
"""The modules with a page, by the last part of their name."""


@dataclass
class Entry:
    """A public name: ``signatures`` has one item per overload, without the ``def``."""

    name: str
    kind: str
    signatures: list[str]
    doc: str
    members: list[Entry] = field(default_factory=list)


@dataclass
class Module:
    name: str
    doc: str
    entries: list[Entry]
    aliases: dict[str, str]


# --- the doc comments of the bindings ---------------------------------------------------------------


def _items(text: str) -> Iterator[tuple[str | None, str, str, str, str]]:
    """``(owner, kind, name, attributes, doc)`` of the functions and structs of a file, where the
    owner is the type of the ``#[pymethods]`` block around a method, or ``$index`` for a shared method."""
    doc: list[str] = []
    attributes = ""
    depth = 0
    owner: str | None = None
    lines = iter(text.splitlines())
    for line in lines:
        stripped = line.strip()
        if depth:
            attributes += " " + stripped
            depth += stripped.count("[") - stripped.count("]")
        elif stripped.startswith("///"):
            doc.append(stripped[3:].removeprefix(" "))
        elif stripped.startswith("#["):
            attributes += " " + stripped
            depth = stripped.count("[") - stripped.count("]")
        elif stripped.startswith("//") and doc:
            continue
        else:
            if m := re.match(r"impl (\w+) \{$", line):
                owner = m[1] if "pymethods" in attributes else None
            elif stripped == "impl $index {":
                owner = "$index"
            elif stripped.endswith("incremental::index_methods! {"):
                # The first argument names the class. Each invocation documents its own
                # with_policy and at; the macro supplies the common getters.
                owner = next(lines).partition(",")[0].strip()
                yield None, "index", owner, "", ""
            elif line == "}":
                owner = None
            elif owner and stripped in ("with_policy;", "at;"):
                yield owner, "fn", stripped[:-1], attributes, "\n".join(doc).strip()
            elif m := re.match(r"(?:pub(?:\([a-z]+\))? )?(fn|struct) (\w+)", stripped):
                yield owner, m[1], m[2], attributes, "\n".join(doc).strip()
            elif doc and (m := re.fullmatch(r"(\w+)(?:\(.*\)|,)?", stripped)):
                # The argument of a macro that defines one function per use.
                yield None, "fn", m[1], "#[pyfunction]", "\n".join(doc).strip()
            doc, attributes = [], ""


def rust_docs() -> dict[str, str]:
    """Descriptions by Python name: ``function``, ``Class`` and ``Class.method``."""
    out: dict[str, str] = {}
    shared: dict[str, str] = {}
    indexes: set[str] = set()
    for file in sorted(BINDINGS.rglob("*.rs")):
        classes: dict[str, str] = {}
        text = file.read_text(encoding="utf-8")
        items = list(_items(text))
        # A function may be registered under another name than its own.
        registered = {f: name for name, f in re.findall(r'\.add\(\s*"(\w+)",\s*wrap_pyfunction!\((\w+)', text)}
        for _, kind, name, attributes, doc in items:
            if kind == "struct" and "pyclass" in attributes:
                renamed = re.search(r'name = "(\w+)"', attributes)
                classes[name] = renamed[1] if renamed else name
                out[classes[name]] = doc
        for owner, kind, name, attributes, doc in items:
            if kind != "fn" or not doc:
                continue
            renamed = re.search(r'name = "(\w+)"', attributes)
            shown = registered.get(name) or (renamed[1] if renamed else name)
            if owner == "$index":
                shared[shown] = doc
            elif owner is not None:
                out[f"{classes.get(owner, owner.removeprefix('Py'))}.{shown}"] = doc
            elif "pyfunction" in attributes:
                out[shown] = doc
        indexes.update(classes[name] for _, kind, name, _, _ in items if kind == "index")
    for index in indexes:
        out.update((f"{index}.{name}", doc) for name, doc in shared.items())
    return out


# --- the stubs and the Python modules ---------------------------------------------------------------


@functools.cache
def _tree(file: Path) -> ast.Module:
    return ast.parse(file.read_text(encoding="utf-8"))


@functools.cache
def _classes(file: Path) -> dict[str, tuple[ast.ClassDef, Path]]:
    """The classes of the package that the code of a file can name, each with the file that defines it."""
    out: dict[str, tuple[ast.ClassDef, Path]] = {}
    for node in _tree(file).body:
        if isinstance(node, ast.ClassDef):
            out[node.name] = node, file
        elif isinstance(node, ast.ImportFrom) and node.module and node.module.startswith("chronograph."):
            module = PACKAGE / node.module.removeprefix("chronograph.")
            for source in filter(Path.exists, (module.with_suffix(".py"), module.with_suffix(".pyi"))):
                defined = {n.name: n for n in _tree(source).body if isinstance(n, ast.ClassDef)}
                out.update((a.asname or a.name, (defined[a.name], source)) for a in node.names if a.name in defined)
    return out


def _bases(node: ast.ClassDef, file: Path) -> list[tuple[str, tuple[ast.ClassDef, Path] | None]]:
    """The bases of a class by name, with their definitions if they belong to the package. A private one is a detail:
    its own bases take its place."""
    out: list[tuple[str, tuple[ast.ClassDef, Path] | None]] = []
    for name in map(ast.unparse, node.bases):
        found = _classes(file).get(name)
        out += _bases(*found) if found and name.startswith("_") else [(name, found)]
    return out


def _is_exception(node: ast.ClassDef, file: Path) -> bool:
    return any(
        name.endswith(("Error", "Exception")) or (found is not None and _is_exception(*found))
        for name, found in _bases(node, file)
    )


def _has_fields(node: ast.ClassDef) -> bool:
    """Whether the fields of a class are the parameters of its constructor: a dataclass or a named tuple."""
    made = [d.func if isinstance(d, ast.Call) else d for d in node.decorator_list]
    return any(ast.unparse(x).rpartition(".")[2] in ("dataclass", "NamedTuple") for x in [*made, *node.bases])


def _fields(node: ast.ClassDef, file: Path) -> dict[str, str]:
    """The parameters for the fields of a class by name: those of its bases first, as they are for the constructor."""
    out: dict[str, str] = {}
    for _, found in reversed(_bases(node, file)):
        out |= _fields(*found) if found else {}
    for item in node.body if _has_fields(node) else ():
        if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name):
            default = f" = {ast.unparse(item.value)}" if item.value is not None else ""
            if default.startswith(" = field("):  # it says other things about the field than a default
                default = ""
            out[item.target.id] = f"{item.target.id}: {ast.unparse(item.annotation)}{default}"
    return out


def _call(name: str, parts: list[str], returns: str = "") -> str:
    """A signature, with one line for each parameter if it is long."""
    line = f"{name}({', '.join(parts)}){returns}"
    if len(line) <= 96:
        return line
    return f"{name}(\n" + "".join(f"    {p},\n" for p in parts) + f"){returns}"


def _signature(node: ast.FunctionDef | ast.AsyncFunctionDef, *, method: bool) -> str:
    args = node.args
    if method and not any(isinstance(d, ast.Name) and d.id == "staticmethod" for d in node.decorator_list):
        args = ast.arguments(
            posonlyargs=args.posonlyargs[1:] if args.posonlyargs else [],
            args=args.args if args.posonlyargs else args.args[1:],
            vararg=args.vararg,
            kwonlyargs=args.kwonlyargs,
            kw_defaults=args.kw_defaults,
            kwarg=args.kwarg,
            defaults=args.defaults,
        )
    return _call(node.name, _parameters(args), f" -> {ast.unparse(node.returns)}" if node.returns is not None else "")


def _parameters(args: ast.arguments) -> list[str]:
    def one(a: ast.arg, default: ast.expr | None) -> str:
        text = a.arg + (f": {ast.unparse(a.annotation)}" if a.annotation is not None else "")
        if default is None:
            return text
        return text + (" = " if a.annotation is not None else "=") + ast.unparse(default)

    positional = [*args.posonlyargs, *args.args]
    defaults: list[ast.expr | None] = [None] * (len(positional) - len(args.defaults)) + list(args.defaults)
    out = [one(a, d) for a, d in zip(positional, defaults, strict=True)]
    if args.posonlyargs:
        out.insert(len(args.posonlyargs), "/")
    if args.vararg is not None:
        out.append("*" + one(args.vararg, None))
    elif args.kwonlyargs:
        out.append("*")
    out += [one(a, d) for a, d in zip(args.kwonlyargs, args.kw_defaults, strict=True)]
    if args.kwarg is not None:
        out.append("**" + one(args.kwarg, None))
    return out


def _is_property(node: ast.FunctionDef) -> bool:
    names = {
        d.id if isinstance(d, ast.Name) else d.attr
        for d in node.decorator_list
        if isinstance(d, ast.Name | ast.Attribute)
    }
    return bool(names & {"property", "cached_property"})


# What a method with a special name lets one write; the others go without saying.
_OPERATORS = {
    "__len__": "len(x)",
    "__contains__": "key in x",
    "__iter__": "for ... in x",
    "__getitem__": "x[key]",
    "__enter__": "with x as ...",
}


def _class(node: ast.ClassDef, file: Path, docs: dict[str, str]) -> Entry:
    doc = docs.get(node.name) or ast.get_docstring(node) or ""
    bases = [name for name, _ in _bases(node, file)]
    if any(b.endswith("TypedDict") for b in bases):
        kind = "dict"
    elif _is_exception(node, file):
        kind = "exception"
    else:
        kind = "class"
    entry = Entry(node.name, kind, [], doc)
    if kind == "exception":
        entry.signatures = [f"{node.name}({', '.join(bases)})"]
    elif _has_fields(node):
        entry.signatures = [_call(node.name, list(_fields(node, file).values()))]
    else:
        entry.signatures = [node.name]
    # What a private base adds has no place of its own.
    private = [b for b in map(ast.unparse, node.bases) if b.startswith("_") and b in _classes(file)]
    inherited = {m.name: m for b in private for m in _class(*_classes(file)[b], docs).members}
    members: dict[str, Entry] = {}
    for item in node.body:
        if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name):
            name = item.target.id
            if not name.startswith("_"):
                members[name] = Entry(name, "attribute", [f"{name}: {ast.unparse(item.annotation)}"], "")
        if not isinstance(item, ast.FunctionDef):
            continue
        name = item.name
        if name in ("__init__", "__new__"):
            # A constructor that wants a `Never` is there for type checkers, and one that wants a private object for
            # the package: nobody else can call them.
            if any(
                a.annotation is not None and re.match(r"Never$|_[A-Z]", ast.unparse(a.annotation))
                for a in item.args.posonlyargs + item.args.args
            ):
                continue
            call = _signature(item, method=True).replace(name, node.name, 1)
            entry.signatures = [re.sub(r" -> (None|Self)$", "", call)]
            continue
        if name.startswith("_") and name not in _OPERATORS:
            continue
        described = ast.get_docstring(item) or docs.get(f"{node.name}.{name}", "")
        if _is_property(item):
            returns = ast.unparse(item.returns) if item.returns is not None else "Any"
            members[name] = Entry(name, "property", [f"{name}: {returns}"], described)
            continue
        signature = _signature(item, method=True)
        if name in members:
            members[name].signatures.append(signature)
        else:
            shown = _OPERATORS.get(name)
            members[name] = Entry(name, "method", [shown or signature], described)
    entry.members = list((inherited | members).values())
    return entry


def _definitions(file: Path, docs: dict[str, str]) -> dict[str, Entry]:
    tree = _tree(file)
    out: dict[str, Entry] = {}
    for i, node in enumerate(tree.body):
        if isinstance(node, ast.FunctionDef):
            signature = _signature(node, method=False)
            if node.name in out and not node.decorator_list:
                # The function behind the overloads before it, which describes them.
                out[node.name].doc = ast.get_docstring(node) or ""
            elif node.name in out:
                out[node.name].signatures.append(signature)
            else:
                out[node.name] = Entry(
                    node.name, "function", [signature], ast.get_docstring(node) or docs.get(node.name, "")
                )
        elif isinstance(node, ast.ClassDef):
            out[node.name] = _class(node, file, docs)
        elif isinstance(node, ast.AnnAssign | ast.Assign):
            target = node.target if isinstance(node, ast.AnnAssign) else node.targets[0]
            if not isinstance(target, ast.Name):
                continue
            after = tree.body[i + 1] if i + 1 < len(tree.body) else None
            doc = ""
            if (
                isinstance(after, ast.Expr)
                and isinstance(after.value, ast.Constant)
                and isinstance(after.value.value, str)
            ):
                doc = after.value.value
            if isinstance(node, ast.AnnAssign) and ast.unparse(node.annotation).endswith("TypeAlias"):
                value = node.value
                text = str(value.value) if isinstance(value, ast.Constant) else ast.unparse(value) if value else ""
                out[target.id] = Entry(target.id, "type", [f"{target.id} = {text}"], doc)
            else:
                text = f": {ast.unparse(node.annotation)}" if isinstance(node, ast.AnnAssign) else ""
                out[target.id] = Entry(target.id, "constant", [target.id + text], doc)
    return out


def _exports(file: Path) -> tuple[str, dict[str, str]]:
    """The docstring of a module, and the names of its ``__all__`` with the ones they were imported by."""
    tree = _tree(file)
    imported: dict[str, str] = {}
    for node in tree.body:
        if isinstance(node, ast.ImportFrom):
            imported.update((a.asname, a.name) for a in node.names if a.asname)
        elif isinstance(node, ast.Assign) and ast.unparse(node.targets[0]) == "__all__":
            return ast.get_docstring(tree) or "", {n: imported.get(n, n) for n in ast.literal_eval(node.value)}
    raise ValueError(f"{file.name} has no __all__")


def collect() -> list[Module]:
    docs = rust_docs()
    private = {
        name: entry
        for file in (
            "_native.pyi",
            "_types.py",
            "_errors.py",
            "_analytics.py",
            "_arrow.py",
            "_csr.py",
            "_execute.py",
            "_interop.py",
            "_query.py",
            "_standing.py",
        )
        for name, entry in _definitions(PACKAGE / file, docs).items()
    }
    aliases = {n: e.signatures[0].partition(" = ")[2] for n, e in private.items() if e.kind == "type"}
    for node in _tree(PACKAGE / "_native.pyi").body:
        if (
            isinstance(node, ast.Assign)
            and isinstance(node.targets[0], ast.Name)
            and not node.targets[0].id.startswith("__")
        ):
            value = ast.unparse(node.value)
            if "TypeVar" not in value:
                aliases[node.targets[0].id] = value
    out = []
    for name in MODULES:
        file = PACKAGE / ("__init__.py" if name == "chronograph" else f"{name}.py")
        doc, exported = _exports(file)
        own = _definitions(file, docs)
        entries = []
        for n, source in exported.items():
            if n in MODULES or n == "__version__":
                continue
            entry = own.get(n) or private.get(source)
            if entry is None:
                raise ValueError(f"no definition of {name}.{n} found")
            if source != n:
                entry = replace(entry, name=n, signatures=[re.sub(rf"\b{source}\b", n, x) for x in entry.signatures])
            entries.append(entry)
        # The names that the signatures of this module use, so that its page can explain them.
        text = " ".join(s for e in entries for x in (e, *e.members) for s in x.signatures)
        used: dict[str, str] = {}
        queue = [n for n in aliases if re.search(rf"\b{n}\b", text)]
        while queue:
            n = queue.pop()
            if n not in used:
                used[n] = aliases[n]
                queue += [m for m in aliases if re.search(rf"\b{m}\b", aliases[n])]
        exported_types = {e.name for e in entries}
        out.append(Module(name, doc, entries, {k: v for k, v in sorted(used.items()) if k not in exported_types}))
    return out


# --- the pages --------------------------------------------------------------------------------------

_GROUPS = (
    ("function", "Functions"),
    ("class", "Classes"),
    ("dict", "Dictionaries"),
    ("exception", "Exceptions"),
    ("type", "Types"),
    ("constant", "Constants"),
)


def anchor(module: str, name: str) -> str:
    return name if module == "chronograph" else f"{module}.{name}"


def page_of(module: str) -> str:
    return f"docs/reference/{module}.html"


def _inline(text: str, links: dict[str, str]) -> str:
    """Docstring text as HTML: roles and literals of reStructuredText, code and links of Markdown."""

    def code(name: str) -> str:
        shown = html.escape(name)
        target = links.get(name.removesuffix("()").removeprefix("chronograph."))
        return f'<a href="{target}"><code>{shown}</code></a>' if target else f"<code>{shown}</code>"

    out, last = [], 0
    for m in re.finditer(r":\w+:`(?P<role>[^`]+)`|``(?P<literal>.+?)``|`(?P<code>[^`]+)`", text, re.DOTALL):
        out.append(html.escape(text[last : m.start()], quote=False))
        if m["role"]:
            name = m["role"].removeprefix("~")
            out.append(code(name if not m["role"].startswith("~") else name.removeprefix("chronograph.")))
        else:
            out.append(code(re.sub(r"\s+", " ", m["literal"] or m["code"])))
        last = m.end()
    out.append(html.escape(text[last:], quote=False))
    return re.sub(r"\*\*(.+?)\*\*", r"<strong>\1</strong>", "".join(out))


def _prose(doc: str, links: dict[str, str]) -> str:
    """Paragraphs, lists and indented code of a docstring as HTML."""
    out: list[str] = []
    blocks = re.split(r"\n\s*\n", doc.strip())
    i = 0
    while i < len(blocks):
        block = blocks[i]
        i += 1
        if block.startswith("    "):
            while i < len(blocks) and blocks[i].startswith("    "):
                block += "\n\n" + blocks[i]
                i += 1
            code = "\n".join(line[4:] for line in block.splitlines())
            out.append(f"<pre><code>{html.escape(code)}</code></pre>")
        elif re.match(r"[*-] ", block):
            items = re.split(r"\n(?=[*-] )", block)
            out.append("<ul>" + "".join(f"<li>{_inline(x[2:], links)}</li>" for x in items) + "</ul>")
        else:
            text = re.sub(r"::$", ":", block)
            out.append(f"<p>{_inline(text, links)}</p>")
    return "".join(out)


def _signature_html(signature: str, links: dict[str, str]) -> str:
    name = re.match(r"\w+", signature)
    start = name.end() if name else 0
    # A name with its module is one name: `rdflib.Graph` is not the `Graph` of this package.
    rest = re.sub(
        r"\b(?:\w+\.)*[A-Z]\w+\b",
        lambda m: f'<a href="{links[m[0]]}">{m[0]}</a>' if m[0] in links else m[0],
        html.escape(signature[start:], quote=False),
    )
    return f"<b>{html.escape(signature[:start])}</b>{rest}"


def links_of(modules: Iterable[Module], module: Module) -> dict[str, str]:
    """Where the page of ``module`` links to for a name, bare or with its module."""
    out: dict[str, str] = {}
    for other in modules:
        page = "" if other.name == module.name else f"{other.name}.html"
        for e in other.entries:
            target = f"{page}#{anchor(other.name, e.name)}"
            if other.name != "chronograph":
                out[f"{other.name}.{e.name}"] = target
            if other.name in ("chronograph", module.name):
                out[e.name] = target
                for m in e.members:
                    out[f"{e.name}.{m.name}"] = f"{target}.{m.name}"
        for name in other.aliases if other.name == module.name else ():
            out.setdefault(name, f"#type-{name}")
    return out


def _token(id: str, name: str, children: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    """An entry of a table of contents, in the form of Markdown's ``toc`` extension."""
    return {"level": 2, "id": id, "name": name, "children": children or []}


def _slug(title: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")


def _entry_html(module: Module, e: Entry, links: dict[str, str], notes: dict[str, str]) -> str:
    here = anchor(module.name, e.name)
    # A class that nobody constructs has nothing to show but its name.
    signatures = "\n".join(_signature_html(s, links) for s in e.signatures if s != e.name)
    members = "".join(
        f'<dt id="{here}.{m.name}"><pre><code>'
        + "\n".join(_signature_html(s, links) for s in m.signatures)
        + f"</code></pre></dt><dd>{_prose(m.doc, links) if m.doc else ''}</dd>"
        for m in e.members
    )
    return (
        f'<section class="api"><h3 id="{here}">{html.escape(e.name)}'
        f'<a class="headerlink" href="#{here}" aria-label="Link to {html.escape(e.name)}">#</a></h3>'
        + (f"<pre><code>{signatures}</code></pre>" if signatures else "")
        + f"{_prose(e.doc, links) if e.doc else ''}{notes.get(e.name, '')}"
        + (f'<dl class="api-members">{members}</dl>' if members else "")
        + "</section>"
    )


def _types_html(module: Module, links: dict[str, str]) -> str:
    named = {e.name: e for e in module.entries if e.kind == "type"}
    types = {n: e.signatures[0].partition(" = ")[2] for n, e in named.items()} | module.aliases
    rows = []
    for name, value in sorted(types.items(), key=lambda x: x[0].lower()):
        id = anchor(module.name, name) if name in named else f"type-{name}"
        doc = named[name].doc if name in named else ""
        shown = _signature_html(" " + value, links).removeprefix("<b></b>").strip()
        rows.append(
            f'<dt id="{id}"><code>{name}</code></dt><dd><code>{shown}</code>{_prose(doc, links) if doc else ""}</dd>'
        )
    return f'<dl class="api-types">{"".join(rows)}</dl>' if rows else ""


def render(
    module: Module, modules: list[Module], notes: dict[str, str], section_of: dict[str, str]
) -> tuple[str, list[dict[str, Any]]]:
    """The body of a module's page and its table of contents. ``notes`` holds HTML shown below an entry
    and ``section_of`` the group it belongs to, both by name; other entries are grouped by kind."""
    links = links_of(modules, module)
    full = "chronograph" if module.name == "chronograph" else f"chronograph.{module.name}"
    groups: dict[str, list[Entry]] = {title: [] for title in dict.fromkeys(section_of.values())}
    for kind, title in _GROUPS:
        if kind != "type":
            for e in sorted((e for e in module.entries if e.kind == kind), key=lambda e: e.name.lower()):
                groups.setdefault(section_of.get(e.name, title), []).append(e)
    out = [f"<h1><code>{full}</code></h1>{_prose(module.doc, links)}"]
    toc = []
    for title, entries in groups.items():
        if entries:
            out.append(f'<h2 id="{_slug(title)}">{html.escape(title)}</h2>')
            out += [_entry_html(module, e, links, notes) for e in entries]
            toc.append(
                _token(_slug(title), html.escape(title), [_token(anchor(module.name, e.name), e.name) for e in entries])
            )
    if types := _types_html(module, links):
        out.append(f'<h2 id="types">Types</h2>{types}')
        toc.append(_token("types", "Types"))
    return "".join(out), toc


def plain(doc: str) -> str:
    """A docstring without its markup, on one line."""
    text = re.sub(r":\w+:`~?([^`]+)`", r"\1", doc).replace("``", "")
    return " ".join(text.split())


def first_sentence(doc: str) -> str:
    return re.split(r"(?<=[.:])\s", plain(doc), maxsplit=1)[0]


def undocumented(modules: Iterable[Module]) -> Iterator[str]:
    """Public functions, classes and methods without a description."""
    for module in modules:
        for e in module.entries:
            if e.kind in ("function", "class") and not e.doc:
                yield anchor(module.name, e.name)
            for m in e.members:
                if m.kind == "method" and not m.doc and not m.name.startswith("__"):
                    yield f"{anchor(module.name, e.name)}.{m.name}"


if __name__ == "__main__":
    found = collect()
    for x in found:
        print(f"{x.name}: {len(x.entries)} names, {sum(len(e.members) for e in x.entries)} members")
    missing = list(undocumented(found))
    print(f"{len(missing)} without a description:", *missing, sep="\n  ")
    sys.exit(0)
