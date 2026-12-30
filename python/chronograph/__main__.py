"""Command line tools for repositories and graphs in files."""

from __future__ import annotations

import argparse
import errno
import ipaddress
import json
import os
import signal
import socket
import stat
import sys
import traceback
from collections.abc import Callable, Sequence
from contextlib import ExitStack
from pathlib import Path
from typing import Any, NoReturn

import chronograph as cg
from chronograph import _files, rdf, shacl
from chronograph._interop import _write_atomically

#: Seconds an interrupted server waits for the requests it is executing (ref updates included).
DRAIN_SECONDS = 30.0

#: The environment variable that holds the token unless ``--token-env`` names another.
TOKEN_VARIABLE = "CHRONOGRAPH_TOKEN"

#: The exit status of ``merge`` for a failure. Git takes up to 128 for a number of conflicts.
MERGE_FAILED = 129


class _Parser(argparse.ArgumentParser):
    """Exits with the status ``failure`` if the arguments are wrong."""

    failure = 2

    def error(self, message: str) -> NoReturn:
        self.print_usage(sys.stderr)
        self.exit(self.failure, f"{self.prog}: error: {message}\n")


def _parser() -> argparse.ArgumentParser:
    parser = _Parser(
        prog="python -m chronograph",
        description="Chronograph command line tools.",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    serve = commands.add_parser(
        "serve",
        help="serve a repository over HTTP",
        description=(
            "Serve a repository to RemoteRepository clients until interrupted (Ctrl+C, SIGTERM, "
            "or on Windows Ctrl+Break or console close), then "
            "complete the requests in progress (for at most 30 seconds) and exit. The first line "
            "of output is the URL. The server itself has no TLS: across untrusted networks, keep the default "
            "host and put a reverse proxy that terminates TLS in front, which clients reach by its "
            "https:// URL, or use an SSH tunnel."
        ),
    )
    serve.add_argument("path", help="the repository directory")
    serve.add_argument("--host", default="127.0.0.1", help="address to listen on (default: %(default)s)")
    serve.add_argument("--port", type=int, default=0, help="port to listen on (default: a free port)")
    serve.add_argument("--init", action="store_true", help="create the repository if it does not exist")
    tokens = serve.add_mutually_exclusive_group()
    tokens.add_argument(
        "--token-env",
        metavar="NAME",
        help="environment variable holding the token clients must send; it must be set (default: "
        f"{TOKEN_VARIABLE}, if that is set)",
    )
    tokens.add_argument(
        "--allow-no-token",
        action="store_true",
        help="serve without a token even where other machines can connect: whoever does can read "
        "and write the repository",
    )
    serve.add_argument(
        "--read-token-env",
        metavar="NAME",
        help="environment variable holding a second token, which allows reading only; it must be set. "
        "Without the other token nobody can write",
    )
    serve.add_argument(
        "--shapes",
        metavar="FILE",
        help="an RDF document with SHACL shapes: refuse every push of a graph that does not conform to them, to "
        "whatever ref. The file is read once, at the start",
    )
    gc = commands.add_parser(
        "gc",
        help="delete the commits that no ref reaches",
        description=(
            "Delete the commits that no ref of a repository reaches, for example those of deleted refs, and the "
            "temporary files of interrupted writers. The repository can be in use meanwhile."
        ),
    )
    gc.add_argument("path", help="the repository directory")
    gc.add_argument(
        "--min-age",
        type=float,
        default=3600.0,
        metavar="SECONDS",
        help="keep commits that were stored, or that a ref let go of, less than this long ago: somebody may "
        "be about to use them (default: %(default)g)",
    )
    gc.add_argument(
        "--keep",
        action="append",
        default=[],
        metavar="COMMIT",
        help="keep this commit and its history; can be given several times",
    )
    gc.add_argument("--dry-run", action="store_true", help="only say what would be deleted")
    gc.add_argument(
        "--json",
        action="store_true",
        help="print the report as a JSON object, with the IDs of the commits deleted",
    )
    pack = commands.add_parser(
        "pack",
        help="move the commits into few files",
        description=(
            "Move the commits of a repository that have files of their own into a pack, and join packs so that "
            "their number stays small. Commit IDs and refs stay as they are, and long histories are read, copied "
            "and collected much faster. The repository can be in use meanwhile."
        ),
    )
    pack.add_argument("path", help="the repository directory")
    pack.add_argument(
        "--min-age",
        type=float,
        default=3600.0,
        metavar="SECONDS",
        help="leave commits that were stored less than this long ago as they are (default: %(default)g)",
    )
    pack.add_argument("--json", action="store_true", help="print the report as a JSON object")
    verify = commands.add_parser(
        "verify",
        help="check every commit that a ref reaches",
        description=(
            "Read every commit that a ref of a repository reaches and check it. Changes nothing. Prints what is "
            "missing or damaged and which refs that concerns. The exit status is 1 if there is something."
        ),
    )
    http = _Parser(add_help=False)
    http.add_argument("--token-env", metavar="NAME", help=f"HTTP token variable (default: {TOKEN_VARIABLE})")
    http.add_argument("--timeout", type=float, default=30.0, metavar="SECONDS", help="HTTP timeout (default: 30)")
    http.add_argument(
        "--ca-file",
        metavar="FILE",
        help="for https:// URLs: trust the certificate authorities in this PEM file, and no others",
    )
    repair = commands.add_parser(
        "repair",
        parents=[http],
        help="put back commits that are missing or damaged",
        description=(
            "Put back the commits that verify finds missing or damaged, as far as another repository has them. "
            "Prints what was mended and what is still wrong. The exit status is 1 if there is something."
        ),
    )
    for command in (verify, repair):
        command.add_argument("path", help="the repository directory")
        command.add_argument("--json", action="store_true", help="print the report as a JSON object")
    verify.add_argument("--commit", metavar="COMMIT", help="check this commit and its history, not those of the refs")
    repair.add_argument(
        "remote", metavar="SOURCE", help="the path or the http:// or https:// URL of the other repository"
    )
    reading = _Parser(add_help=False)
    reading.add_argument(
        "--format", metavar="NAME", help="the format of the files, if their names do not tell: turtle, ntriples, ..."
    )
    reading.add_argument("--base", metavar="IRI", dest="iri", help="the base of relative IRIs in the files")
    reading.add_argument(
        "--contexts",
        metavar="URL=FILE",
        action="append",
        default=[],
        help=(
            "the document at a URL that JSON-LD files name as a context, because nothing is fetched. The last = ends "
            "the URL. May be repeated"
        ),
    )
    reading.add_argument(
        "--expand-context", metavar="FILE", help="a JSON-LD context that JSON-LD files have before their own"
    )
    output = _Parser(add_help=False)
    output.add_argument("--json", action="store_true", help="write one JSON object per line")
    for name, help_text in (
        ("clone", "copy all refs from a path or an http:// or https:// URL"),
        ("push", "fast-forward remote refs (default: all local refs)"),
        ("fetch", "copy commits without moving refs (default: all remote refs)"),
        ("pull", "fetch and fast-forward one local ref"),
    ):
        command = commands.add_parser(name, parents=[output, http], help=help_text, allow_abbrev=False)
        if name == "clone":
            command.add_argument("remote", metavar="FROM")
            command.add_argument("path", metavar="TO")
        else:
            command.add_argument("path", metavar="REPO")
            command.add_argument("remote", metavar="REMOTE")
            command.add_argument("refs", metavar="REF", nargs=1 if name == "pull" else "*")
    for name, help_text in (
        ("init", "create or open a repository"),
        ("refs", "list refs and their commits"),
        ("log", "list commits newest first"),
        ("show", "show the size or content of a version"),
        ("branch", "create or delete a ref"),
        ("compact", "shorten a history, changing all commit IDs"),
        ("import", "commit the difference from a snapshot or RDF file"),
        ("export", "write a snapshot or RDF file"),
    ):
        parents = [output, reading] if name == "import" else [output]
        command = commands.add_parser(name, parents=parents, help=help_text, allow_abbrev=False)
        command.add_argument("path", metavar="REPO")
        if name in ("log", "show", "export"):
            command.add_argument("revision", metavar="REF-or-COMMIT")
        if name == "log":
            command.add_argument("--limit", type=int, default=sys.maxsize, metavar="N")
            command.add_argument("--after", metavar="COMMIT", help="continue after this commit")
        elif name == "show":
            command.add_argument("--text", action="store_true", help="print the snapshot as text")
        elif name == "branch":
            command.add_argument("name")
            command.add_argument("commit", nargs="?", help="start at this commit (default: main)")
            command.add_argument("--delete", action="store_true")
        elif name in ("compact", "import", "export"):
            if name != "export":
                command.add_argument("ref")
            if name == "compact":
                command.add_argument("--keep-last", type=int, default=0, metavar="N")
                command.add_argument("--yes", action="store_true", help="confirm changing all commit IDs")
            else:
                command.add_argument("file")
                if name == "export":
                    command.add_argument("--format", metavar="NAME", help="snapshot or an RDF format")
                else:
                    command.add_argument("--allow-empty", action="store_true", help="commit even without changes")
                    command.add_argument("--message")
                    command.add_argument("--timestamp", type=int)
    text = commands.add_parser(
        "text",
        parents=[reading],
        help="print a graph with a line per statement",
        description=(
            "Print what an RDF document or a snapshot file says, a line per statement in a fixed order. Equal graphs "
            "give equal lines, whatever the order, the layout and the prefixes of the file. As the textconv of a diff "
            "driver, this makes `git diff` show what has changed in the graph. A file that is no graph is printed as "
            "it is, with the reason on the standard error, because Git would stop at a failure."
        ),
    )
    style = text.add_mutually_exclusive_group()
    style.add_argument("--compact", action="store_true", help="shorten IRIs with the prefixes of the file")
    style.add_argument("--context", action="store_true", help="write JSON-LD with the top-level context of the file")
    text.add_argument("file")
    diff = commands.add_parser(
        "diff",
        parents=[reading, output],
        help="compare two files or two repository versions",
        description=(
            "Compare OLD NEW or REPO OLD NEW, with - for removals and + for additions. The exit status is 0 if the "
            "graphs are equal, 1 if they are not, and 2 if there was a problem."
        ),
    )
    diff.add_argument("repo", nargs="?")
    diff.add_argument("old")
    diff.add_argument("new")
    merge = commands.add_parser(
        "merge",
        parents=[reading],
        help="merge two graphs in files that go back to a third one",
        description=(
            "Merge what OTHER has changed since BASE into CURRENT, as `git merge-file` does it with lines, and write "
            "the result to CURRENT. The exit status is the number of conflicts, at most 127, or 129 if there was a "
            "problem. What is in conflict stays as in CURRENT and is listed at the top of the file and on the standard "
            "error. If one of the files is no graph, their lines are merged by Git."
        ),
    )
    merge.failure = MERGE_FAILED
    merge.add_argument("current")
    merge.add_argument("before", metavar="base")
    merge.add_argument("other")
    merge.add_argument("-p", "--stdout", action="store_true", help="print the result instead of writing it to CURRENT")
    sides = merge.add_mutually_exclusive_group()
    for side, what in (
        ("ours", "take the version of CURRENT for what is in conflict"),
        ("theirs", "take the version of OTHER for what is in conflict"),
        ("union", "take the values of both sides, where both have replaced a value of a property"),
    ):
        sides.add_argument(f"--{side}", dest="favor", action="store_const", const=side, help=what)
    merge.add_argument(
        "--shapes",
        metavar="FILE",
        help=(
            "an RDF document with SHACL shapes: a violation that is new with the merge counts as a conflict. Snapshot "
            "files must hold RDF then"
        ),
    )
    merge.add_argument(
        "--shapes-import",
        metavar="IRI=FILE",
        action="append",
        default=[],
        help=(
            "the graph that the shapes import by this IRI with owl:imports, because nothing is fetched. The last = "
            "ends the IRI. May be repeated"
        ),
    )
    merge.add_argument(
        "--path", metavar="NAME", help="the name of the file for messages and to tell its format, %%P in Git"
    )
    return parser


class _Failed(Exception):
    """The command ends with this message and this exit status."""

    def __init__(self, message: object, status: int = 2) -> None:
        super().__init__(str(message))
        self.status = status


def _secret(option: str, name: str | None, default: str | None = None) -> str | None:
    """The secret in environment variable ``name``, given with ``option``, or else in ``default`` if that is
    set. A variable that is there to hold a secret and holds none is an error: the operator expects
    protection, so a typo or a missing secret must not turn it off."""
    variable = name if name is not None else default
    if variable is None:
        return None
    value = os.environ.get(variable)
    if value:
        return value
    if value is None and name is None:
        return None
    where = f"{option} {variable}" if name is not None else variable
    state = "not set" if value is None else "empty"
    raise _Failed(f"{where}: the environment variable is {state}, so there is no token to require")


def _only_local(host: str) -> bool:
    """Whether every address that ``host`` stands for is a loopback address."""
    try:
        found = socket.getaddrinfo(host, None, type=socket.SOCK_STREAM)
        return all(ipaddress.ip_address(str(info[4][0]).partition("%")[0]).is_loopback for info in found)
    except (OSError, ValueError) as exc:
        raise _Failed(f"cannot resolve --host {host!r}: {exc}") from exc


def _tokens(args: argparse.Namespace) -> tuple[str | None, str | None]:
    """The token that allows everything and the one that allows reading only, None for those to do without."""
    read_token = _secret("--read-token-env", args.read_token_env)
    if args.allow_no_token:
        return os.environ.get(TOKEN_VARIABLE) or None, read_token
    token = _secret("--token-env", args.token_env, TOKEN_VARIABLE)
    if token is None and read_token is None and not _only_local(args.host):
        raise _Failed(
            f"--host {args.host} lets other machines connect, which needs a token: set {TOKEN_VARIABLE} (or name "
            "another variable with --token-env), or pass --allow-no-token to let whoever connects read and write "
            "the repository"
        )
    return token, read_token


def _count(n: int, what: str) -> str:
    return f"{n} {what}" if n == 1 else f"{n} {what}s"


def _gc(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    report = repo.gc(keep_commits=args.keep, min_age_seconds=args.min_age, dry_run=args.dry_run)
    if args.json:
        fields = ("reachable", "recent", "left_in_packs", "removed", "freed_bytes", "temporary_files", "dry_run")
        print(json.dumps({field: getattr(report, field) for field in fields}))
        return 0
    left = f", {_count(report.left_in_packs, 'commit')} left in packs" if report.left_in_packs else ""
    deleted, kept = ("would delete", "would keep") if report.dry_run else ("deleted", "kept")
    print(
        f"{deleted} {_count(len(report.removed), 'commit')} ({_count(report.freed_bytes, 'byte')}) and "
        f"{_count(report.temporary_files, 'temporary file')}; {kept} "
        f"{_count(report.reachable, 'reachable commit')} and {_count(report.recent, 'recent one')}{left}"
    )
    return 0


def _pack(args: argparse.Namespace) -> int:
    report = cg.Repository(args.path).pack(min_age_seconds=args.min_age)
    if args.json:
        print(json.dumps({field: getattr(report, field) for field in ("packed", "joined", "packs")}))
        return 0
    print(
        f"packed {_count(report.packed, 'commit')} and joined {_count(report.joined, 'pack')}; "
        f"{_count(report.packs, 'pack')} now"
    )
    return 0


def _verify(args: argparse.Namespace) -> int:
    fields: dict[str, object] = {}
    lines = []
    repo = cg.Repository(args.path)
    if args.command == "verify":
        report = repo.verify(commit_id=args.commit)
    else:
        repaired = repo.repair(_remote(args))
        report = repaired.left
        fields["mended"] = repaired.mended
        fields["mended_files"] = repaired.files
        lines += [f"mended {name}" for name in (*repaired.mended, *repaired.files)]
    fields |= {field: getattr(report, field) for field in ("ok", "intact", "missing", "damaged", "refs", "files")}
    lines += [f"missing {commit}" for commit in report.missing]
    lines += [f"damaged {commit} {why}" for commit, why in report.damaged.items()]
    lines += [f"damaged {name} {why}" for name, why in report.files.items()]
    lines += [f"ref {name} {' '.join(commits)}" for name, commits in report.refs.items()]
    files = f", {_count(len(report.files), 'damaged file')} besides" if report.files else ""
    lines.append(
        f"{_count(report.intact, 'intact commit')}, {len(report.missing)} missing, {len(report.damaged)} damaged{files}"
    )
    _print(_lines([json.dumps(fields)] if args.json else lines))
    return 0 if report.ok else 1


def _discard_stdout() -> None:
    # Do not flush the broken pipe again at interpreter shutdown.
    with open(os.devnull, "w") as sink:
        os.dup2(sink.fileno(), sys.stdout.fileno())


def _print(data: bytes) -> None:
    """Text for Git and other programs: UTF-8 with the line ends as they are, also on Windows."""
    if not hasattr(sys.stdout, "buffer"):
        sys.stdout.write(data.decode(errors="surrogateescape"))
        return
    try:
        sys.stdout.flush()
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
    except OSError as exc:
        # The C library of Windows calls a pipe that nobody reads any more an invalid argument.
        if not isinstance(exc, BrokenPipeError) and not (os.name == "nt" and exc.errno == errno.EINVAL):
            raise
        # Let the command return its result even if the reader stopped early.
        _discard_stdout()


def _lines(lines: list[str]) -> bytes:
    errors = "surrogateescape" if os.name == "posix" else "backslashreplace"
    return "".join(line + "\n" for line in lines).encode(errors=errors)


def _emit(args: argparse.Namespace, text: str, **fields: object) -> None:
    _print(_lines([json.dumps(fields) if args.json else text]))


def _statements(args: argparse.Namespace, lines: list[str]) -> None:
    if args.json:
        lines = [json.dumps({"line": line}) for line in lines]
    _print(_lines(lines))


def _resolve(repo: cg.Repository, revision: str) -> str:
    commit = repo.get_ref(revision)
    if commit is not None:
        return commit
    if len(revision) == 64 and all(c in "0123456789abcdef" for c in revision):
        return revision
    raise _Failed(f"no such ref: {revision}", 1)


def _branch(repo: cg.Repository, args: argparse.Namespace) -> None:
    if args.delete:
        expected = repo.get_ref(args.name) if args.commit is None else args.commit
        if expected is None:
            raise _Failed(f"no such ref: {args.name}", 1)
        repo.update_ref(args.name, None, expected=expected)
        _emit(args, f"deleted {args.name} {expected}", name=args.name, commit_id=expected, deleted=True)
    else:
        if repo.get_ref(args.name) is not None:
            raise _Failed(f'ref "{args.name}" exists already', 1)
        commit = _resolve(repo, "main" if args.commit is None else args.commit)
        repo.update_ref(args.name, commit, expected=None)
        _emit(args, f"{args.name} {commit}", name=args.name, commit_id=commit, deleted=False)


def _export(repo: cg.Repository, args: argparse.Namespace) -> None:
    graph = repo.load(_resolve(repo, args.revision))
    path = Path(args.file)
    fmt = args.format or _files._FORMATS.get(path.suffix.lower())
    if fmt is None:
        raise _Failed(f"cannot tell the format of {path}; use --format")
    if fmt == "snapshot":
        cg.save(graph, path)
    else:
        _write_atomically(path, rdf.serialize(graph, fmt).encode())
    _emit(args, f"{graph.commit_id} {path}", commit_id=graph.commit_id, file=str(path))


def _remote(args: argparse.Namespace) -> cg.Repository | cg.RemoteRepository:
    context = None
    if args.ca_file is not None:
        if not args.remote.startswith("https://"):
            raise _Failed(f"--ca-file is for https:// URLs, not for {args.remote}")
        if not args.ca_file:
            raise _Failed("--ca-file must not be empty")
        import ssl

        try:
            context = ssl.create_default_context(cafile=args.ca_file)
        except OSError as exc:
            raise _Failed(f"--ca-file {args.ca_file}: {exc}") from exc
    if "://" in args.remote:
        token = _secret("--token-env", args.token_env, TOKEN_VARIABLE)
        return cg.RemoteRepository(args.remote, token=token, timeout=args.timeout, context=context)
    return cg.Repository(args.remote)


def _replicate(args: argparse.Namespace) -> int:
    remote = _remote(args)
    if args.command == "clone":
        repo = cg.Repository.clone_from(remote, args.path)
        _emit(args, str(repo.path), path=str(repo.path))
    else:
        repo = cg.Repository(args.path)
        source = repo if args.command == "push" else remote
        transfer = {"push": repo.push, "fetch": repo.fetch, "pull": repo.pull}[args.command]
        for name in args.refs or sorted(source.refs()):
            commit = transfer(remote, name)
            _emit(args, f"{name} {commit}", name=name, commit_id=commit)
    return 0


def _repository(args: argparse.Namespace) -> int:
    command = args.command
    if command == "init":
        repo = cg.Repository.init(args.path)
        _emit(args, str(repo.path), path=str(repo.path))
        return 0
    repo = cg.Repository(args.path)
    if command == "refs":
        for name, commit in sorted(repo.refs().items()):
            _emit(args, f"{name} {commit}", name=name, commit_id=commit)
    elif command == "log":
        for info in repo.log(_resolve(repo, args.revision), limit=args.limit, after=args.after):
            merged = f" merged {info.merged}" if info.merged else ""
            time = "-" if info.timestamp is None else str(info.timestamp)
            _emit(
                args,
                f"{info.commit_id} {time}{merged} {info.message}",
                commit_id=info.commit_id,
                parent=info.parent,
                merged=info.merged,
                timestamp=info.timestamp,
                message=info.message,
            )
    elif command == "show":
        graph = repo.load(_resolve(repo, args.revision))
        if args.text:
            _statements(args, _files.snapshot_text(graph))
        else:
            _emit(
                args,
                f"{_count(graph.node_count, 'node')}, {_count(graph.edge_count, 'edge')}",
                nodes=graph.node_count,
                edges=graph.edge_count,
            )
    elif command == "branch":
        _branch(repo, args)
    elif command == "compact":
        if not args.yes:
            raise _Failed("compact rewrites history and changes all commit IDs; pass --yes to confirm")
        short = repo.compact_ref(args.ref, keep_last=args.keep_last)
        _emit(args, f"{args.ref} {short.commit_id}", name=args.ref, commit_id=short.commit_id)
    elif command == "import":
        document = _files.read(args.file, format=args.format)
        document = document._replace(options=_jsonld(args, document.format))
        base = repo.get_ref(args.ref)
        root = None if base is None else repo.load(base)
        tip = _files._graph(
            document,
            args.iri,
            root,
            for_git=False,
            allow_empty=args.allow_empty,
            message=args.message,
            timestamp=args.timestamp,
        )
        if tip is root:
            _emit(args, "nothing changed", name=args.ref, commit_id=base, changed=False)
            return 0
        commit = repo.store(tip)
        repo.update_ref(args.ref, commit, expected=base)
        _emit(args, f"{args.ref} {commit}", name=args.ref, commit_id=commit, changed=True)
    elif command == "export":
        _export(repo, args)
    return 0


def _jsonld(args: argparse.Namespace, *formats: str) -> dict[str, Any]:
    """The options for the JSON-LD among files of these formats."""
    if not args.contexts and args.expand_context is None:
        return {}
    if "jsonld" not in formats:
        raise cg.InvalidValueError("--contexts and --expand-context are for JSON-LD files")
    return _files.jsonld_options(args.contexts, args.expand_context, args.iri)


def _text(args: argparse.Namespace) -> int:
    document = _files.read(args.file, format=args.format)
    document = document._replace(options=_jsonld(args, document.format))
    if args.iri is not None:
        rdf.iri(args.iri)
    try:
        lines = _lines(_files.text(document, base=args.iri, compact=args.compact, context=args.context))
    except _files.NoGraphError as exc:
        print(f"{exc}\n{document.name}: printed as it is", file=sys.stderr)
        lines = document.data
    _print(lines)
    return 0


def _diff(args: argparse.Namespace) -> int:
    if args.repo is None:
        old, new = (_files.read(path, format=args.format) for path in (args.old, args.new))
        options = _jsonld(args, old.format, new.format)
        old, new = (d._replace(options=options) if d.format == "jsonld" else d for d in (old, new))
        changes = _files.diff(old, new, base=args.iri)
    else:
        repo = cg.Repository(args.repo)
        changes = _files.snapshot_diff(*(repo.load(_resolve(repo, rev)) for rev in (args.old, args.new)))
    _statements(args, changes)
    return 1 if changes else 0


def _merge(args: argparse.Namespace) -> int:
    name = args.path or args.current
    ours = _files.read(args.current, name, args.format)
    imports = {iri: Path(path) for iri, path in _files.pairs("--shapes-import", "IRI", args.shapes_import)}
    if args.shapes is None and imports:
        raise cg.InvalidValueError("--shapes-import is for the shapes of --shapes")
    documents = [] if args.shapes is None else [Path(args.shapes), *imports.values()]
    kinds = [rdf._EXTENSIONS.get(path.suffix.lower()) for path in documents]
    options = _jsonld(args, ours.format, *filter(None, kinds))
    if ours.format == "jsonld":
        ours = ours._replace(options=options)
    base, theirs = (ours._replace(data=Path(path).read_bytes()) for path in (args.before, args.other))
    shapes = None
    if args.shapes is not None:
        shapes = shacl.Shapes(Path(args.shapes), imports=imports, **(options if "jsonld" in kinds else {}))
        for iri in shapes.missing_imports:
            missing = f"validating without its import {iri}: give --shapes-import {iri}=FILE"
            print(f"{args.shapes}: {missing}", file=sys.stderr)
    if args.iri is not None:
        rdf.iri(args.iri)
    try:
        merged = _files.merge(ours, base, theirs, favor=args.favor, shapes=shapes, iri=args.iri)
    except _files.NoGraphError as exc:
        lines = _files.merge_lines(ours, base, theirs)
        if lines is None:
            raise
        print(f"{exc}\n{name}: merged line by line instead", file=sys.stderr)
        merged = lines
    for conflict in merged.conflicts:
        print(f"{name}: conflict: {conflict}", file=sys.stderr)
    if args.stdout:
        _print(merged.data)
    else:
        target = Path(os.path.realpath(args.current))
        _write_atomically(target, merged.data, stat.S_IMODE(target.stat().st_mode))
    return min(len(merged.conflicts), 127)


def _with_files(args: argparse.Namespace) -> int:
    status = MERGE_FAILED if args.command == "merge" else 2
    try:
        return {"text": _text, "diff": _diff, "merge": _merge}[args.command](args)
    except BrokenPipeError:
        raise
    except _Failed as exc:
        raise _Failed(exc, status) from exc
    except (cg.ChronographError, OSError) as exc:
        raise _Failed(exc, status) from exc
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException as exc:  # a panic of the engine is no Exception
        # Python would exit with 1, which means one conflict, or a difference.
        traceback.print_exc()
        raise _Failed(f"unexpected {type(exc).__name__}: {exc}", status) from exc


def main(argv: Sequence[str] | None = None) -> int:
    try:
        args = _parser().parse_args(argv)
        if args.command in ("text", "diff", "merge"):
            return _with_files(args)
        if args.command in ("gc", "serve"):
            return _gc(args) if args.command == "gc" else _serve(args)
        if args.command == "pack":
            return _pack(args)
        if args.command in ("verify", "repair"):
            return _verify(args)
        if args.command in ("clone", "push", "fetch", "pull"):
            return _replicate(args)
        return _repository(args)
    except BrokenPipeError:
        _discard_stdout()
        return 0
    except _Failed as exc:
        print(f"error: {exc}", file=sys.stderr)
        return exc.status
    except (cg.ChronographError, OSError, OverflowError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        if isinstance(exc, (cg.RefConflictError, cg.NotFastForwardError, cg.PushRejectedError, cg.SnapshotFormatError)):
            return 1
        return 2 if isinstance(exc, (ValueError, OverflowError)) else 1


def _shutdown_handlers(stack: ExitStack) -> Callable[[], bool]:
    # A second signal must not interrupt drain, nor the first one interrupt startup.
    stopping = False

    def stop(signum: int, frame: object) -> None:
        nonlocal stopping
        stopping = True

    signals = [signal.SIGINT, signal.SIGTERM]
    if sys.platform == "win32":
        import ctypes
        import threading
        from ctypes import wintypes

        signals.append(signal.SIGBREAK)
        drained = threading.Event()

        def on_console_event(event: int) -> bool:
            nonlocal stopping
            if event != 2:  # CTRL_CLOSE_EVENT
                return False
            # Windows ends the process when this callback returns or its own deadline expires.
            stopping = True
            drained.wait(DRAIN_SECONDS)
            return True

        handler = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.DWORD)(on_console_event)
        register = ctypes.WinDLL("kernel32", use_last_error=True).SetConsoleCtrlHandler
        if register(handler, True):
            stack.callback(register, handler, False)
            stack.callback(drained.set)
        elif ctypes.get_last_error() != 6:  # ERROR_INVALID_HANDLE: no console
            raise ctypes.WinError(ctypes.get_last_error())

    for sig in signals:
        previous = signal.signal(sig, stop)
        stack.callback(signal.signal, sig, signal.SIG_DFL if previous is None else previous)
    return lambda: stopping


def _serve(args: argparse.Namespace) -> int:
    if not args.host:
        raise _Failed("--host must not be empty")
    if not 0 <= args.port <= 65535:
        raise _Failed(f"--port must be between 0 and 65535, not {args.port}")
    token, read_token = _tokens(args)
    check = None
    if args.shapes is not None:
        shapes = shacl.Shapes(Path(args.shapes))
        if not shapes.targeted_shapes:
            print(f"{args.shapes}: no shape has a target, so every graph conforms", file=sys.stderr)
        for iri in shapes.missing_imports:
            print(f"{args.shapes}: validating without its import {iri}", file=sys.stderr)
        check = _files.conformity(shapes)
    if token is None and read_token is None:
        note = f"no token (set {TOKEN_VARIABLE} to require one)"
    else:
        note = "a token is required"
        if read_token is not None:
            note += ", and nobody can write" if token is None else "; another one allows reading only"
    with ExitStack() as stack:
        try:
            repo = cg.Repository.init(args.path) if args.init else cg.Repository(args.path)
            stopping = _shutdown_handlers(stack)
            server = repo.serve(args.host, args.port, token=token, read_token=read_token, check=check)
        except (cg.ChronographError, OSError) as exc:
            raise _Failed(exc, 1) from exc
        try:
            print(server.url, flush=True)
            print(f"serving {repo.path} ({note}); press Ctrl+C to stop", file=sys.stderr, flush=True)
            while not stopping():
                if server.wait(timeout=0.05):
                    break
            else:
                print("stopping: completing the requests in progress", file=sys.stderr, flush=True)
        finally:
            drained = server.drain(DRAIN_SECONDS)
    if not drained:
        raise _Failed(f"requests still in progress after {DRAIN_SECONDS:g} seconds were abandoned", 1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
