"""Command line: ``python -m chronograph serve PATH`` serves a repository over HTTP, and
``python -m chronograph gc PATH`` deletes the commits that no ref reaches."""

from __future__ import annotations

import argparse
import ipaddress
import json
import os
import socket
import sys
from collections.abc import Sequence

import chronograph as cg

#: Seconds an interrupted server waits for the requests it is executing (ref updates included).
DRAIN_SECONDS = 30.0

#: The environment variable that holds the token unless ``--token-env`` names another.
TOKEN_VARIABLE = "CHRONOGRAPH_TOKEN"


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python -m chronograph",
        description="Chronograph command line tools.",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    serve = commands.add_parser(
        "serve",
        help="serve a repository over HTTP",
        description=(
            "Serve a repository to RemoteRepository clients until interrupted (Ctrl+C), then "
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
    return parser


class _Refused(Exception):
    """The command line asks for something unsafe or contradictory; nothing was started."""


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
    raise _Refused(f"{where}: the environment variable is {state}, so there is no token to require")


def _only_local(host: str) -> bool:
    """Whether every address that ``host`` stands for is a loopback address."""
    try:
        found = socket.getaddrinfo(host, None, type=socket.SOCK_STREAM)
        return all(ipaddress.ip_address(str(info[4][0]).partition("%")[0]).is_loopback for info in found)
    except (OSError, ValueError):
        return False


def _tokens(args: argparse.Namespace) -> tuple[str | None, str | None]:
    """The token that allows everything and the one that allows reading only, None for those to do without."""
    read_token = _secret("--read-token-env", args.read_token_env)
    if args.allow_no_token:
        return os.environ.get(TOKEN_VARIABLE) or None, read_token
    token = _secret("--token-env", args.token_env, TOKEN_VARIABLE)
    if token is None and read_token is None and not _only_local(args.host):
        raise _Refused(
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
        print(f"error: {exc}", file=sys.stderr)
        return 2 if isinstance(exc, cg.InvalidValueError) else 1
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


def main(argv: Sequence[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    return _gc(args) if args.command == "gc" else _serve(args)


def _serve(args: argparse.Namespace) -> int:
    if not 0 <= args.port <= 65535:
        print(f"error: --port must be between 0 and 65535, not {args.port}", file=sys.stderr)
        return 2
    try:
        token, read_token = _tokens(args)
    except _Refused as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    try:
        repo = cg.Repository.init(args.path) if args.init else cg.Repository(args.path)
        server = repo.serve(args.host, args.port, token=token, read_token=read_token)
    except cg.ChronographError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(server.url, flush=True)
    if token is None and read_token is None:
        note = f"no token (set {TOKEN_VARIABLE} to require one)"
    else:
        note = "a token is required"
        if read_token is not None:
            note += ", and nobody can write" if token is None else "; another one allows reading only"
    print(f"serving {repo.path} ({note}); press Ctrl+C to stop", file=sys.stderr, flush=True)
    try:
        server.wait()
    except KeyboardInterrupt:
        print("stopping: completing the requests in progress", file=sys.stderr, flush=True)
    finally:
        # Stop accepting, then let the requests being executed finish their ref updates (and
        # release their lock files) before the process exits.
        drained = server.drain(DRAIN_SECONDS)
    if not drained:
        print(
            f"error: requests still in progress after {DRAIN_SECONDS:g} seconds were abandoned",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
