"""Command line tools for repositories and graphs in files."""

from __future__ import annotations

import argparse
import errno
import json
import os
import signal
import stat
import sys
import time
import traceback
from collections.abc import Callable, Sequence
from contextlib import suppress
from pathlib import Path
from typing import Any, NoReturn

import chronograph as cg
from chronograph import _files, rdf, shacl
from chronograph._interop import _write_atomically
from chronograph._serve import TOKEN_VARIABLE, Failed, secret, serve

#: Seconds a client waits for a server unless ``--timeout`` says something else.
HTTP_SECONDS = 30.0

#: The exit status of ``merge`` for a failure. Git takes up to 128 for a number of conflicts.
MERGE_FAILED = 129

#: The exit statuses of exceptions: that of the first line that fits. ``Failed`` brings its own.
_STATUSES: tuple[tuple[tuple[type[BaseException], ...], int], ...] = (
    ((cg.RefConflictError, cg.NotFastForwardError, cg.PushRejectedError, cg.SnapshotFormatError), 1),
    ((ValueError, OverflowError), 2),
    ((cg.ChronographError, OSError), 1),
)

#: What the commands print of a report as JSON.
_FIELDS: dict[type, tuple[str, ...]] = {
    cg.GcReport: (
        "reachable",
        "recent",
        "left_in_packs",
        "removed",
        "freed_bytes",
        "loose",
        "temporary_files",
        "dry_run",
    ),
    cg.PackReport: ("packed", "joined", "packs", "left"),
    cg.VerifyReport: ("ok", "intact", "missing", "damaged", "refs", "damaged_refs", "files"),
}

#: With so many commits in files of their own, ``gc`` says that ``pack`` would help.
_MANY_FILES = 10_000

#: The seconds between two lines that say how far a command is.
_PROGRESS_SECONDS = 5.0


class _Parser(argparse.ArgumentParser):
    """Exits with the status ``failure`` if the arguments are wrong."""

    failure = 2

    def print_help(self, file: Any = None) -> None:
        if file is None or file is sys.stdout:
            _print(self.format_help().encode())
        else:
            super().print_help(file)

    def error(self, message: str) -> NoReturn:
        self.print_usage(sys.stderr)
        self.exit(self.failure, f"{self.prog}: error: {message}\n")


def _reading(files: str) -> _Parser:
    """The options that say how to read ``files``."""
    reading = _Parser(add_help=False)
    reading.add_argument(
        "--format", metavar="NAME", help=f"the format of {files}, if the name does not tell: turtle, ntriples, ..."
    )
    reading.add_argument("--base", metavar="IRI", dest="iri", help=f"the base of relative IRIs in {files}")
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
    return reading


def _add_shapes(command: argparse.ArgumentParser, help_text: str) -> None:
    command.add_argument("--shapes", metavar="FILE", help=f"an RDF document with SHACL shapes: {help_text}")
    command.add_argument(
        "--shapes-import",
        metavar="IRI=FILE",
        action="append",
        default=[],
        help=(
            "the graph that the shapes import by this IRI with owl:imports, because nothing is fetched. The last = "
            "ends the IRI. May be repeated"
        ),
    )


def _parser() -> argparse.ArgumentParser:
    parser = _Parser(
        prog="python -m chronograph",
        description="Chronograph command line tools.",
    )
    parser.set_defaults(failure=None)
    commands = parser.add_subparsers(dest="command", required=True)
    server = commands.add_parser(
        "serve",
        parents=[_reading("the file of --shapes")],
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
    server.add_argument("path", metavar="REPO", help="the repository directory")
    server.add_argument("--host", default="127.0.0.1", help="address to listen on (default: %(default)s)")
    server.add_argument("--port", type=int, default=0, help="port to listen on (default: a free port)")
    server.add_argument("--init", action="store_true", help="create the repository if it does not exist")
    tokens = server.add_mutually_exclusive_group()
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
    server.add_argument(
        "--read-token-env",
        metavar="NAME",
        help="environment variable holding a second token, which allows reading only; it must be set. "
        "Without another token nobody can write",
    )
    server.add_argument(
        "--user-token-env",
        metavar="USER=VARIABLE",
        action="append",
        default=[],
        help="environment variable holding the token of one user, which allows reading and writing; it must be set. "
        "What the server tells of a push names the user. Can be given several times",
    )
    _add_shapes(
        server,
        "refuse every push of a graph that does not conform to them, to whatever ref. The files are read once, at "
        "the start",
    )
    server.set_defaults(run=serve)
    gc = commands.add_parser(
        "gc",
        help="delete the commits that no ref reaches",
        description=(
            "Delete the commits that no ref of a repository reaches, for example those of deleted refs, and the "
            "temporary files of interrupted writers. The repository can be in use meanwhile."
        ),
    )
    gc.set_defaults(run=_gc)
    gc.add_argument("path", metavar="REPO", help="the repository directory")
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
        metavar="REF-or-COMMIT",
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
    pack.set_defaults(run=_pack)
    pack.add_argument("path", metavar="REPO", help="the repository directory")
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
    http.add_argument("--timeout", type=float, metavar="SECONDS", help=f"HTTP timeout (default: {HTTP_SECONDS:g})")
    http.add_argument(
        "--ca-file",
        metavar="FILE",
        help="for https:// URLs: trust the certificate authorities in this PEM file, and no others",
    )
    http.add_argument(
        "--cert",
        metavar="FILE",
        help="for https:// URLs: the certificate of the client (PEM), with those between it and the authority",
    )
    http.add_argument("--key", metavar="FILE", help="the private key of --cert (PEM), if it is not in that file")
    repair = commands.add_parser(
        "repair",
        parents=[http],
        help="put back commits that are missing or damaged",
        description=(
            "Put back the commits that verify finds missing or damaged, as far as another repository has them. "
            "Prints what was mended and what is still wrong. The exit status is 1 if there is something."
        ),
    )
    for command, run in ((verify, _verify), (repair, _repair)):
        command.set_defaults(run=run)
        command.add_argument("path", metavar="REPO", help="the repository directory")
        command.add_argument("--json", action="store_true", help="print the report as a JSON object")
    verify.add_argument(
        "--commit", metavar="REF-or-COMMIT", help="check this commit and its history, not those of the refs"
    )
    verify.add_argument(
        "--unreachable",
        action="store_true",
        help="check every commit that is stored, also those that no ref reaches: one that is damaged can keep gc "
        "from its work",
    )
    repair.add_argument(
        "remote", metavar="SOURCE", help="the path or the http:// or https:// URL of the other repository"
    )
    reading = _reading("the files")
    output = _Parser(add_help=False)
    output.add_argument("--json", action="store_true", help="write one JSON object per line")
    for name, run, help_text in (
        ("clone", _clone, "copy all refs from a path or an http:// or https:// URL"),
        ("push", _transfer, "fast-forward remote refs (default: all local refs)"),
        ("fetch", _transfer, "copy commits without moving refs (default: all remote refs)"),
        ("pull", _transfer, "fetch and fast-forward one local ref"),
    ):
        command = commands.add_parser(name, parents=[output, http], help=help_text, allow_abbrev=False)
        command.set_defaults(run=run)
        if name == "clone":
            command.add_argument("remote", metavar="FROM")
            command.add_argument("path", metavar="TO")
        else:
            command.add_argument("path", metavar="REPO")
            command.add_argument("remote", metavar="REMOTE")
            command.add_argument("refs", metavar="REF", nargs=1 if name == "pull" else "*")
    for name, run, help_text in (
        ("init", _init, "create or open a repository"),
        ("refs", _refs, "list refs and their commits"),
        ("log", _log, "list commits newest first"),
        ("show", _show, "show the size or content of a version"),
        ("branch", _branch, "create or delete a ref"),
        ("compact", _compact, "shorten a history, changing all commit IDs"),
        ("import", _import, "commit the difference from a snapshot or RDF file"),
        ("export", _export, "write a snapshot or RDF file"),
    ):
        parents = [output, reading] if name == "import" else [output]
        command = commands.add_parser(name, parents=parents, help=help_text, allow_abbrev=False)
        command.set_defaults(run=run)
        command.add_argument("path", metavar="REPO")
        if name in ("log", "show", "export"):
            command.add_argument("revision", metavar="REF-or-COMMIT")
        if name == "log":
            command.add_argument("--limit", type=int, default=sys.maxsize, metavar="N")
            command.add_argument("--after", metavar="REF-or-COMMIT", help="continue after this commit")
        elif name == "show":
            command.add_argument("--text", action="store_true", help="print the snapshot as text")
        elif name == "branch":
            command.add_argument("name", metavar="NAME")
            command.add_argument("commit", nargs="?", metavar="COMMIT", help="start at this commit (default: main)")
            command.add_argument("--delete", action="store_true")
        elif name in ("compact", "import", "export"):
            if name != "export":
                command.add_argument("ref", metavar="REF")
            if name == "compact":
                command.add_argument("--keep-last", type=int, default=0, metavar="N")
                command.add_argument("--yes", action="store_true", help="confirm changing all commit IDs")
            else:
                command.add_argument("file", metavar="FILE")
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
    text.set_defaults(run=_text, failure=2)
    style = text.add_mutually_exclusive_group()
    style.add_argument("--compact", action="store_true", help="shorten IRIs with the prefixes of the file")
    style.add_argument("--context", action="store_true", help="write JSON-LD with the top-level context of the file")
    text.add_argument("file", metavar="FILE")
    diff = commands.add_parser(
        "diff",
        parents=[reading, output],
        help="compare two files or two repository versions",
        description=(
            "Compare OLD NEW or REPO OLD NEW, with - for removals and + for additions. The exit status is 0 if the "
            "graphs are equal, 1 if they are not, and 2 if there was a problem."
        ),
    )
    diff.set_defaults(run=_diff, failure=2)
    diff.add_argument("repo", nargs="?", metavar="REPO")
    diff.add_argument("old", metavar="OLD")
    diff.add_argument("new", metavar="NEW")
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
    merge.set_defaults(run=_merge, failure=MERGE_FAILED)
    merge.add_argument("current", metavar="CURRENT")
    merge.add_argument("before", metavar="BASE")
    merge.add_argument("other", metavar="OTHER")
    merge.add_argument("-p", "--stdout", action="store_true", help="print the result instead of writing it to CURRENT")
    sides = merge.add_mutually_exclusive_group()
    for side, what in (
        ("ours", "take the version of CURRENT for what is in conflict"),
        ("theirs", "take the version of OTHER for what is in conflict"),
        ("union", "take the values of both sides, where both have replaced a value of a property"),
    ):
        sides.add_argument(f"--{side}", dest="favor", action="store_const", const=side, help=what)
    _add_shapes(merge, "a violation that is new with the merge counts as a conflict. Snapshot files must hold RDF then")
    merge.add_argument(
        "--path", metavar="NAME", help="the name of the file for messages and to tell its format, %%P in Git"
    )
    return parser


def _count(n: int, what: str) -> str:
    return f"{n} {what}" if n == 1 else f"{n} {what}s"


def _fields(report: object) -> dict[str, object]:
    return {field: getattr(report, field) for field in _FIELDS[type(report)]}


def _progress(what: str) -> Callable[[int], None] | None:
    """Writes how far a command is, every few seconds and only for somebody who looks at it."""
    if sys.stderr is None or not sys.stderr.isatty():
        return None
    last = time.monotonic()

    def tell(commits: int) -> None:
        nonlocal last
        now = time.monotonic()
        if now - last >= _PROGRESS_SECONDS:
            last = now
            print(f"{what} {_count(commits, 'commit')} so far", file=sys.stderr, flush=True)

    return tell


def _gc(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    report = repo.gc(
        keep_commits=[_resolve(repo, revision) for revision in args.keep],
        min_age_seconds=args.min_age,
        dry_run=args.dry_run,
        progress=_progress("read"),
    )
    if args.json:
        print(json.dumps(_fields(report)))
        return 0
    left = f", {_count(report.left_in_packs, 'commit')} left in packs" if report.left_in_packs else ""
    deleted, kept = ("would delete", "would keep") if report.dry_run else ("deleted", "kept")
    print(
        f"{deleted} {_count(len(report.removed), 'commit')} ({_count(report.freed_bytes, 'byte')}) and "
        f"{_count(report.temporary_files, 'temporary file')}; {kept} "
        f"{_count(report.reachable, 'reachable commit')} and {_count(report.recent, 'recent one')}{left}"
    )
    if report.loose >= _MANY_FILES:
        print(f"{_count(report.loose, 'commit')} in files of their own: run `pack` to make everything faster")
    return 0


def _pack(args: argparse.Namespace) -> int:
    report = cg.Repository(args.path).pack(min_age_seconds=args.min_age, progress=_progress("packed"))
    if args.json:
        print(json.dumps(_fields(report)))
        return 0
    left = f"; {_count(report.left, 'file')} could not be deleted, the next run tries again" if report.left else ""
    print(
        f"packed {_count(report.packed, 'commit')} and joined {_count(report.joined, 'pack')}; "
        f"{_count(report.packs, 'pack')} now{left}"
    )
    return 0


def _verify(args: argparse.Namespace) -> int:
    if args.commit is not None and args.unreachable:
        raise Failed("--commit and --unreachable exclude each other")
    repo = cg.Repository(args.path)
    commit = None if args.commit is None else _resolve(repo, args.commit)
    return _verified(args, repo.verify(commit_id=commit, unreachable=args.unreachable, progress=_progress("looked at")))


def _repair(args: argparse.Namespace) -> int:
    done = cg.Repository(args.path).repair(_remote(args), progress=_progress("looked at"))
    return _verified(args, done.left, done)


def _verified(args: argparse.Namespace, report: cg.VerifyReport, repaired: cg.RepairReport | None = None) -> int:
    fields: dict[str, object] = {}
    lines = []
    if repaired is not None:
        fields |= {"mended": repaired.mended, "mended_files": repaired.files}
        lines += [f"mended {name}" for name in (*repaired.mended, *repaired.files)]
    fields |= _fields(report)
    lines += [f"missing {commit}" for commit in report.missing]
    lines += [f"damaged {commit} {why}" for commit, why in report.damaged.items()]
    lines += [f"damaged ref {name} {why}" for name, why in report.damaged_refs.items()]
    lines += [f"damaged {name} {why}" for name, why in report.files.items()]
    lines += [f"ref {name} {' '.join(commits)}" for name, commits in report.refs.items()]
    files = f", {_count(len(report.damaged_refs), 'damaged ref')}" if report.damaged_refs else ""
    files += f", {_count(len(report.files), 'damaged file')} besides" if report.files else ""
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
    raise Failed(f"no such ref: {revision}", 1)


def _branch(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    if args.delete:
        expected = repo.get_ref(args.name) if args.commit is None else _resolve(repo, args.commit)
        if expected is None:
            raise Failed(f"no such ref: {args.name}", 1)
        repo.update_ref(args.name, None, expected=expected)
        _emit(args, f"deleted {args.name} {expected}", name=args.name, commit_id=expected, deleted=True)
    else:
        if repo.get_ref(args.name) is not None:
            raise Failed(f'ref "{args.name}" exists already', 1)
        commit = _resolve(repo, "main" if args.commit is None else args.commit)
        repo.update_ref(args.name, commit, expected=None)
        _emit(args, f"{args.name} {commit}", name=args.name, commit_id=commit, deleted=False)
    return 0


def _export(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    graph = repo.load(_resolve(repo, args.revision))
    path = Path(args.file)
    fmt = args.format or _files._FORMATS.get(path.suffix.lower())
    if fmt is None:
        raise Failed(f"cannot tell the format of {path}; use --format")
    if fmt == "snapshot":
        cg.save(graph, path)
    else:
        _write_atomically(path, rdf.serialize(graph, fmt).encode())
    _emit(args, f"{graph.commit_id} {path}", commit_id=graph.commit_id, file=str(path))
    return 0


def _remote(args: argparse.Namespace) -> cg.Repository | cg.RemoteRepository:
    files = {"--ca-file": args.ca_file, "--cert": args.cert, "--key": args.key}
    for option, file in files.items():
        if file is None:
            continue
        if not args.remote.startswith("https://"):
            raise Failed(f"{option} is for https:// URLs, not for {args.remote}")
        if not file:
            raise Failed(f"{option} must not be empty")
    if args.key is not None and args.cert is None:
        raise Failed("--key is for the certificate of --cert")
    if "://" not in args.remote:
        for option, value in (("--timeout", args.timeout), ("--token-env", args.token_env)):
            if value is not None:
                raise Failed(f"{option} is for http:// and https:// URLs, not for {args.remote}")
        return cg.Repository(args.remote)
    token = secret("--token-env", args.token_env, TOKEN_VARIABLE)
    context = None
    if any(files.values()):
        import ssl

        try:
            context = ssl.create_default_context(cafile=args.ca_file)
        except OSError as exc:
            raise Failed(f"--ca-file {args.ca_file}: {exc}") from exc
        if args.cert is not None:
            try:
                context.load_cert_chain(args.cert, args.key)
            except OSError as exc:
                key = "" if args.key is None else f" with --key {args.key}"
                raise Failed(f"--cert {args.cert}{key}: {exc}") from exc
    timeout = HTTP_SECONDS if args.timeout is None else args.timeout
    return cg.RemoteRepository(args.remote, token=token, timeout=timeout, context=context)


def _collision(exc: cg.InvalidValueError) -> Failed:
    """The failure of a transfer whose arguments are right: a name of the other repository cannot be a ref here, or
    the other way round, beside those that are there."""
    failed = Failed(exc, 1)
    for note in getattr(exc, "__notes__", ()):
        failed.add_note(note)
    return failed


def _clone(args: argparse.Namespace) -> int:
    remote, path = _remote(args), Path(args.path)
    is_new = not path.exists()
    try:
        repo = cg.Repository.clone_from(remote, path)
    except Exception as exc:
        if is_new and path.exists():
            exc.add_note(f"What was copied so far stays in {path}, and the same command goes on from there.")
        if isinstance(exc, cg.InvalidValueError):
            raise _collision(exc) from exc
        raise
    _emit(args, str(repo.path), path=str(repo.path))
    return 0


def _transfer(args: argparse.Namespace) -> int:
    remote = _remote(args)
    repo = cg.Repository(args.path)
    source = repo if args.command == "push" else remote
    for name in args.refs:
        repo.get_ref(name)  # An invalid name is a wrong argument.
    for name in args.refs or sorted(source.refs()):
        try:
            commit = getattr(repo, args.command)(remote, name)
        except cg.InvalidValueError as exc:
            raise _collision(exc) from exc
        _emit(args, f"{name} {commit}", name=name, commit_id=commit)
    return 0


def _init(args: argparse.Namespace) -> int:
    repo = cg.Repository.init(args.path)
    _emit(args, str(repo.path), path=str(repo.path))
    return 0


def _refs(args: argparse.Namespace) -> int:
    for name, commit in sorted(cg.Repository(args.path).refs().items()):
        _emit(args, f"{name} {commit}", name=name, commit_id=commit)
    return 0


def _log(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    after = None if args.after is None else _resolve(repo, args.after)
    for info in repo.log(_resolve(repo, args.revision), limit=args.limit, after=after):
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
    return 0


def _show(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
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
    return 0


def _compact(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
    if not args.yes:
        raise Failed("compact rewrites history and changes all commit IDs; pass --yes to confirm")
    short = repo.compact_ref(args.ref, keep_last=args.keep_last)
    _emit(args, f"{args.ref} {short.commit_id}", name=args.ref, commit_id=short.commit_id)
    return 0


def _import(args: argparse.Namespace) -> int:
    repo = cg.Repository(args.path)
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
    return 0


def _jsonld(args: argparse.Namespace, *formats: str | None) -> dict[str, Any]:
    """The options for the JSON-LD among files of these formats."""
    return _files.jsonld_options(formats, args.contexts, args.expand_context, args.iri)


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
    imports = _files.imports(args.shapes_import)
    if args.shapes is None and imports:
        raise cg.InvalidValueError("--shapes-import is for the shapes of --shapes")
    documents = [] if args.shapes is None else [Path(args.shapes), *imports.values()]
    kinds = [rdf._EXTENSIONS.get(path.suffix.lower()) for path in documents]
    options = _jsonld(args, ours.format, *kinds)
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


def _interrupted() -> int:
    """Ends as a program does that Ctrl+C has stopped: by the signal, so that a shell script stops, too."""
    if os.name == "posix":
        signal.signal(signal.SIGINT, signal.SIG_DFL)
        with suppress(OSError):
            sys.stdout.flush()
        os.kill(os.getpid(), signal.SIGINT)
    return 130


def main(argv: Sequence[str] | None = None) -> int:
    failure: int | None = None
    try:
        args = _parser().parse_args(argv)
        failure = args.failure
        status: int = args.run(args)
        return status
    except BrokenPipeError:
        _discard_stdout()
        return 0
    except KeyboardInterrupt:
        return _interrupted()
    except SystemExit:
        raise
    except BaseException as exc:  # a panic of the engine is no Exception
        found = (
            exc.status
            if isinstance(exc, Failed)
            else next((s for kinds, s in _STATUSES if isinstance(exc, kinds)), None)
        )
        message = str(exc)
        if failure is not None:
            # 1 means one conflict, or a difference, also where Python would exit with it.
            found = failure
            if not isinstance(exc, (Failed, cg.ChronographError, OSError)):
                traceback.print_exc()
                message = f"unexpected {type(exc).__name__}: {exc}"
        if found is None:
            raise
        print(f"error: {message}", *getattr(exc, "__notes__", ()), sep="\n", file=sys.stderr)
        return found


if __name__ == "__main__":
    sys.exit(main())
