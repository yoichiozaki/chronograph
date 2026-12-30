"""A server on the command line: what ``python -m chronograph serve`` does, and what it asks before a ref moves."""

from __future__ import annotations

import argparse
import ipaddress
import os
import signal
import socket
import sys
import threading
from collections.abc import Callable
from contextlib import ExitStack, suppress
from pathlib import Path

import chronograph as cg
from chronograph import _files, rdf, shacl
from chronograph._native import _rdf_check, _rdf_format

Check = Callable[[cg.Push], None]

#: Seconds an interrupted server waits for the requests it is executing (ref updates included).
DRAIN_SECONDS = 30.0

#: The environment variable that holds the token unless ``--token-env`` names another.
TOKEN_VARIABLE = "CHRONOGRAPH_TOKEN"

#: So many results of a validation are named when a graph is refused.
_NAMED_RESULTS = 3
#: The nodes and edges in all of the versions whose validations are kept, as many as the server keeps itself.
_MAX_KEPT = 10_000_000


class Failed(Exception):
    """The command ends with this message and this exit status."""

    def __init__(self, message: object, status: int = 2) -> None:
        super().__init__(str(message))
        self.status = status


def secret(option: str, name: str | None, default: str | None = None) -> str | None:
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
    raise Failed(f"{where}: the environment variable is {state}, so there is no token to require")


def _only_local(host: str) -> bool:
    """Whether every address that ``host`` stands for is a loopback address."""
    try:
        found = socket.getaddrinfo(host, None, type=socket.SOCK_STREAM)
        return all(ipaddress.ip_address(str(info[4][0]).partition("%")[0]).is_loopback for info in found)
    except (OSError, ValueError) as exc:
        raise Failed(f"cannot resolve --host {host!r}: {exc}") from exc


def _users(given: list[str]) -> dict[str, str]:
    """The tokens of the users that ``--user-token-env`` names."""
    users: dict[str, str] = {}
    for entry in given:
        user, _, variable = entry.rpartition("=")
        if not user or not variable:
            raise Failed(f"--user-token-env must be USER=VARIABLE, not {entry!r}")
        if user in users:
            raise Failed(f"--user-token-env names {user!r} twice")
        users[user] = secret("--user-token-env", variable) or ""
    return users


def _tokens(args: argparse.Namespace) -> tuple[str | None, str | None, dict[str, str]]:
    """The token that allows everything and the one that allows reading only, None for those to do without, and those
    of the users."""
    read_token, users = secret("--read-token-env", args.read_token_env), _users(args.user_token_env)
    if args.allow_no_token:
        return os.environ.get(TOKEN_VARIABLE) or None, read_token, users
    token = secret("--token-env", args.token_env, TOKEN_VARIABLE)
    if token is None and read_token is None and not users and not _only_local(args.host):
        raise Failed(
            f"--host {args.host} lets other machines connect, which needs a token: set {TOKEN_VARIABLE} (or name "
            "another variable with --token-env), or pass --allow-no-token to let whoever connects read and write "
            "the repository"
        )
    return token, read_token, users


def conformity(shapes: shacl.Shapes, repo: cg.Repository) -> Check:
    """A check for ``repo.serve`` that takes only graphs that conform to ``shapes`` with their default graph.
    It follows each ref: the validation of the version accepted last moves on to the next one."""
    lock = threading.Lock()
    kept: dict[str, tuple[shacl.Validator, int]] = {}  # the ref that was pushed to last at the end
    total = 0

    def check(push: cg.Push) -> None:
        nonlocal total
        name, held, graph = push.name, push.held, push.pushed
        with lock:
            last = kept.get(name)
        known = None if last is None or held is None or last[0].version_id != held.version_id else last[0]
        try:
            _rdf_check(graph, None if known is None else known.snapshot)
        except cg.InvalidValueError as exc:
            raise ValueError(f"only RDF is taken here, and the graph holds something else: {exc}") from exc
        valid = shacl.validator(graph, shapes, policy="dynamic") if known is None else known.at(graph)
        if not valid.conforms:
            count = valid.result_count
            first = [
                _files._result(r, lambda node: _files._shown(node, rdf.PREFIXES))
                for r in valid.results[:_NAMED_RESULTS]
            ]
            more = [f"and {count - len(first)} more"] if count > len(first) else []
            raise ValueError("\n  ".join(["the graph does not conform to the shapes:", *first, *more]))
        size = graph.node_count + graph.edge_count
        with lock:
            other = kept.get(name)
            # Another push has ended in the meantime, and the ref is there.
            if other and other[0] is not known and other[0].snapshot.commit_id == repo.get_ref(name):
                return
            total += size - kept.pop(name, (valid, 0))[1]
            kept[name] = valid, size
            while total > _MAX_KEPT and len(kept) > 1:
                total -= kept.pop(next(iter(kept)))[1]

    return check


def _told(check: Check) -> Check:
    """The same check, which also tells the owner of the server what it refuses."""

    def telling(push: cg.Push) -> None:
        try:
            check(push)
        except cg.SnapshotFormatError:  # a failure of the check, which the server tells
            raise
        except ValueError as exc:
            reason = " ".join(line.strip() for line in str(exc).splitlines()[:2])
            who = "" if push.user is None else f" by {push.user}"
            told = f"refused a push to {push.name}{who}: {reason}"
            line = "".join(c if c.isprintable() else ascii(c)[1:-1] for c in told)
            with suppress(Exception):  # the client gets its answer even if nobody reads this
                sys.stderr.write(line + "\n")
                sys.stderr.flush()
            raise

    return telling


def _shapes(args: argparse.Namespace) -> shacl.Shapes:
    """The shapes of ``--shapes`` with all that they import: without a part of them, the check would let more pass."""
    path, imports = Path(args.shapes), _files.imports(args.shapes_import)
    formats = [rdf._EXTENSIONS.get(file.suffix.lower()) for file in (path, *imports.values())]
    if args.format is not None:
        formats[0] = _rdf_format(args.format)
    options = _files.jsonld_options(formats, args.contexts, args.expand_context, args.iri)
    shapes = shacl.Shapes(path, args.format, base=args.iri, imports=imports, **options)
    if shapes.missing_imports:
        missing = " ".join(f"--shapes-import {iri}=FILE" for iri in shapes.missing_imports)
        raise Failed(f"{args.shapes}: the shapes import what is not given, and nothing is fetched: add {missing}")
    if not shapes.targeted_shapes:
        print(f"{args.shapes}: no shape has a target, so every graph conforms", file=sys.stderr)
    return shapes


def _shutdown_handlers(stack: ExitStack) -> Callable[[], bool]:
    # A second signal must not interrupt drain, nor the first one interrupt startup.
    stopping = False

    def stop(signum: int, frame: object) -> None:
        nonlocal stopping
        stopping = True

    signals = [signal.SIGINT, signal.SIGTERM]
    if sys.platform == "win32":
        import ctypes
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


def serve(args: argparse.Namespace) -> int:
    if not args.host:
        raise Failed("--host must not be empty")
    if not 0 <= args.port <= 65535:
        raise Failed(f"--port must be between 0 and 65535, not {args.port}")
    token, read_token, users = _tokens(args)
    shapes = None
    if args.shapes is not None:
        shapes = _shapes(args)
    elif (
        args.shapes_import or args.contexts or any(o is not None for o in (args.expand_context, args.format, args.iri))
    ):
        raise Failed(
            "--shapes-import, --contexts, --expand-context, --format and --base are for the shapes of --shapes"
        )
    if token is None and read_token is None and not users:
        note = f"no token (set {TOKEN_VARIABLE} to require one)"
    else:
        note = "a token is required"
        if read_token is not None:
            nobody = token is None and not users
            note += ", and nobody can write" if nobody else "; another one allows reading only"
    with ExitStack() as stack:
        repo = cg.Repository.init(args.path) if args.init else cg.Repository(args.path)
        check = None if shapes is None else _told(conformity(shapes, repo))
        stopping = _shutdown_handlers(stack)
        server = repo.serve(
            args.host, args.port, token=token, read_token=read_token, tokens=users or None, check=check
        )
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
        raise Failed(f"requests still in progress after {DRAIN_SECONDS:g} seconds were abandoned", 1)
    return 0
