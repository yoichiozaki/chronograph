"""Command line: ``python -m chronograph serve PATH`` serves a repository over HTTP."""

from __future__ import annotations

import argparse
import os
import sys
from collections.abc import Sequence

import chronograph as cg

#: Seconds an interrupted server waits for the requests it is executing (ref updates included).
DRAIN_SECONDS = 30.0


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
    serve.add_argument(
        "--token-env",
        default="CHRONOGRAPH_TOKEN",
        metavar="NAME",
        help="environment variable holding the token clients must send (default: %(default)s; "
        "unset or empty: no token)",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    if not 0 <= args.port <= 65535:
        print(f"error: --port must be between 0 and 65535, not {args.port}", file=sys.stderr)
        return 2
    token = os.environ.get(args.token_env) or None
    try:
        repo = cg.Repository.init(args.path) if args.init else cg.Repository(args.path)
        server = repo.serve(args.host, args.port, token=token)
    except cg.ChronographError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(server.url, flush=True)
    note = "a token is required" if token else f"no token (set {args.token_env} to require one)"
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
