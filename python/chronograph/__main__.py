"""Command line: ``python -m chronograph serve PATH`` serves a repository over HTTP, and
``python -m chronograph gc PATH`` deletes the commits that no ref reaches. ``text``, ``diff`` and ``merge``
are for graphs in files, as Git keeps them."""

from __future__ import annotations

import argparse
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
            "of output is the URL. There is no TLS: across untrusted networks, keep the default "
            "host and reach the server through an SSH tunnel or a TLS-terminating reverse proxy."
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
        parents=[reading],
        help="print what two graphs in files do not have in common",
        description=(
            "Print the statements that only one of two files has, after - or +. The exit status is 0 if the graphs are "
            "equal, 1 if they are not, and 2 if there was a problem."
        ),
    )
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
    try:
        repo = cg.Repository(args.path)
        report = repo.gc(keep_commits=args.keep, min_age_seconds=args.min_age, dry_run=args.dry_run)
    except cg.ChronographError as exc:
        raise _Failed(exc, 2 if isinstance(exc, cg.InvalidValueError) else 1) from exc
    if args.json:
        fields = ("reachable", "recent", "removed", "freed_bytes", "temporary_files", "dry_run")
        print(json.dumps({field: getattr(report, field) for field in fields}))
        return 0
    deleted, kept = ("would delete", "would keep") if report.dry_run else ("deleted", "kept")
    print(
        f"{deleted} {_count(len(report.removed), 'commit')} ({_count(report.freed_bytes, 'byte')}) and "
        f"{_count(report.temporary_files, 'temporary file')}; {kept} "
        f"{_count(report.reachable, 'reachable commit')} and {_count(report.recent, 'recent one')}"
    )
    return 0


def _print(data: bytes) -> None:
    """Text for Git and other programs: UTF-8 with the line ends as they are, also on Windows."""
    sys.stdout.flush()
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()


def _lines(lines: list[str]) -> bytes:
    return "".join(line + "\n" for line in lines).encode()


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
    old, new = (_files.read(path, format=args.format) for path in (args.old, args.new))
    options = _jsonld(args, old.format, new.format)
    old, new = (d._replace(options=options) if d.format == "jsonld" else d for d in (old, new))
    changes = _files.diff(old, new, base=args.iri)
    _print(_lines(changes))
    return 1 if changes else 0


def _merge(args: argparse.Namespace) -> int:
    name = args.path or args.current
    ours = _files.read(args.current, name, args.format)
    kind = None if args.shapes is None else rdf._EXTENSIONS.get(Path(args.shapes).suffix.lower())
    options = _jsonld(args, ours.format, *filter(None, [kind]))
    if ours.format == "jsonld":
        ours = ours._replace(options=options)
    base, theirs = (ours._replace(data=Path(path).read_bytes()) for path in (args.before, args.other))
    shapes = None if args.shapes is None else shacl.Shapes(Path(args.shapes), **(options if kind == "jsonld" else {}))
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
    except (cg.ChronographError, OSError) as exc:
        raise _Failed(exc, status) from exc
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException as exc:  # a panic of the engine is no Exception
        # Python would exit with 1, which means one conflict, or a difference.
        traceback.print_exc()
        raise _Failed(f"unexpected {type(exc).__name__}: {exc}", status) from exc


def main(argv: Sequence[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    try:
        if args.command in ("text", "diff", "merge"):
            return _with_files(args)
        return _gc(args) if args.command == "gc" else _serve(args)
    except _Failed as exc:
        print(f"error: {exc}", file=sys.stderr)
        return exc.status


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
            server = repo.serve(args.host, args.port, token=token, read_token=read_token)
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
