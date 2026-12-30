"""Black-box tests of durable repositories in the installed package: content-addressed commit
IDs, store/load across handles and processes, compare-and-swap refs, publish, serializable
updates, transactions, replication, garbage collection, corruption detection and errors."""

from __future__ import annotations

import contextlib
import copy
import ctypes
import errno
import gc
import hashlib
import http.server
import io
import itertools
import json
import math
import os
import pathlib
import pickle
import random
import re
import shlex
import shutil
import signal
import socket
import socketserver
import ssl
import struct
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import types
import unittest
import urllib.error
import urllib.request
import weakref
from collections.abc import Callable, Iterable
from concurrent.futures import ThreadPoolExecutor
from typing import Any
from unittest import mock

import chronograph as cg
from _interpreter import others_run_during
from chronograph import __main__ as command_line
from chronograph import _native, _serve, rdf, shacl, sparql

# Child processes write UTF-8, whatever the locale and the mode of this process: an isolated
# interpreter (``-I``) does not even see PYTHONUTF8.
PYTHON = [sys.executable, "-X", "utf8"]


def history(seed: int, commits: int = 25) -> list[cg.Snapshot]:
    """A random linear history with attributes and occasional timestamps."""
    rng = random.Random(seed)
    g = cg.Graph(directed=seed % 2 == 0)
    ids = ["a", "b", "c", "d", "e"]
    out = []
    clock = 0
    for i in range(commits):
        for _ in range(1 + rng.randrange(4)):
            u, v = rng.choice(ids), rng.choice(ids)
            op = rng.randrange(6)
            try:
                if op == 0:
                    g.add_node(u, {"n": rng.randrange(3)})
                elif op == 1:
                    g.remove_node(u)
                elif op == 2:
                    g.add_edge(u, v, rng.randrange(1, 5), {"tag": rng.choice(["x", "y"])})
                elif op == 3:
                    g.remove_edge(u, v)
                elif op == 4:
                    g.set_node_attr(u, "n", [rng.random(), None, {"k": "v"}])
                else:
                    g.set_weight(u, v, rng.randrange(9))
            except (KeyError, ValueError):
                pass
        if rng.random() < 0.5:
            clock += rng.randrange(3)
            out.append(g.commit(f"c{i}", timestamp=clock))
        else:
            out.append(g.commit(f"c{i}"))
    return out


def same_content(a: cg.Snapshot, b: cg.Snapshot) -> bool:
    return (
        a.content_digest() == b.content_digest()
        and a.message == b.message
        and a.timestamp == b.timestamp
        and a.commit_id == b.commit_id
    )


def counter(snapshot: cg.Snapshot) -> int:
    value = snapshot.node_attr("counter", "value", 0)
    assert isinstance(value, int)
    return value


def increment(tip: cg.Snapshot | None) -> cg.Snapshot:
    assert tip is not None
    g = tip.branch()
    g.set_node_attr("counter", "value", counter(tip) + 1)
    return g.commit("increment")


def varint(n: int) -> bytes:
    out = bytearray()
    while True:
        byte = n & 0x7F
        n >>= 7
        if n:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def zigzag(n: int) -> int:
    return 2 * n if n >= 0 else -2 * n - 1


def text(s: str) -> bytes:
    data = s.encode("utf-8")
    return varint(len(data)) + data


def value(v: object) -> bytes:
    """An attribute value as documented in docs/format.md."""
    if v is None:
        return b"\x00"
    if v is False:
        return b"\x01"
    if v is True:
        return b"\x02"
    if isinstance(v, int):
        return b"\x03" + varint(zigzag(v))
    if isinstance(v, float):
        return b"\x04" + struct.pack("<d", v)
    if isinstance(v, str):
        return b"\x05" + text(v)
    if isinstance(v, list):
        return b"\x06" + varint(len(v)) + b"".join(value(x) for x in v)
    assert isinstance(v, dict)
    items = sorted(v.items(), key=lambda kv: kv[0].encode("utf-8"))
    return b"\x07" + varint(len(items)) + b"".join(text(k) + value(x) for k, x in items)


def option(v: object) -> bytes:
    return b"\x00" if v is None else b"\x01" + value(v)


def commit_object(s: cg.Snapshot, merged: cg.Snapshot | None = None) -> bytes:
    """The commit object of ``s``, which merged ``merged``, encoded independently from the documentation."""
    parent = s.parent()
    out = b"CHRCOMIT" + struct.pack("<H", 1 if merged is None else 2)
    if parent is None:
        out += b"\x00"
    elif merged is None:
        out += b"\x01" + bytes.fromhex(parent.commit_id)
    else:
        out += b"\x02" + bytes.fromhex(parent.commit_id) + bytes.fromhex(merged.commit_id)
    out += text(s.message)
    out += b"\x00" if s.timestamp is None else b"\x01" + varint(zigzag(s.timestamp))
    if parent is None:
        data = s.to_bytes()
        return out + varint(len(data)) + data
    d = cg.diff(parent, s)
    for nodes in (d.added_nodes, d.removed_nodes):
        out += varint(len(nodes)) + b"".join(text(n) for n in nodes)
    for edges in (d.added_edges, d.removed_edges):
        out += varint(len(edges)) + b"".join(text(u) + text(v) + varint(w) for u, v, w in edges)
    out += varint(len(d.weight_changes))
    out += b"".join(text(u) + text(v) + varint(a) + varint(b) for u, v, a, b in d.weight_changes)
    out += varint(len(d.node_attr_changes))
    out += b"".join(text(n) + text(k) + option(a) + option(b) for n, k, a, b in d.node_attr_changes)
    out += varint(len(d.edge_attr_changes))
    out += b"".join(text(u) + text(v) + text(k) + option(a) + option(b) for u, v, k, a, b in d.edge_attr_changes)
    return out


class RepoTest(unittest.TestCase):
    def setUp(self) -> None:
        self._dir = tempfile.TemporaryDirectory(prefix="chronograph-repo-")
        self.addCleanup(self._dir.cleanup)
        self.root = pathlib.Path(self._dir.name)

    def repo(self, name: str = "repo", **kwargs: float) -> cg.Repository:
        return cg.Repository.init(self.root / name, **kwargs)


class RepositoryCommands(RepoTest):
    def cli(self, *args: str, status: int = 0, errors: str = "strict") -> str:
        done = subprocess.run(
            [sys.executable, "-m", "chronograph", *args],
            cwd=self.root,
            env=dict(os.environ, PYTHONIOENCODING="ascii"),
            capture_output=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, status, done.stderr)
        self.assertNotIn(b"Traceback", done.stderr)
        return (done.stderr if status == 2 or (status and not done.stdout) else done.stdout).decode(errors=errors)

    def test_existing_branch_is_not_a_race(self) -> None:
        repo = self.repo()
        repo.publish("main", cg.Graph().commit(), base=None)
        self.cli("branch", "repo", "b1")
        self.assertEqual(self.cli("branch", "repo", "b1", status=1).strip(), 'error: ref "b1" exists already')

    def test_export_names_the_requested_file(self) -> None:
        self.repo().publish("main", rdf.parse("", "ntriples"), base=None)
        error = self.cli("export", "repo", "main", "nowhere/a.nt", status=1)
        self.assertIn("a.nt", error)
        self.assertNotIn(".chronograph-", error)

    def test_wrong_tokens_are_invalid_arguments(self) -> None:
        self.repo()
        same = ("--token-env", "SAME", "--read-token-env", "SAME")
        with mock.patch.dict(os.environ, BAD="with spaces", SAME="s3cret", CHRONOGRAPH_TOKEN="with spaces"):
            self.assertIn("visible ASCII", self.cli("serve", "repo", status=2))
            self.assertIn("visible ASCII", self.cli("serve", "repo", "--token-env", "BAD", status=2))
            self.assertIn("must differ", self.cli("serve", "repo", *same, status=2))
            self.assertIn("visible ASCII", self.cli("clone", "http://127.0.0.1:9", "copy", status=2))
            self.cli("serve", "gone", "--token-env", "SAME", status=1)

    def test_names_that_collide_are_no_wrong_arguments(self) -> None:
        for number, (theirs, ours) in enumerate({"MAIN": "main", "a": "a/b"}.items()):
            other, path = self.repo(f"other{number}"), f"mine{number}"
            other.publish(theirs, cg.Graph().commit("theirs"), base=None)
            self.repo(path).publish(ours, cg.Graph().commit("ours"), base=None)
            for command in (
                ("clone", str(other.path), path),
                ("pull", path, str(other.path), theirs),
                ("fetch", path, str(other.path), theirs),
                ("push", path, str(other.path)),
                ("push", path, str(other.path), ours),
            ):
                with self.subTest(command=command[0], theirs=theirs):
                    # (A fetch moves no ref.)
                    self.cli(*command, status=0 if command[0] == "fetch" else 1)
            self.cli("push", path, str(other.path), "no//name", status=2)

    def test_failed_ref_listing_does_not_create_clone(self) -> None:
        with self.repo().serve(token="required") as server, mock.patch.dict(os.environ, CHRONOGRAPH_TOKEN="wrong"):
            self.cli("clone", server.url, "copy", status=1)
        self.assertFalse((self.root / "copy").exists())

    def test_guide_session(self) -> None:
        (self.root / "in.nt").write_text('<urn:s> <urn:p> "Kyoto" .\n', encoding="utf-8")
        page = pathlib.Path(__file__).resolve().parents[2] / "docs" / "python-api.md"
        session = page.read_text(encoding="utf-8").split("### Repository commands", 1)[1].split("```bash")[1]
        for line in session.split("```")[0].strip().splitlines():
            with self.subTest(line=line):
                python, module, package, *args = shlex.split(line)
                self.assertEqual([python, module, package], ["python", "-m", "chronograph"])
                self.cli(*args)
        self.assertEqual((self.root / "out.nt").read_text(encoding="utf-8"), '<urn:s> <urn:p> "Kyoto" .\n')
        self.assertEqual(set(cg.Repository(self.root / "copy").refs()), {"main"})

    def test_inspect_and_change_refs(self) -> None:
        repo = self.repo()
        root = cg.Graph().commit("root")
        work = root.branch()
        work.add_node("京都")
        side = work.commit("side")
        tip = cg.merge(root.branch().commit("other"), side, "京都\nmerge", timestamp=42)
        repo.publish("main", tip, base=None)
        self.cli("branch", "repo", "--", "-side", side.commit_id)
        self.cli("branch", "repo", "--", "-side", root.commit_id, status=1)
        self.cli("branch", "--delete", "repo", "--", "-side", root.commit_id, status=1)
        self.assertEqual(repo.get_ref("-side"), side.commit_id)
        self.cli("branch", "repo", "same", "--", "-side")
        self.cli("branch", "--delete", "repo", "same", "--", "-side")
        self.assertIsNone(repo.get_ref("same"))
        self.assertEqual(json.loads(self.cli("show", "--json", "repo", "--", "-side"))["nodes"], 1)
        first, parent = self.cli("log", "repo", tip.commit_id, "--json", "--limit", "2").splitlines()
        self.assertEqual(json.loads(first)["merged"], side.commit_id)
        self.assertEqual(json.loads(first)["timestamp"], 42)
        self.assertEqual(json.loads(parent)["message"], "other")
        self.assertIn("京都", self.cli("log", "repo", "main"))
        self.assertEqual(self.cli("log", "repo", "main", "--limit", "0"), "")
        self.cli("log", "repo", "main", "--limit", "-1", status=2)
        self.assertIn("commit IDs", self.cli("compact", "repo", "main", status=2))
        self.cli("compact", "repo", "main", "--y", status=2)
        self.assertEqual(repo.get_ref("main"), tip.commit_id)
        self.cli("compact", "repo", "main", "--yes")
        self.assertIsNone(repo.checkout("main").parent())
        self.cli("branch", "--delete", "repo", "--", "-side")
        self.assertIsNone(repo.get_ref("-side"))
        self.cli("refs", "gone", status=1)
        self.assertFalse((self.root / "gone").exists())

    def test_log_resumes_after_the_last_commit(self) -> None:
        repo = self.repo()
        root = cg.Graph().commit()
        tip = cg.merge(root.branch().commit("left"), root.branch().commit("right"), "merge")
        repo.publish("main", tip, base=None)
        args = ("log", "repo", "main", "--json")
        page = self.cli(*args, "--limit", "2")
        last = json.loads(page.splitlines()[-1])["commit_id"]
        self.assertEqual(page + self.cli(*args, "--after", last), self.cli(*args))
        self.cli("branch", "repo", "page", last)
        self.assertEqual(self.cli(*args, "--after", "page"), self.cli(*args, "--after", last))

    def test_compact_keeps_recent_commits(self) -> None:
        repo = self.repo()
        repo.publish("main", history(4, 6)[-1], base=None)
        self.cli("compact", "repo", "main", "--yes", "--keep-last", "2")
        self.assertEqual(repo.checkout("main").depth, 2)

    def test_export_an_old_commit(self) -> None:
        repo = self.repo()
        line = history(4, 3)
        repo.publish("main", line[-1], base=None)
        self.cli("export", "repo", line[0].commit_id, "old.chrono")
        self.assertEqual((self.root / "old.chrono").read_bytes(), line[0].to_bytes())

    def test_import_skips_unchanged_content_unless_requested(self) -> None:
        repo = self.repo()
        path = self.root / "in.nt"
        path.write_text('<urn:s> <urn:p> "one" .\n', encoding="utf-8")
        args = ("import", "repo", "main", "in.nt")
        self.cli(*args)
        first = repo.checkout("main")
        path.write_text('# same graph\n<urn:s> <urn:p> "one" .\n', encoding="utf-8")
        self.assertIn("nothing changed", self.cli(*args))
        record = json.loads(self.cli(*args, "--json"))
        self.assertEqual(record, {"name": "main", "commit_id": first.commit_id, "changed": False})
        self.assertEqual(repo.get_ref("main"), first.commit_id)
        record = json.loads(self.cli(*args, "--allow-empty", "--message", "nightly", "--timestamp", "42", "--json"))
        tip = repo.checkout("main")
        self.assertTrue(record["changed"])
        self.assertEqual((tip.message, tip.timestamp, tip.depth), ("nightly", 42, 1))

    def test_import_overrides_snapshot_metadata(self) -> None:
        repo = self.repo()
        cg.save(cg.Graph().commit("original", timestamp=2), self.root / "in.chrono")
        args = ("import", "repo", "main", "in.chrono")
        self.cli(*args, "--message", "root", "--timestamp", "3")
        self.assertIn("nothing changed", self.cli(*args))
        tip = repo.checkout("main")
        self.assertEqual((tip.message, tip.timestamp, tip.depth), ("root", 3, 0))

    def test_import_export_and_diff(self) -> None:
        repo = self.repo()
        for name in ("a", "b"):
            (self.root / f"{name}.nt").write_text(f'<urn:s> <urn:p> "{name}" .\n', encoding="utf-8")
            self.cli("import", "repo", "main", f"{name}.nt")
            self.cli("export", "repo", "main", f"{name}.chrono")
        old = repo.checkout("main").parent()
        assert old is not None
        self.assertEqual(rdf.serialize(old, "ntriples"), '<urn:s> <urn:p> "a" .\n')
        self.assertEqual(self.cli("show", "repo", "main", "--text"), self.cli("text", "b.chrono"))
        self.assertEqual(
            self.cli("diff", "repo", old.commit_id, "main", status=1),
            self.cli("diff", "a.chrono", "b.chrono", status=1),
        )
        before = repo.get_ref("main")
        self.cli("import", "repo", "main", "a.chrono")
        tip = repo.checkout("main")
        parent = tip.parent()
        assert parent is not None
        self.assertEqual(parent.commit_id, before)
        self.assertEqual(tip.to_bytes(), old.to_bytes())
        dated = old.branch().commit("京都", timestamp=47)
        cg.save(dated, self.root / "dated.chrono")
        self.cli("import", "repo", "main", "dated.chrono", "--allow-empty")
        self.assertEqual(repo.checkout("main").to_bytes(), dated.to_bytes())

    def test_bad_document_does_not_empty_a_ref(self) -> None:
        repo = self.repo()
        tip = repo.publish("main", rdf.parse('<urn:s> <urn:p> "value" .', "ntriples"), base=None)
        (self.root / "empty.jsonld").touch()
        self.cli("import", "repo", "main", "empty.jsonld", status=2)
        (self.root / "bad.chrono").write_bytes(b"bad")
        self.cli("import", "repo", "main", "bad.chrono", status=2)
        self.assertEqual(repo.get_ref("main"), tip.commit_id)

    def test_damaged_repository_is_not_an_argument_error(self) -> None:
        repo = self.repo()
        tip = repo.publish("main", cg.Graph().commit(), base=None)
        object_file(repo, tip.commit_id).write_bytes(b"CHRC")
        for args in (
            ("log", "repo", "main"),
            ("show", "repo", "main"),
            ("export", "repo", "main", "out.chrono"),
            ("compact", "repo", "main", "--yes"),
            ("clone", "repo", "copy"),
            ("gc", "repo", "--dry-run"),
            ("verify", "repo"),
        ):
            with self.subTest(args=args):
                self.cli(*args, status=1)
        self.cli("diff", "repo", "main", "main", status=2)
        (repo.path / "refs" / "main").write_bytes(b"bad")
        self.cli("refs", "repo", status=1)

    def test_a_clone_that_fails_goes_on_later(self) -> None:
        repo = self.repo()
        base = repo.publish("main", cg.Graph().commit("base"), base=None)
        tip = repo.publish("side", base.branch().commit("next"), base=None)
        file = object_file(repo, tip.commit_id)
        whole = file.read_bytes()
        file.write_bytes(whole[:-1])
        for _ in range(2):
            error = self.cli("clone", "repo", "copy", status=1)
        self.assertNotIn("What was copied", error)  # The second one found something there.
        self.assertIn(base.commit_id, cg.Repository(self.root / "copy"))
        shutil.rmtree(self.root / "copy")
        error = self.cli("clone", "repo", "copy", status=1)
        self.assertIn("\nWhat was copied so far stays in copy, and the same command goes on from there.", error)
        file.write_bytes(whole)
        self.cli("clone", "repo", "copy")
        self.assertEqual(cg.Repository(self.root / "copy").refs(), repo.refs())

    def test_non_unicode_output_paths(self) -> None:
        if sys.platform == "darwin":
            name = "caf\u00e9"  # Every name is Unicode there.
        else:
            name = "\ud800" if os.name == "nt" else os.fsdecode(b"\xff")
        data = '<urn:s> <urn:p> "value" .\n'
        self.cli("init", name, errors="surrogateescape")
        repo = cg.Repository(self.root / name)
        repo.publish("main", rdf.parse(data, "ntriples"), base=None)
        self.cli("clone", name, name + "-copy", errors="surrogateescape")
        line = self.cli("export", name + "-copy", "main", name + ".nt", errors="surrogateescape")
        self.assertIn((r"\ud800" if os.name == "nt" else name) + ".nt", line)
        self.assertEqual((self.root / (name + ".nt")).read_text("utf-8"), data)

    def test_remote_commands_pass_the_http_timeout(self) -> None:
        repo = self.repo()
        with repo.serve() as server:
            for name in ("clone", "push", "fetch", "pull", "repair"):
                args = (server.url, "copy") if name == "clone" else ("repo", server.url, "main")
                if name == "repair":
                    args = ("repo", server.url)
                with self.subTest(name=name):
                    error = self.cli(name, *args, "--timeout", "-1", status=2)
                    self.assertNotIn("unrecognized", error)
                    self.assertIn("timeout", error)

    def test_options_of_http_are_no_options_of_paths(self) -> None:
        self.repo()
        for option, value in (("--timeout", "-3"), ("--timeout", "3"), ("--token-env", "PATH"), ("--token-env", "")):
            with self.subTest(option=option, value=value):
                error = self.cli("clone", "repo", "copy", option, value, status=2)
                self.assertIn(f"{option} is for http:// and https:// URLs, not for repo", error)
        self.assertFalse((self.root / "copy").exists())

    def test_reports_as_json_have_every_field(self) -> None:
        for report, fields in command_line._FIELDS.items():
            with self.subTest(report=report):
                self.assertEqual(set(fields), {name for name in dir(report) if not name.startswith("_")})
        # `repair` prints these, and `left` as `verify` does.
        names = {name for name in dir(cg.RepairReport) if not name.startswith("_")}
        self.assertEqual(names, {"mended", "files", "left"})

    def test_http(self) -> None:
        repo = self.repo()
        repo.publish("main", cg.Graph().commit(), base=None)
        with repo.serve(token="test") as server, mock.patch.dict(os.environ, CHRONOGRAPH_TOKEN="test"):
            with mock.patch.dict(os.environ, EMPTY=""):
                self.cli("clone", server.url, "copy", "--token-env", "EMPTY", status=2)
            self.cli("clone", server.url, "copy")
            old = repo.get_ref("main")
            with repo.transaction("main") as work:
                work.add_node("a")
            self.cli("fetch", "copy", server.url)
            copy = cg.Repository(self.root / "copy")
            self.assertEqual(copy.get_ref("main"), old)
            self.assertIn(repo.checkout("main").commit_id, copy)
            self.cli("pull", "copy", server.url, "main")
            self.cli("branch", "copy", "second")
            self.cli("push", "copy", server.url, "second", "--token-env", "CHRONOGRAPH_TOKEN")
            self.assertEqual(repo.get_ref("second"), repo.get_ref("main"))

    def test_verify_and_repair(self) -> None:
        repo = self.repo()
        line = history(3, 6)
        repo.publish("main", line[-1], base=None)
        repo.publish("old", line[1], base=None)
        copy = repo.clone_to(self.root / "copy")
        lost, cut = line[3].commit_id, line[1].commit_id
        self.assertEqual(self.cli("verify", "repo"), "6 intact commits, 0 missing, 0 damaged\n")
        object_file(repo, lost).unlink()
        object_file(repo, cut).write_bytes(b"CHRC")
        out = self.cli("verify", "repo", status=1).splitlines()
        self.assertEqual(out[0], f"missing {lost}")
        self.assertRegex(out[1], f"^damaged {cut} .")
        self.assertEqual(out[2:], [f"ref main {lost}", f"ref old {cut}", "2 intact commits, 1 missing, 1 damaged"])
        found = json.loads(self.cli("verify", "repo", "--json", "--commit", line[1].commit_id, status=1))
        self.assertEqual(
            (found["ok"], found["intact"], found["missing"], list(found["damaged"])), (False, 0, [], [cut])
        )
        self.cli("verify", "repo", "--commit", line[0].commit_id)
        self.assertIn(f"damaged {cut} ", self.cli("verify", "repo", "--commit", "old", status=1))
        self.assertIn("no such ref: new", self.cli("verify", "repo", "--commit", "new", status=1))
        self.cli("verify", "gone", status=1)
        self.cli("repair", "repo", "gone", status=1)

        # The copy lacks one of them, too, and a server has it.
        object_file(copy, cut).unlink()
        self.assertEqual(
            self.cli("repair", "repo", "copy", status=1).splitlines()[0],
            f"mended {lost}",
        )
        whole = self.repo("whole")
        whole.publish("other", line[-1], base=None)
        with whole.serve(token="test") as server, mock.patch.dict(os.environ, CHRONOGRAPH_TOKEN="test"):
            done = json.loads(self.cli("repair", "repo", server.url, "--json"))
        self.assertEqual((done["mended"], done["ok"], done["intact"], done["refs"]), ([cut], True, 6, {}))
        self.assertEqual(object_file(repo, cut).read_bytes(), object_file(whole, cut).read_bytes())

    def test_verify_rejects_conflicting_options_before_looking_up_refs(self) -> None:
        self.repo()
        error = self.cli("verify", "repo", "--commit", "missing", "--unreachable", status=2)
        self.assertIn("--commit", error)
        self.assertIn("--unreachable", error)

    def closed_pipe(self, *args: str) -> subprocess.CompletedProcess[bytes]:
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, "wb") as pipe:
            return subprocess.run(
                [sys.executable, "-m", "chronograph", *args],
                cwd=self.root,
                stdout=pipe,
                stderr=subprocess.PIPE,
                timeout=60,
            )

    def test_closed_pipe(self) -> None:
        repo = self.repo()
        repo.publish("main", cg.Graph().commit(), base=None)
        done = self.closed_pipe("refs", str(repo.path))
        self.assertEqual((done.returncode, done.stderr), (0, b""))

    def test_help_to_a_closed_pipe(self) -> None:
        done = self.closed_pipe("verify", "--help")
        self.assertEqual((done.returncode, done.stderr), (0, b""))

    def test_closed_pipe_preserves_differences_and_conflicts(self) -> None:
        for name in ("old", "ours", "theirs"):
            (self.root / f"{name}.nt").write_text(f'<urn:s> <urn:p> "{name}" .\n', encoding="utf-8")
        for args in (
            ("diff", "old.nt", "ours.nt"),
            ("diff", "--json", "old.nt", "ours.nt"),
            ("merge", "-p", "ours.nt", "old.nt", "theirs.nt"),
        ):
            with self.subTest(args=args):
                done = self.closed_pipe(*args)
                self.assertEqual(done.returncode, 1, done.stderr)
                self.assertNotIn(b"BrokenPipeError", done.stderr)


class CommitIds(RepoTest):
    def test_commit_ids_identify_whole_histories(self) -> None:
        for seed in range(6):
            with self.subTest(seed=seed):
                a, b = history(seed), history(seed)
                self.assertEqual([s.commit_id for s in a], [s.commit_id for s in b])
                self.assertEqual(len({s.commit_id for s in a}), len(a))
                for s in a:
                    self.assertRegex(s.commit_id, r"^[0-9a-f]{64}$")
        g = cg.Graph()
        g.add_node("x")
        one = g.commit("m")
        g2 = cg.Graph()
        g2.add_node("x")
        self.assertNotEqual(one.commit_id, g2.commit("other message").commit_id)
        g3 = cg.Graph()
        g3.add_node("x")
        self.assertNotEqual(one.commit_id, g3.commit("m", timestamp=1).commit_id)
        # The order of edits inside a commit does not matter; only the net changes do.
        x, y = cg.Graph(), cg.Graph()
        x.add_nodes(["a", "b"])
        y.add_node("b")
        y.add_node("a")
        self.assertEqual(x.commit("r").commit_id, y.commit("r").commit_id)
        x.add_edge("a", "b", 2, {"k": 1})
        x.add_node("tmp")
        y.add_edge("a", "b", 5)
        y.set_weight("a", "b", 2)
        y.set_edge_attr("a", "b", "k", 1)
        x.remove_node("tmp")
        self.assertEqual(x.commit("e").commit_id, y.commit("e").commit_id)

    def test_commit_ids_follow_the_documented_object_format(self) -> None:
        repo = self.repo()
        for seed in range(8):
            versions = history(seed)
            repo.store(versions[-1])
            for s in versions:
                with self.subTest(seed=seed, message=s.message):
                    data = commit_object(s)
                    self.assertEqual(hashlib.sha256(data).hexdigest(), s.commit_id)
                    stored = repo.path / "objects" / s.commit_id[:2] / s.commit_id[2:]
                    self.assertEqual(stored.read_bytes(), data)

    def test_commit_ids_are_equal_in_another_process(self) -> None:
        script = textwrap.dedent(
            """
            import sys
            sys.path[:0] = sys.argv[2:]
            from test_repository import history
            print(history(int(sys.argv[1]))[-1].commit_id)
            """
        )
        here = str(pathlib.Path(__file__).resolve().parent)
        out = subprocess.run(
            [*PYTHON, "-c", script, "3", here], capture_output=True, encoding="utf-8", check=True
        ).stdout.strip()
        self.assertEqual(out, history(3)[-1].commit_id)


class StoreAndLoad(RepoTest):
    def test_round_trip_across_handles(self) -> None:
        repo = self.repo()
        for seed in range(4):
            versions = history(seed)
            tip = versions[-1]
            self.assertEqual(repo.store(tip), tip.commit_id)
            self.assertIn(tip.commit_id, repo)
            for v in versions:
                self.assertIn(v.commit_id, repo)
            other = cg.Repository(repo.path)
            loaded = other.load(tip.commit_id)
            self.assertTrue(same_content(loaded, tip))
            self.assertEqual(len(loaded.history()), len(tip.history()))
            for v in versions[::5]:
                again = other.load(v.commit_id)
                self.assertTrue(same_content(again, v))
                self.assertTrue(again.is_ancestor_of(loaded))
            self.assertEqual(loaded.nodes(data=True), tip.nodes(data=True))
            self.assertEqual(loaded.edges(data=True), tip.edges(data=True))
            self.assertEqual([e[1:] for e in loaded.timeline()], [e[1:] for e in tip.timeline()])

    def test_loads_share_a_lineage_per_handle(self) -> None:
        repo = self.repo()
        base = history(7)[-1]
        a = base.branch()
        a.add_node("only-a")
        b = base.branch()
        b.add_node("only-b")
        ida, idb = repo.store(a.commit("a")), repo.store(b.commit("b"))
        fresh = cg.Repository(repo.path)
        la, lb = fresh.load(ida), fresh.load(idb)
        self.assertEqual(cg.common_ancestor(la, lb), la.parent_id)
        merged = cg.merge(la, lb, "merge")
        self.assertTrue(merged.has_node("only-a") and merged.has_node("only-b"))
        fresh.forget()
        self.assertRaises(cg.LineageError, cg.diff, la, fresh.load(idb))

    def test_independently_built_histories_load_on_one_lineage(self) -> None:
        repo = self.repo()
        r1 = cg.Graph().commit("root")
        r2 = cg.Graph().commit("root")
        w = r2.branch()
        w.add_node("A")
        child = w.commit("child")
        parent = child.parent()
        assert parent is not None
        self.assertEqual(r1.commit_id, parent.commit_id)
        self.assertFalse(r1.is_ancestor_of(child))
        repo.store(r1)
        repo.store(child)
        for attempt in range(2):
            root, tip = repo.load(r1.commit_id), repo.load(child.commit_id)
            self.assertTrue(root.is_ancestor_of(tip), attempt)
            self.assertEqual(cg.diff(root, tip).added_nodes, ["A"])
            repo.forget()
        # Simultaneous cold loads through one handle agree on one lineage.
        results: list[tuple[cg.Snapshot, cg.Snapshot]] = []

        def load(reverse: bool) -> None:
            ids = [r1.commit_id, child.commit_id]
            loaded = [repo.load(i) for i in (reversed(ids) if reverse else ids)]
            pair = (loaded[1], loaded[0]) if reverse else (loaded[0], loaded[1])
            results.append(pair)

        threads = [threading.Thread(target=load, args=(k % 2 == 1,)) for k in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(len(results), 4)
        for root, tip in results:
            self.assertEqual(root.version_id, results[0][0].version_id)
            self.assertEqual(tip.version_id, results[0][1].version_id)
            self.assertTrue(root.is_ancestor_of(tip))

    def test_log_and_ancestry(self) -> None:
        repo = self.repo()
        versions = history(2, commits=6)
        repo.store(versions[-1])
        log = repo.log(versions[-1].commit_id)
        self.assertEqual([c.commit_id for c in log], [v.commit_id for v in versions])
        self.assertEqual([c.message for c in log], [v.message for v in versions])
        self.assertEqual([c.timestamp for c in log], [v.timestamp for v in versions])
        self.assertIsNone(log[0].parent)
        self.assertEqual([c.parent for c in log[1:]], [c.commit_id for c in log[:-1]])
        self.assertEqual(log[0], repo.log(versions[0].commit_id)[0])
        self.assertIn("CommitInfo(commit_id=", repr(log[0]))
        self.assertTrue(repo.is_ancestor(versions[1].commit_id, versions[4].commit_id))
        self.assertFalse(repo.is_ancestor(versions[4].commit_id, versions[1].commit_id))


# The objects of a history, stored by a build that did not keep what a merge merged.
OLDER_OBJECTS = {
    "root": (
        "15409c4819db27a47fd2089758e1ba0b209e5cad04732af4b52c238cd2d1cc3f",
        "434852434f4d495401000004726f6f74010a2443485247524150480200060004726f6f740a020161016200010001016e030200fe8b"
        "fc62",
    ),
    "left": (
        "1be462f97696f6b60100a48b7bdb67c9fe3caca2751a525e19078163a4ecb87f",
        "434852434f4d495401000115409c4819db27a47fd2089758e1ba0b209e5cad04732af4b52c238cd2d1cc3f046c656674010e0000010161"
        "0162030000000101610162046b696e6400010504726f6164",
    ),
    "inner": (  # The merge of another commit on the root into "left".
        "dc38c5fd5f6ad5c2cc66400153a37642fbb4582ddd5d8d5b618c346914179867",
        "434852434f4d49540100011be462f97696f6b60100a48b7bdb67c9fe3caca2751a525e19078163a4ecb87f05696e6e6572011000000000"
        "000101620474616773000106030501780004000000000000f83f00",
    ),
    "third": (
        "2713bf0cd4ff465598a906d7a075af278a9c31986498a7a83a122c4ab4c1c7ed",
        "434852434f4d495401000115409c4819db27a47fd2089758e1ba0b209e5cad04732af4b52c238cd2d1cc3f057468697264000101630000"
        "00000000",
    ),
    "outer": (  # The merge of "inner" into "third".
        "e224f22672221c13e02859650582b28fee03c8bd09e77c85be8f51a844fa3f37",
        "434852434f4d49540100012713bf0cd4ff465598a906d7a075af278a9c31986498a7a83a122c4ab4c1c7ed056f75746572000000010161"
        "01620300000101620474616773000106030501780004000000000000f83f0101610162046b696e6400010504726f6164",
    ),
}


class Merges(RepoTest):
    def branches(self) -> tuple[cg.Snapshot, cg.Snapshot, cg.Snapshot]:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        base = g.commit("base")
        mine, other = base.branch(), base.branch()
        mine.add_edge("a", "b", 1)
        other.add_edge("b", "c", 1)
        return base, mine.commit("ours"), other.commit("theirs")

    def test_a_limited_log_lists_the_nearest_commits_first(self) -> None:
        _, ours, theirs = self.branches()
        repo = self.repo()
        tip = repo.store(cg.merge(ours, theirs, "merge"))
        self.assertEqual(repo.log(tip, limit=0), [])
        self.assertEqual([c.message for c in repo.log(tip, limit=2)], ["merge", "ours"])
        self.assertEqual([c.message for c in repo.log(tip, limit=10)], ["merge", "ours", "theirs", "base"])
        self.assertEqual([c.message for c in repo.log(tip, limit=None)], ["base", "ours", "theirs", "merge"])
        with self.assertRaises(cg.LimitExceededError):
            repo.log(tip, limit=-1)

    def test_log_pages_follow_both_sides_of_random_merges(self) -> None:
        rng = random.Random(954)
        repo = self.repo()
        for seed in range(10):
            root = cg.Graph().commit(f"root {seed}")
            versions = [root, root.branch().commit("first")]
            for i in range(30):
                a, b = rng.sample(versions, 2)
                if rng.random() < 0.5:
                    versions.append(cg.merge(a, b, f"merge {i}"))
                else:
                    versions.append(a.branch().commit(f"commit {i}"))
            tip = repo.store(cg.merge(versions[-1], versions[-2], "tip"))
            history = {c.commit_id: c for c in repo.log(tip)}
            order = [tip]
            for commit in order:
                info = history[commit]
                for link in (info.parent, info.merged):
                    if link is not None and link not in order:
                        order.append(link)
            expected = [history[c] for c in order]
            pages: list[cg.CommitInfo] = []
            after = None
            while len(pages) < len(expected):
                limit = rng.randint(1, 4)
                page = repo.log(tip, limit=limit, after=after)
                self.assertEqual(page, expected[len(pages) : len(pages) + limit])
                pages.extend(page)
                after = page[-1].commit_id
            self.assertEqual(pages, expected)
            self.assertEqual(repo.log(tip, after=after), [])
            self.assertEqual(repo.log(tip, after=tip), expected[1:])
            self.assertEqual(repo.log(tip, after=tip, limit=0), [])
            with self.assertRaises(cg.InvalidValueError):
                repo.log(versions[0].commit_id, after=tip)

    def test_merged_commits_can_be_reverted_after_a_reload(self) -> None:
        base, ours, theirs = self.branches()
        merged = cg.merge(ours, theirs, "merge")
        repo = self.repo()
        repo.publish("main", merged, base=None)
        with repo.serve() as server:
            remote = cg.RemoteRepository(server.url)
            copies = [repo.clone_to(self.root / "copy"), cg.Repository.clone_from(remote, self.root / "http")]
        undone = cg.revert(merged, theirs.version_id)
        self.assertEqual(undone.edges(), [("a", "b", 1)])
        for source in (repo, *copies):
            handle = cg.Repository(source.path)
            tip, side = handle.checkout("main"), handle.load(theirs.commit_id)
            self.assertTrue(same_content(cg.revert(tip, side.version_id), undone))
            log = handle.log(tip.commit_id)
            self.assertEqual([c.message for c in log], ["base", "ours", "theirs", "merge"])
            root = base.commit_id
            links = [(None, None), (root, None), (root, None), (ours.commit_id, theirs.commit_id)]
            self.assertEqual([(c.parent, c.merged) for c in log], links)
            self.assertIn(f"merged='{theirs.commit_id}'", repr(log[3]))
            self.assertIn("merged=None", repr(log[2]))
            self.assertNotEqual(log[3], handle.log(ours.commit_id)[-1])
            self.assertTrue(handle.is_ancestor(theirs.commit_id, tip.commit_id))
            self.assertFalse(handle.is_ancestor(theirs.commit_id, ours.commit_id))

    def test_merge_ids_follow_the_documented_object_format(self) -> None:
        merges = 0
        for seed in range(6):
            rng = random.Random(seed)
            repo = self.repo(f"format-{seed}")
            versions = history(seed, 5)
            merged: dict[str, cg.Snapshot] = {}
            for i in range(20):
                a, b = rng.choice(versions), rng.choice(versions)
                if rng.random() < 0.4:
                    g = a.branch()
                    g.add_node(f"n{i}", {"n": i})
                    versions.append(g.commit(f"commit {i}"))
                    continue
                with contextlib.suppress(cg.MergeConflictError):
                    versions.append(cg.merge(a, b, f"merge {i}", timestamp=rng.choice([None, 100 + i])))
                    merged[versions[-1].version_id] = b
            merges += len(merged)
            for s in versions:
                repo.store(s)
                data = commit_object(s, merged.get(s.version_id))
                self.assertEqual(hashlib.sha256(data).hexdigest(), s.commit_id)
                self.assertEqual(object_file(repo, s.commit_id).read_bytes(), data)
        self.assertGreater(merges, 30)

    def test_merges_stored_by_older_builds_still_load(self) -> None:
        repo = self.repo()
        ids = {}
        for message, (commit, data) in OLDER_OBJECTS.items():
            ids[message] = commit
            object_file(repo, commit).parent.mkdir(exist_ok=True)
            object_file(repo, commit).write_bytes(bytes.fromhex(data))
        repo.update_ref("main", ids["outer"], expected=None)
        repo.update_ref("side", ids["inner"], expected=None)
        self.assertEqual(repo.gc(min_age_seconds=0).removed, [])
        copy = repo.clone_to(self.root / "copy")
        for handle in (repo, copy):
            outer, inner = handle.checkout("main"), handle.checkout("side")
            self.assertEqual((outer.commit_id, inner.commit_id), (ids["outer"], ids["inner"]))
            self.assertEqual((outer.timestamp, inner.timestamp), (None, 8))
            self.assertEqual(outer.nodes(data=True), [("a", {"n": 1}), ("b", {"tags": ["x", None, 1.5]}), ("c", {})])
            self.assertEqual(outer.edges(data=True), [("a", "b", 3, {"kind": "road"})])
            # Nobody knows any more what the old merges brought in, but a new merge says so.
            log = handle.log(outer.commit_id)
            self.assertEqual([(c.message, c.merged) for c in log], [("root", None), ("third", None), ("outer", None)])
            left = handle.load(ids["left"]).version_id
            with self.assertRaises(cg.LineageError):
                cg.revert(outer, left)
            handle.publish("main", cg.merge(outer, inner, "again"), base=outer.commit_id)
            fresh = cg.Repository(handle.path)
            again = fresh.checkout("main")
            self.assertEqual(
                [c.message for c in fresh.log(again.commit_id)], ["root", "third", "outer", "left", "inner", "again"]
            )
            self.assertEqual(cg.revert(again, fresh.load(ids["left"]).version_id).edges(), [])

    def test_a_ref_can_move_to_a_merge_of_its_commit(self) -> None:
        _, ours, theirs = self.branches()
        here, there = self.repo("here"), self.repo("there")
        here.publish("main", ours, base=None)
        there.publish("main", theirs, base=None)
        with self.assertRaises(cg.NotFastForwardError):
            here.push(there, "main")
        fetched = here.load(here.fetch(there, "main"))
        merged = here.publish("main", cg.merge(here.checkout("main"), fetched), base=ours.commit_id)
        self.assertEqual(here.push(there, "main"), merged.commit_id)
        # What the tip holds through a merge is not replayed on it.
        late = theirs.branch()
        late.add_node("late")
        out = there.publish("main", late.commit("late"), base=theirs.commit_id)
        self.assertEqual([c.message for c in there.log(out.commit_id)], ["base", "ours", "theirs", "", "late"])


class Refs(RepoTest):
    def test_compare_and_swap(self) -> None:
        repo = self.repo()
        v = history(1, commits=3)
        for s in v:
            repo.store(s)
        repo.update_ref("main", v[0].commit_id, expected=None)
        with self.assertRaises(cg.RefConflictError) as caught:
            repo.update_ref("main", v[1].commit_id, expected=None)
        err = caught.exception
        self.assertEqual((err.name, err.expected, err.actual), ("main", None, v[0].commit_id))
        self.assertIn("main", str(err))
        repo.update_ref("main", v[1].commit_id, expected=v[0].commit_id)
        repo.update_ref("feature/x", v[2].commit_id, expected=None)
        self.assertEqual(repo.refs(), {"feature/x": v[2].commit_id, "main": v[1].commit_id})
        self.assertEqual(repo.get_ref("main"), v[1].commit_id)
        self.assertTrue(same_content(repo.checkout("feature/x"), v[2]))
        repo.update_ref("feature/x", None, expected=v[2].commit_id)
        self.assertIsNone(repo.get_ref("feature/x"))
        self.assertEqual(list(repo.refs()), ["main"])

    def test_deleted_nested_refs_free_their_prefix(self) -> None:
        repo = self.repo()
        tip = repo.store(history(4, commits=2)[-1])
        repo.update_ref("team/main", tip, expected=None)
        repo.update_ref("team/main", None, expected=tip)
        self.assertIsNone(repo.get_ref("team"))
        repo.update_ref("team", tip, expected=None)
        self.assertEqual(repo.refs(), {"team": tip})
        repo.update_ref("team", None, expected=tip)
        # A no-op deletion of an absent nested ref leaves the prefix usable too.
        repo.update_ref("crew/main", None, expected=None)
        self.assertFalse((repo.path / "refs" / "crew").exists())
        repo.update_ref("crew", tip, expected=None)
        # A live nested ref still prevents creating its prefix, and the other way round.
        repo.update_ref("ops/x", tip, expected=None)
        with self.assertRaises(cg.RepositoryError):
            repo.update_ref("ops", tip, expected=None)
        with self.assertRaises(cg.RepositoryError):
            repo.update_ref("crew/x", tip, expected=None)
        # Deleting the prefix, which is no ref, is a no-op that leaves the nested ref alone.
        self.assertIsNone(repo.get_ref("ops"))
        repo.update_ref("ops", None, expected=None)
        with self.assertRaises(cg.RefConflictError) as caught:
            repo.update_ref("ops", None, expected=tip)
        self.assertEqual((caught.exception.expected, caught.exception.actual), (tip, None))
        self.assertEqual(repo.refs(), {"crew": tip, "ops/x": tip})

    def test_what_a_crash_leaves_in_the_way_of_a_ref_is_named(self) -> None:
        repo, other = self.repo(lock_timeout=0), self.repo("other")
        g = cg.Graph()
        g.add_node("a")
        tip = other.publish("a", g.commit("v1"), base=None)
        self.assertEqual(repo.store(tip), tip.commit_id)
        refs = repo.path / "refs"
        (refs / "a").mkdir()
        lock, temporary = refs / "a" / "b.lock", refs / "a" / ".b.1.2.3.tmp"
        lock.write_text("1")
        temporary.write_text(tip.commit_id)
        with repo.serve() as server:
            remote = cg.RemoteRepository(server.url)
            # A writer may still be at work, so nobody claims that there is a ref.
            for name in ("a", "A"):
                with self.subTest(name), self.assertRaises(cg.RepositoryLockedError) as locked:
                    repo.update_ref(name, tip.commit_id, expected=None)
                self.assertTrue(str(locked.exception).startswith(f"{lock} is locked"), locked.exception)
            with self.assertRaises(cg.RepositoryLockedError) as locked:
                other.push(remote, "a")
            self.assertIn(f"refs/a/b.lock of {server.url} is locked", str(locked.exception))
            self.assertEqual(repo.refs(), {})
            lock.unlink()
            for push in (lambda: repo.publish("a", tip, base=None), lambda: other.push(remote, "a")):
                with self.assertRaisesRegex(cg.RepositoryError, r'while "a/\.b\.1\.2\.3\.tmp" exists .*garbage'):
                    push()
            self.assertEqual(repo.gc().temporary_files, 1)
            other.push(remote, "a")
        self.assertEqual(repo.refs(), {"a": tip.commit_id})
        # The lock of a ref keeps those below it from being created, but not from being moved.
        repo.update_ref("a", None, expected=tip.commit_id)
        repo.update_ref("a/b", tip.commit_id, expected=None)
        (refs / "a.lock").write_text("1")
        with self.assertRaisesRegex(cg.RepositoryLockedError, r"a\.lock is locked"):
            repo.update_ref("a/c", tip.commit_id, expected=None)
        repo.update_ref("a/b", None, expected=tip.commit_id)

    def test_names_that_differ_only_in_case_never_share_a_ref(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_node("a")
        v1 = repo.publish("main", g.commit("v1"), base=None)
        g.add_node("b")
        v2 = g.commit("v2")
        self.assertIsNone(repo.get_ref("MAIN"))
        with self.assertRaisesRegex(cg.InvalidValueError, '"MAIN" cannot be created: "main" exists'):
            repo.publish("MAIN", v2, base=None)
        with self.assertRaises(cg.RefConflictError):
            repo.update_ref("MAIN", None, expected=v1.commit_id)
        with self.assertRaises(cg.RefNotFoundError):
            repo.checkout("MAIN")
        self.assertEqual(repo.refs(), {"main": v1.commit_id})
        # A client sees the same rule and the same error.
        with repo.serve() as server:
            remote = cg.RemoteRepository(server.url)
            local = self.repo("local")
            local.publish("Main", v2, base=None)
            self.assertIsNone(remote.get_ref("Main"))
            with self.assertRaisesRegex(cg.InvalidValueError, '"Main" cannot be created: "main" exists'):
                local.push(remote, "Main")
        self.assertEqual(repo.refs(), {"main": v1.commit_id})

    def test_invalid_names_and_ids(self) -> None:
        repo = self.repo()
        for bad in ["", "a//b", ".hidden", "x.lock", "con", "a b", "..", "a/./b", "x" * 201, "ü"]:
            with self.subTest(name=bad), self.assertRaises(cg.InvalidValueError):
                repo.get_ref(bad)
        for bad_id in ["", "abc", "Z" * 64, "A" * 64]:
            with self.subTest(commit_id=bad_id), self.assertRaises(cg.InvalidValueError):
                repo.load(bad_id)
        self.assertNotIn("abc", repo)
        self.assertNotIn(42, repo)
        missing = "0" * 64
        with self.assertRaises(cg.CommitNotFoundError) as caught:
            repo.load(missing)
        self.assertEqual(caught.exception.commit_id, missing)
        self.assertIn(missing, str(caught.exception))
        with self.assertRaises(cg.CommitNotFoundError):
            repo.update_ref("main", missing, expected=None)
        with self.assertRaises(cg.RefNotFoundError) as ref_caught:
            repo.checkout("main")
        self.assertEqual(ref_caught.exception.name, "main")


class Publish(RepoTest):
    def test_publish_replays_on_a_moved_tip(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        root = repo.publish("main", g.commit("root"), base=None)
        other = cg.Repository(repo.path)
        mine = root.branch()
        mine.add_edge("a", "b", 2)
        theirs = other.checkout("main").branch()
        theirs.add_node("c", {"by": "theirs"})
        other.publish("main", theirs.commit("theirs"), base=root.commit_id)
        published = repo.publish("main", mine.commit("mine"), base=root.commit_id)
        self.assertEqual(repo.get_ref("main"), published.commit_id)
        self.assertTrue(published.has_edge("a", "b") and published.has_node("c"))
        self.assertEqual([m for _, m in published.history()], ["root", "theirs", "mine"])
        # Conflicting changes to the same element raise and leave the ref alone.
        x = repo.checkout("main").branch()
        y = other.checkout("main").branch()
        x.set_weight("a", "b", 5)
        y.set_weight("a", "b", 7)
        tip = repo.get_ref("main")
        other.publish("main", y.commit("y"), base=tip)
        moved = repo.get_ref("main")
        with self.assertRaises(cg.ReplayConflictError):
            repo.publish("main", x.commit("x"), base=tip)
        self.assertEqual(repo.get_ref("main"), moved)

    def test_a_slower_writer_can_let_its_times_move(self) -> None:
        for choice, timestamp in itertools.product(("move", "keep", None), (1001, 1003)):
            with self.subTest(times=choice, timestamp=timestamp):
                repo = cg.Repository.init(self.root / f"{choice}-{timestamp}")
                work = cg.Graph()
                work.add_nodes("abc")
                base = repo.publish("main", work.commit("start", timestamp=1000), base=None)
                slow = base.branch()
                slow.set_node_attr("a", "x", 1)
                first = slow.commit("first", timestamp=timestamp)
                slow.set_node_attr("b", "x", 2)
                second = slow.commit("second", timestamp=1005)
                with repo.transaction("main", message="fast", timestamp=1002) as g:
                    g.set_node_attr("c", "x", 3)
                fast = repo.checkout("main")
                options: Any = {} if choice is None else {"times": choice}

                def rebase() -> cg.Snapshot:
                    return cg.rebase(second, fast, **options)  # noqa: B023

                def publish() -> cg.Snapshot:
                    return repo.publish("main", second, base=base.commit_id, **options)  # noqa: B023

                for replay in (rebase, publish):
                    if timestamp > 1002 or choice == "move":
                        line = [(message, t) for _, t, message in replay().timeline()]
                        moved = max(timestamp, 1002)
                        self.assertEqual(line, [("start", 1000), ("fast", 1002), ("first", moved), ("second", 1005)])
                        continue
                    with self.assertRaises(cg.TimeOrderError) as caught:
                        replay()
                    e = caught.exception
                    self.assertEqual((e.version_id, e.timestamp, e.parent_time), (first.version_id, 1001, 1002))
                    self.assertIn(f"version {first.version_id} ", str(e))
                    self.assertIn("timestamp 1001 is earlier than 1002, the time of the parent", str(e))
                    self.assertEqual(repo.get_ref("main"), fast.commit_id)
                    again = pickle.loads(pickle.dumps(e))
                    self.assertEqual((again.version_id, str(again)), (e.version_id, str(e)))

    def test_transactions_with_clocks_of_their_own(self) -> None:
        path = self.root / "clocks"
        repo = cg.Repository.init(path)
        repo.publish("main", cg.Graph().commit("start", timestamp=0), base=None)
        asked: dict[str, int] = {}

        def write(writer: int) -> None:
            mine = cg.Repository(path)
            clock = random.Random(writer)
            for i in range(12):
                name = f"{writer}-{i}"
                asked[name] = 10 * i + clock.randrange(40)
                with mine.transaction("main", message=name, timestamp=asked[name], times="move") as g:
                    g.add_node(name)

        with ThreadPoolExecutor(4) as pool:
            list(pool.map(write, range(4)))
        tip = cg.Repository(path).checkout("main")
        self.assertEqual(set(tip.nodes()), set(asked))
        latest = 0
        for _, at, message in tip.timeline()[1:]:
            latest = max(latest, asked[message])
            self.assertEqual(at, latest, message)

        with self.assertRaises(cg.TimeOrderError) as caught, repo.transaction("main", timestamp=latest - 1) as g:
            g.add_node("late")
        self.assertIsNone(caught.exception.version_id)
        self.assertEqual(repo.get_ref("main"), tip.commit_id)
        with self.assertRaisesRegex(cg.InvalidValueError, "times must be 'keep' or 'move', not 'now'"):
            repo.transaction("main", times="now")  # type: ignore[arg-type]

    def test_two_writers_of_rdf_conflict_about_triples_only(self) -> None:
        repo = self.repo()
        doc = '<urn:x> <urn:p> "a", "b" . <urn:y> <urn:p> "c" .'
        root = repo.publish("main", rdf.parse(doc, "turtle"), base=None)

        def update(text: str) -> cg.Snapshot:
            work = root.branch()
            sparql.update(work, text)
            return work.commit()

        def publish(first: cg.Snapshot, second: cg.Snapshot, option: bool) -> cg.Snapshot:
            repo.publish("main", first, base=root.commit_id)
            return repo.publish("main", second, base=root.commit_id, implied_nodes=option)

        def transaction(first: cg.Snapshot, second: cg.Snapshot, option: bool) -> cg.Snapshot:
            change = repo.transaction("main", implied_nodes=option)
            with change as work:
                work.apply_diff(cg.diff(root, second))
                repo.publish("main", first, base=root.commit_id)  # somebody else is faster
            assert change.snapshot is not None
            return change.snapshot

        # Neither has taken the last triple of x, and one says something new about y, of which the other one
        # has taken the last triple.
        one = update('DELETE DATA { <urn:x> <urn:p> "a" . <urn:y> <urn:p> "c" }')
        two = update('DELETE DATA { <urn:x> <urn:p> "b" } ; INSERT DATA { <urn:y> <urn:q> "d" }')
        # Both have annotated the same triple.
        notes = [root.branch(), root.branch()]
        for i, work in enumerate(notes):
            work.set_parallel_edge("urn:x", '"a"', "urn:p", attrs={"urn:note": i})
        three, four = (work.commit() for work in notes)
        for write in (publish, transaction):
            for first, second in ((one, two), (two, one), (three, four)):
                with self.subTest(write=write.__name__, first=first.version_id):
                    with self.assertRaises(cg.ReplayConflictError) as caught:
                        write(first, second, False)
                    self.assertEqual(repo.get_ref("main"), first.commit_id)
                    repo.update_ref("main", root.commit_id, expected=first.commit_id)
                    if first is not three:
                        self.assertEqual([c.node for c in caught.exception.conflicts], ["urn:y"])
                        both = write(first, second, True)
                        self.assertEqual(rdf.serialize(both, "nt"), '<urn:y> <urn:q> "d" .\n')
                    else:
                        with self.assertRaises(cg.ReplayConflictError) as again:
                            write(first, second, True)
                        self.assertEqual(again.exception.conflicts, caught.exception.conflicts)
                        self.assertEqual([c.key for c in again.exception.conflicts], ["urn:p"])
                    repo.update_ref("main", root.commit_id, expected=repo.get_ref("main"))

    def test_merges_are_made_again_with_the_rule_that_made_them(self) -> None:
        """A repository does not store the option, and nobody has to pass it again."""

        def update(on: cg.Snapshot, text: str) -> cg.Snapshot:
            work = on.branch()
            sparql.update(work, text)
            return work.commit(text)

        repo = self.repo()
        root = repo.publish("main", rdf.parse('<urn:x> <urn:p> "a", "b" .', "turtle"), base=None)
        ours, theirs = (update(root, f'DELETE DATA {{ <urn:x> <urn:p> "{o}" }}') for o in "ab")
        merged = cg.merge(ours, theirs, "nothing is left", implied_nodes=True)
        self.assertEqual(merged.nodes(), [])
        tip = update(root, 'INSERT DATA { <urn:x> <urn:q> "c" }')
        repo.publish("main", tip, base=root.commit_id)
        store = repo.store(merged)
        ids = set()
        for version in (merged, cg.Repository(repo.path).load(store)):
            for option in (False, True):
                again = repo.publish("main", version, base=root.commit_id, implied_nodes=option)
                self.assertEqual(rdf.serialize(again, "nt"), '<urn:x> <urn:q> "c" .\n')
                self.assertEqual([c.merged for c in repo.log(again.commit_id)][-1], theirs.commit_id)
                ids.add(again.commit_id)
                repo.update_ref("main", tip.commit_id, expected=again.commit_id)
        self.assertEqual(len(ids), 1)

    def test_a_stale_publish_revives_nothing_that_its_base_held(self) -> None:
        repo = self.repo()

        def added(start: cg.Snapshot, node: str) -> cg.Snapshot:
            w = start.branch()
            w.add_node(node)
            return w.commit(f"add {node}")

        root = repo.publish("main", cg.Graph().commit("root"), base=None)
        # Two refs make the same commit on their own: one commit ID, two versions.
        repo.publish("draft", added(root, "b"), base=None)
        base = repo.publish("main", added(root, "b"), base=root.commit_id)
        current = repo.checkout("main")
        self.assertEqual(base.commit_id, current.commit_id)
        self.assertNotEqual(base.version_id, current.version_id)
        w = current.branch()
        w.remove_node("b")
        removed = repo.publish("main", w.commit("remove b"), base=base.commit_id)
        # A version of the base from another handle belongs to another lineage.
        elsewhere = cg.Repository(repo.path).load(base.commit_id)
        for start in (base, elsewhere):
            with self.subTest(start=start):
                merged = repo.publish("main", added(start, "c"), base=base.commit_id)
                self.assertEqual(merged.nodes(), ["c"])
                self.assertEqual([m for _, m in merged.history()], ["root", "add b", "remove b", "add c"])
                self.assertTrue(same_content(cg.Repository(repo.path).checkout("main"), merged))
                repo.update_ref("main", removed.commit_id, expected=merged.commit_id)

    def test_a_publish_does_not_undo_the_deletion_of_its_ref(self) -> None:
        repo = self.repo()
        other = cg.Repository(repo.path)
        base = repo.publish("staging", cg.from_edges([("a", "b")]), base=None)
        late = base.branch()
        late.add_node("c")
        in_flight = late.commit("in flight")
        other.update_ref("staging", None, expected=base.commit_id)
        with self.assertRaises(cg.RefConflictError) as caught:
            repo.publish("staging", in_flight, base=base.commit_id)
        err = caught.exception
        self.assertEqual((err.name, err.expected, err.actual), ("staging", base.commit_id, None))
        self.assertEqual(repo.refs(), {})
        # The same while a transaction is open.
        repo.update_ref("staging", base.commit_id, expected=None)
        with self.assertRaises(cg.RefConflictError) as caught, repo.transaction("staging") as g:
            g.add_node("c")
            other.update_ref("staging", None, expected=base.commit_id)
        self.assertEqual((caught.exception.expected, caught.exception.actual), (base.commit_id, None))
        self.assertEqual(repo.refs(), {})
        # Creating the ref again is a decision of its own.
        self.assertEqual(repo.publish("staging", in_flight, base=None).commit_id, in_flight.commit_id)
        self.assertEqual(repo.refs(), {"staging": in_flight.commit_id})

    def test_concurrent_threads_lose_no_publish(self) -> None:
        repo = self.repo()
        g = cg.Graph(directed=False)
        g.add_node("hub")
        repo.publish("main", g.commit("hub"), base=None)
        errors: list[BaseException] = []

        def worker(k: int) -> None:
            try:
                handle = cg.Repository(repo.path)
                for i in range(8):
                    tip_id = handle.get_ref("main")
                    assert tip_id is not None
                    w = handle.load(tip_id).branch()
                    w.add_node(f"t{k}-{i}")
                    w.add_edge("hub", f"t{k}-{i}", 1)
                    handle.publish("main", w.commit(f"t{k}-{i}"), base=tip_id)
            except BaseException as exc:
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(k,)) for k in range(5)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        tip = repo.checkout("main")
        self.assertEqual(tip.node_count, 1 + 5 * 8)
        self.assertEqual(len(tip.neighbors("hub")), 5 * 8)


class Update(RepoTest):
    def test_threads_never_lose_an_increment(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_node("counter")
        repo.publish("c", g.commit("start"), base=None)

        def worker() -> None:
            handle = cg.Repository(repo.path)
            for _ in range(10):
                handle.update("c", increment)

        threads = [threading.Thread(target=worker) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        tip = repo.checkout("c")
        self.assertEqual(counter(tip), 40)
        self.assertEqual(len(repo.log(tip.commit_id)), 41)

    def test_update_edge_cases(self) -> None:
        repo = self.repo()

        def create(tip: cg.Snapshot | None) -> cg.Snapshot:
            self.assertIsNone(tip)
            g = cg.Graph(directed=False)
            g.add_node("x")
            return g.commit("create", timestamp=10)

        created = repo.update("new", create)
        self.assertEqual(repo.get_ref("new"), created.commit_id)
        self.assertEqual(created.timestamp, 10)
        same = repo.update("new", lambda tip: tip)  # type: ignore[arg-type,return-value]
        self.assertEqual(same.commit_id, created.commit_id)
        self.assertEqual(len(repo.log(created.commit_id)), 1)

        class Stop(Exception):
            pass

        def stop(tip: cg.Snapshot | None) -> cg.Snapshot:
            raise Stop

        self.assertRaises(Stop, repo.update, "new", stop)
        with self.assertRaisesRegex(TypeError, "must return a Snapshot, not int"):
            repo.update("new", lambda tip: 3)  # type: ignore[arg-type,return-value]
        with self.assertRaises(cg.LineageError):
            repo.update("new", lambda tip: cg.Graph().commit())
        sibling = created.branch()
        sibling.add_node("y")
        sib = sibling.commit("sibling")
        later = repo.checkout("new").branch()
        later.add_node("z")
        repo.publish("new", later.commit("later"), base=created.commit_id)
        with self.assertRaises(cg.InvalidValueError):
            repo.update("new", lambda tip: sib)
        self.assertTrue(repo.checkout("new").has_node("z"))


class Transactions(RepoTest):
    def test_transaction_lifecycle(self) -> None:
        repo = self.repo()
        tx = repo.transaction("main", message="create", directed=False, timestamp=5)
        self.assertIn("ready", repr(tx))
        with tx as g:
            self.assertFalse(g.directed)
            g.add_nodes(["a", "b"])
            g.add_edge("a", "b", 3, {"kind": "road"})
        assert tx.snapshot is not None
        self.assertEqual(tx.name, "main")
        self.assertEqual(repo.get_ref("main"), tx.snapshot.commit_id)
        self.assertEqual((tx.snapshot.message, tx.snapshot.timestamp), ("create", 5))
        self.assertIn("committed", repr(tx))
        # No edit: nothing is written.
        with repo.transaction("main") as g:
            self.assertTrue(g.has_edge("b", "a"))
        self.assertEqual(len(repo.log(repo.get_ref("main") or "")), 1)
        # An edit counts, although it changes nothing.
        with repo.transaction("main", timestamp=5) as g:
            g.set_edge_attr("a", "b", "kind", "road")
            self.assertTrue(g.uncommitted)
        self.assertEqual(len(repo.log(repo.get_ref("main") or "")), 2)
        self.assertEqual(repo.checkout("main").content_digest(), tx.snapshot.content_digest())
        # An exception aborts without writing.
        aborted = repo.transaction("main", message="aborted")
        with self.assertRaises(KeyError), aborted as g:
            g.add_node("c")
            g.remove_node("missing")
        self.assertIsNone(aborted.snapshot)
        self.assertIn("aborted", repr(aborted))
        self.assertFalse(repo.checkout("main").has_node("c"))
        # Commits made inside the block are published as they are.
        inner = repo.transaction("main", message="unused")
        with inner as g:
            g.add_node("d")
            g.commit("inside")
        assert inner.snapshot is not None
        self.assertEqual(inner.snapshot.message, "inside")
        self.assertEqual(repo.get_ref("main"), inner.snapshot.commit_id)
        # A transaction is entered once; the kind of the graph must match an existing ref.
        with self.assertRaises(RuntimeError):
            tx.__enter__()
        directed = repo.transaction("main", directed=True)
        with self.assertRaisesRegex(cg.InvalidValueError, "an undirected graph, not a directed graph"), directed:
            pass
        multigraph = repo.transaction("main", directed=False, multigraph=True)
        with self.assertRaisesRegex(cg.InvalidValueError, "a simple graph, not a multigraph"), multigraph:
            pass
        with repo.transaction("main", directed=False, multigraph=False):
            pass
        with self.assertRaises(cg.InvalidValueError), repo.transaction("main", timestamp=1) as g:
            g.add_node("too-early")
        self.assertFalse(repo.checkout("main").has_node("too-early"))

    def test_a_transaction_begins_and_goes_on_with_rdf(self) -> None:
        repo = self.repo()
        for doc in ("<urn:a> <urn:p> <urn:b> .", '<urn:a> <urn:q> <urn:b> , "c" .'):
            change = repo.transaction("kg", multigraph=True, implied_nodes=True)
            with change as g:
                self.assertTrue(g.directed and g.multigraph)
                rdf.load_into(g, doc, "turtle")
            assert change.snapshot is not None
            self.assertEqual(change.snapshot.content_digest(), rdf.parse(doc, "turtle").content_digest())
        self.assertEqual(len(repo.log(repo.checkout("kg").commit_id)), 2)

    def test_untouched_transaction_on_a_missing_ref_writes_nothing(self) -> None:
        repo = self.repo()
        untouched = repo.transaction("new")
        with untouched:
            pass
        self.assertIsNone(repo.get_ref("new"))
        self.assertIsNone(untouched.snapshot)
        self.assertIn("committed", repr(untouched))
        self.assertEqual(list((repo.path / "objects").iterdir()), [])
        self.assertEqual(repo.refs(), {})
        # A read-only block on a missing ref writes nothing either.
        with repo.transaction("new") as g:
            self.assertEqual(g.node_count, 0)
        self.assertIsNone(repo.get_ref("new"))
        # An explicit commit creates the ref, even of an empty graph.
        explicit = repo.transaction("empty")
        with explicit as g:
            g.commit("empty root")
        assert explicit.snapshot is not None
        self.assertEqual(repo.get_ref("empty"), explicit.snapshot.commit_id)
        self.assertEqual(explicit.snapshot.message, "empty root")
        # Edits on a missing ref are published.
        edited = repo.transaction("new", message="created")
        with edited as g:
            g.add_node("x")
        assert edited.snapshot is not None
        self.assertEqual(repo.get_ref("new"), edited.snapshot.commit_id)
        # An untouched existing ref is left as it is.
        same = repo.transaction("new")
        with same:
            pass
        assert same.snapshot is not None
        self.assertEqual(same.snapshot.commit_id, edited.snapshot.commit_id)
        self.assertEqual(len(repo.log(edited.snapshot.commit_id)), 1)

    def test_processes_never_lose_updates(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_node("counter")
        repo.publish("main", g.commit("start"), base=None)
        script = textwrap.dedent(
            """
            import sys
            import chronograph as cg

            path, worker, rounds = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
            repo = cg.Repository(path)

            def increment(tip):
                g = tip.branch()
                g.set_node_attr("counter", "value", tip.node_attr("counter", "value", 0) + 1)
                return g.commit("increment")

            for i in range(rounds):
                repo.update("main", increment)
                with repo.transaction("main", message=f"w{worker}-{i}") as g:
                    g.add_node(f"w{worker}-{i}")
            """
        )
        workers, rounds = 4, 6
        procs = [
            subprocess.Popen(
                [*PYTHON, "-c", script, str(repo.path), str(w), str(rounds)],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                encoding="utf-8",
            )
            for w in range(workers)
        ]
        for p in procs:
            _, err = p.communicate(timeout=300)
            self.assertEqual(p.returncode, 0, err)
        tip = repo.checkout("main")
        self.assertEqual(counter(tip), workers * rounds)
        self.assertEqual(tip.node_count, 1 + workers * rounds)
        self.assertEqual(len(repo.log(tip.commit_id)), 1 + 2 * workers * rounds)


class Replication(RepoTest):
    def test_push_fetch_pull_and_clone(self) -> None:
        origin = self.repo("origin")
        mine = self.repo("mine")
        theirs = self.repo("theirs")
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        base = mine.publish("main", g.commit("base"), base=None)
        self.assertEqual(mine.push(origin, "main"), base.commit_id)
        self.assertEqual(theirs.pull(origin, "main"), base.commit_id)
        t = theirs.checkout("main").branch()
        t.add_node("theirs-only")
        theirs.publish("main", t.commit("theirs"), base=base.commit_id)
        theirs.push(origin, "main")
        m = mine.checkout("main").branch()
        m.add_node("mine-only")
        local = mine.publish("main", m.commit("mine"), base=base.commit_id)
        with self.assertRaises(cg.NotFastForwardError) as caught:
            mine.push(origin, "main")
        err = caught.exception
        self.assertEqual((err.name, err.new), ("main", local.commit_id))
        self.assertEqual(err.current, origin.get_ref("main"))
        with self.assertRaises(cg.NotFastForwardError):
            mine.pull(origin, "main")
        remote = mine.load(mine.fetch(origin, "main"))
        merged = cg.merge(remote, local, "merge")
        mine.publish("main", merged, base=local.commit_id)
        mine.push(origin, "main")
        self.assertEqual(theirs.pull(origin, "main"), merged.commit_id)
        final = theirs.checkout("main")
        self.assertTrue(final.has_node("theirs-only") and final.has_node("mine-only"))
        clone = origin.clone_to(self.root / "clone")
        self.assertEqual(clone.refs(), origin.refs())
        self.assertEqual(clone.lock_timeout, origin.lock_timeout)
        self.assertTrue(same_content(clone.checkout("main"), origin.checkout("main")))
        with self.assertRaises(cg.RefNotFoundError):
            mine.push(origin, "missing")

    def test_a_clone_into_an_existing_repository_moves_all_refs_or_none(self) -> None:
        origin = self.repo("origin")
        root = cg.Graph().commit("root")
        for name in ("a", "b"):
            origin.publish(name, root, base=None)

        def add(repo: cg.Repository, name: str, node: str) -> str:
            with repo.transaction(name, message=node) as g:
                g.add_node(node)
            tip = repo.get_ref(name)
            assert tip is not None
            return tip

        with origin.serve() as server:
            for source in (origin, cg.RemoteRepository(server.url)):
                with self.subTest(source=source):
                    dest = self.root / f"dest-{type(source).__name__}"
                    copy = cg.Repository.clone_from(source, dest)
                    # Both refs moved on, and the second one diverged.
                    new = {name: add(origin, name, f"{dest.name}-{name}") for name in ("a", "b")}
                    local = add(copy, "b", "local")
                    before = copy.refs()
                    with self.assertRaises(cg.NotFastForwardError) as caught:
                        cg.Repository.clone_from(source, dest)
                    err = caught.exception
                    self.assertEqual((err.name, err.current, err.new), ("b", local, new["b"]))
                    self.assertEqual(copy.refs(), before)
                    # The commits are there: merge or drop the local work, then clone again.
                    self.assertIn(new["b"], copy)
                    copy.update_ref("b", new["b"], expected=local)
                    self.assertEqual(cg.Repository.clone_from(source, dest).refs(), new)

    def test_clones_apply_the_lock_timeout_while_copying(self) -> None:
        origin = self.repo("origin", lock_timeout=0)
        g = cg.Graph()
        g.add_node("a")
        tip = origin.publish("main", g.commit("tip"), base=None).commit_id
        with origin.serve() as server:
            for source in (origin, cg.RemoteRepository(server.url)):
                with self.subTest(source=source):
                    dest = self.root / f"dest-{type(source).__name__}"
                    cg.Repository.init(dest)
                    lock = dest / "refs" / "main.lock"
                    lock.write_text("held by another writer\n")
                    started = time.monotonic()
                    with self.assertRaises(cg.RepositoryLockedError):
                        cg.Repository.clone_from(source, dest, lock_timeout=0)
                    if isinstance(source, cg.Repository):
                        with self.assertRaises(cg.RepositoryLockedError):
                            source.clone_to(dest)
                    self.assertLess(time.monotonic() - started, 5, "the default timeout of 10 s was used")
                    lock.unlink()
                    clone = cg.Repository.clone_from(source, dest, lock_timeout=0)
                    self.assertEqual((clone.get_ref("main"), clone.lock_timeout), (tip, 0))


CERTIFICATES = pathlib.Path(__file__).parent / "data"


class TlsProxy(socketserver.ThreadingTCPServer):
    """Passes on what it decrypts to ``target``, the address of a server; without ``tls`` just what comes.
    ``requests`` has what each connection has sent, after the handshake."""

    allow_reuse_address = True
    daemon_threads = True
    block_on_close = False

    def __init__(self, target: tuple[str, int], certificate: str = "localhost.pem", tls: bool = True) -> None:
        super().__init__(("127.0.0.1", 0), TlsConnection)
        self.target = target
        self.tls = tls
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.context.load_cert_chain(CERTIFICATES / certificate, CERTIFICATES / "test-only.key")
        self.requests: list[bytearray] = []
        self.connections = 0
        #: How many connections the clients have closed.
        self.ended = 0
        #: Connections that say nothing: ``"handshake"`` from the beginning, ``"answer"`` after the handshake,
        #: ``"second"`` after the second request.
        self.silent = ""
        #: So many connections end without an answer from now on: ``"handshake"`` or ``"answer"``.
        self.breaks: list[str] = []
        #: How much of an answer passes until the connection breaks off without the end that TLS has.
        self.cut: int | None = None
        #: Answers a request (see ``ask``) and says whether the connection takes another one.
        self.answer: Callable[[socket.socket, bytes], object] | None = None
        self.reached = threading.Event()
        self.over = threading.Event()
        self.url = f"http{'s' * tls}://localhost:{self.server_address[1]}"

    def ask(self, request: bytes) -> bytes:
        """The answer of the server to one request, which is the last one of its connection."""
        with socket.create_connection(self.target, timeout=60) as server:
            server.sendall(request.replace(b"\r\n", b"\r\nConnection: close\r\n", 1))
            return b"".join(iter(lambda: server.recv(65536), b""))

    def __enter__(self) -> TlsProxy:
        self.thread = threading.Thread(target=self.serve_forever, args=(0.01,))
        self.thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.over.set()
        self.shutdown()
        self.thread.join()
        self.server_close()

    def handle_error(self, request: object, client_address: object) -> None:
        pass


class TlsConnection(socketserver.BaseRequestHandler):
    server: TlsProxy

    def handle(self) -> None:
        proxy = self.server
        proxy.connections += 1
        ends = proxy.breaks.pop(0) if proxy.breaks else ""
        if ends == "handshake":
            # With unread data, the end is a reset.
            self.request.recv(1)
            return
        if proxy.silent == "handshake":
            proxy.reached.set()
            proxy.over.wait(60)
            return
        if proxy.tls:
            self.request = proxy.context.wrap_socket(self.request, server_side=True)
        with self.request as client:
            first = client.recv(65536)
            sent = bytearray(first)
            proxy.requests.append(sent)
            if ends:
                return
            if proxy.silent == "answer":
                proxy.reached.set()
                proxy.over.wait(60)
                return
            if proxy.answer:
                begin = 0
                while (end := self.complete(client, sent, begin)) and proxy.answer(client, bytes(sent[begin:end])):
                    begin = end
                return
            with socket.create_connection(proxy.target) as server:
                server.sendall(first)
                self.pump(client, server, sent)

    def complete(self, client: socket.socket, sent: bytearray, begin: int) -> int:
        """Reads the request that begins there and returns where it ends, or 0 if the client has gone."""
        head = re.compile(rb"(?is).*?\r\nContent-Length: (\d+)\r\n.*?\r\n\r\n")
        while not (found := head.match(sent, begin)) or len(sent) < found.end() + int(found[1]):
            data = client.recv(65536)
            if not data:
                return 0
            sent += data
        return found.end() + int(found[1])

    def pump(self, client: socket.socket, server: socket.socket, sent: bytearray) -> None:
        """One thread for both directions: an SSLSocket is not for two of them."""
        client.setblocking(False)
        passed = 0
        while True:
            try:
                data = client.recv(65536)
                if not data:
                    self.server.ended += 1
                    return
                sent += data
                if self.server.silent == "second":
                    self.server.reached.set()
                    self.server.over.wait(60)
                    return
                server.sendall(data)
            except (ssl.SSLWantReadError, BlockingIOError):
                pass
            server.settimeout(0.002)
            try:
                answer = server.recv(65536)
            except TimeoutError:
                continue
            finally:
                server.settimeout(60)
            if self.server.cut is not None:
                answer = answer[: max(0, self.server.cut - passed)]
            passed += len(answer)
            if not answer:
                if self.server.cut is None:
                    client.settimeout(60)
                    if isinstance(client, ssl.SSLSocket):
                        client.unwrap()
                return
            client.settimeout(60)
            client.sendall(answer)
            if passed == self.server.cut:
                return
            client.setblocking(False)


class ReplicationModel:
    """Three repositories, one of them behind a server with a check, and what must be in their refs after random
    commits, merges, pushes, pulls, fetches, deletions, collections and packs."""

    NAMES = ("main", "dev", "team/x", "team", "Main")

    def __init__(self, root: pathlib.Path, seed: int) -> None:
        self.rng = random.Random(seed)
        self.repos = {name: cg.Repository.init(root / name) for name in ("a", "b", "server")}
        self.refs: dict[str, dict[str, str]] = {name: {} for name in self.repos}
        self.remotes: dict[str, cg.Repository | cg.RemoteRepository] = {}
        self.parents: dict[str, list[str]] = {}
        self.bad: set[str] = set()
        self.asked: list[tuple[str, str | None, str]] = []
        self.log: list[tuple[object, ...]] = []

    def check(self, push: cg.Push) -> None:
        new = push.pushed.commit_id
        self.asked.append((push.name, None if push.held is None else push.held.commit_id, new))
        if new in self.bad:
            raise ValueError(f"bad {new}")

    def history(self, commit: str) -> set[str]:
        seen: set[str] = set()
        todo = [commit]
        while todo:
            commit = todo.pop()
            if commit not in seen:
                seen.add(commit)
                todo += self.parents[commit]
        return seen

    def in_the_way(self, repo: str, name: str) -> list[str]:
        """The refs that cannot be there together with a new one of this name."""
        return [
            other
            for other in self.refs[repo]
            if other != name
            and (other.lower() == name.lower() or other.startswith(f"{name}/") or name.startswith(f"{other}/"))
        ]

    def move(self, repo: str, name: str, new: str, checked: bool) -> tuple[type[Exception] | None, bool]:
        """Moves a ref of the model: the error that this must be, and whether the check is asked."""
        held = self.refs[repo].get(name)
        if held == new:
            return None, False
        if held is not None and held not in self.history(new):
            return cg.NotFastForwardError, False
        if checked and new in self.bad:
            return cg.PushRejectedError, True
        if held is None and (others := self.in_the_way(repo, name)):
            same = any(other.lower() == name.lower() for other in others)
            return cg.InvalidValueError if same else cg.ChronographError, checked
        self.refs[repo][name] = new
        return None, checked

    def expect(
        self,
        what: tuple[str, ...],
        error: type[Exception] | None,
        asked: list[tuple[str, str | None, str]],
        call: Callable[[], object],
    ) -> object:
        self.asked.clear()
        result: object = None
        try:
            result = call()
        except cg.ChronographError as e:
            result = e
        self.log.append((*what, type(result).__name__))
        fits = not isinstance(result, Exception) if error is None else isinstance(result, error)
        assert fits, (error, result, self.log[-8:])
        assert self.asked == asked, (self.asked, asked, self.log[-8:])
        return result

    def commit(self, name: str) -> None:
        repo, refs, rng = self.repos[name], self.refs[name], self.rng
        ref = rng.choice(self.NAMES[:3])
        held = refs.get(ref)
        if held is None and self.in_the_way(name, ref):
            return
        number = len(self.parents)
        # What has been fetched can be merged, too.
        others = [other for other in self.parents if held is not None and self.diverged(held, other) and other in repo]
        if held is not None and others and rng.random() < 0.5:
            other = rng.choice(others)
            snapshot = cg.merge(repo.load(held), repo.load(other), f"merge {number}")
            parents = [held, other]
        else:
            # A new ref often begins where another one is.
            base = held or rng.choice([None, *refs.values()])
            graph = cg.Graph() if base is None else repo.load(base).branch()
            graph.add_node(f"node {number}")
            snapshot = graph.commit(f"commit {number}")
            parents = [] if base is None else [base]
        new = repo.store(snapshot)
        self.parents[new] = parents
        if rng.random() < 0.25:
            self.bad.add(new)
        repo.update_ref(ref, new, expected=held)
        refs[ref] = new

    def diverged(self, a: str, b: str) -> bool:
        """Whether two commits can be merged, with a common one and none that has the other."""
        return a not in self.history(b) and b not in self.history(a) and bool(self.history(a) & self.history(b))

    def step(self) -> None:
        rng = self.rng
        name, peer = rng.sample(["a", "b"], 2)
        repo = self.repos[name]
        how = rng.choice([*self.remotes, "peer"])
        remote = self.repos[peer] if how == "peer" else self.remotes[how]
        there = peer if how == "peer" else "server"
        kind = rng.choices(
            ["commit", "push", "pull", "fetch", "delete", "gc", "pack", "open"], [35, 25, 15, 10, 5, 4, 3, 3]
        )[0]
        ref = rng.choice(self.NAMES)
        source = self.refs[name if kind == "push" else there]
        if source and rng.random() < 0.9:
            ref = rng.choice(sorted(source))
        commit = source.get(ref)
        what = (name, kind, how, ref)
        anyone = rng.choice(list(self.repos))
        if kind == "commit":
            self.commit(name)
        elif kind in ("push", "pull", "fetch"):

            def call() -> object:
                return getattr(repo, kind)(remote, ref)

            if commit is None:
                self.expect(what, cg.RefNotFoundError, [], call)
                return
            error, asked = None, False
            to = there if kind == "push" else name
            held = self.refs[to].get(ref)
            if kind != "fetch":
                error, asked = self.move(to, ref, commit, checked=kind == "push" and how.startswith("http"))
            result = self.expect(what, error, [(ref, held, commit)] if asked else [], call)
            if error is None:
                assert result == commit
                assert all(each in self.repos[to if kind == "push" else name] for each in self.history(commit))
            if isinstance(result, cg.PushRejectedError):
                assert (result.name, result.reason) == (ref, f"bad {commit}")
        elif kind == "delete":
            self.repos[anyone].update_ref(ref, None, expected=self.refs[anyone].pop(ref, None))
        elif kind == "gc":
            self.repos[anyone].gc(min_age_seconds=rng.choice([0, 0, 3600]))
        elif kind == "pack":
            self.repos[anyone].pack(min_age_seconds=0)
        else:
            self.repos[name] = cg.Repository(repo.path)

    def compare(self) -> None:
        for name, repo in self.repos.items():
            assert repo.refs() == self.refs[name], (name, self.log[-8:])
            for commit in self.refs[name].values():
                assert all(each in repo for each in self.history(commit)), (name, self.log[-8:])


class Https(RepoTest):
    def setUp(self) -> None:
        super().setUp()
        self.authority = CERTIFICATES / "authority.pem"
        self.origin = self.repo("origin")
        self.base = self.origin.publish("main", cg.Graph().commit("base"), base=None)
        server = self.origin.serve(token="s3cret")
        self.addCleanup(server.stop)
        self.address = server.address

    def proxy(self, certificate: str = "localhost.pem", tls: bool = True) -> TlsProxy:
        proxy = TlsProxy(self.address, certificate, tls)
        self.enterContext(proxy)
        return proxy

    def remote(self, proxy: TlsProxy, **options: Any) -> cg.RemoteRepository:
        if proxy.tls:
            options.setdefault("context", ssl.create_default_context(cafile=self.authority))
        return cg.RemoteRepository(proxy.url, token="s3cret", **options)

    def big(self, repo: cg.Repository, name: str) -> str:
        """Commits more than 1 MiB."""
        with repo.transaction("main", message=name) as g:
            g.add_nodes(f"{name}-a-rather-long-node-name-{i:06}" for i in range(60_000))
        commit = repo.get_ref("main")
        assert commit is not None
        return commit

    def test_replication(self) -> None:
        proxy = self.proxy()
        remote = self.remote(proxy)
        self.assertEqual(remote.url, proxy.url)
        clone = cg.Repository.clone_from(remote, self.root / "clone")
        self.assertEqual(clone.refs(), {"main": self.base.commit_id})
        # Large objects in both directions.
        pushed = self.big(clone, "pushed")
        self.assertEqual(clone.push(remote, "main"), pushed)
        self.assertEqual(self.origin.get_ref("main"), pushed)
        self.assertTrue(any(b"Expect: 100-continue" in request for request in proxy.requests))
        pulled = self.big(self.origin, "pulled")
        self.assertEqual(clone.fetch(remote, "main"), pulled)
        self.assertEqual(clone.pull(remote, "main"), pulled)
        self.assertEqual(clone.checkout("main").to_bytes(), self.origin.checkout("main").to_bytes())
        self.assertIn(pushed, remote)
        [damaged] = clone.path.glob(f"objects/{pulled[:2]}/{pulled[2:]}*")
        damaged.unlink()
        clone.forget()
        self.assertFalse(clone.verify().ok)
        clone.repair(remote)
        self.assertTrue(clone.verify().ok)
        with self.assertRaisesRegex(cg.RepositoryError, "token"):
            cg.RemoteRepository(proxy.url, context=ssl.create_default_context(cafile=self.authority)).refs()

    def replicate(self, remote: cg.RemoteRepository, name: str) -> None:
        """A clone, a push and a pull, each with something to send."""
        clone = cg.Repository.clone_from(remote, self.root / name)
        for repo, move in ((clone, clone.push), (self.origin, clone.pull)):
            with repo.transaction("main", message="next") as g:
                g.add_node(f"{name} {move.__name__}")
            self.assertEqual(move(remote, "main"), repo.get_ref("main"))
        self.assertEqual(clone.refs(), self.origin.refs())

    def test_one_connection_carries_many_requests(self) -> None:
        for tls in (False, True):
            with self.subTest(tls=tls):
                proxy = self.proxy(tls=tls)
                remote = self.remote(proxy)
                self.replicate(remote, f"clone {tls}")
                [sent] = proxy.requests
                self.assertGreaterEqual(sent.count(b" HTTP/1.1\r\n"), 8)
                # A copy has a connection of its own, and so has what comes out of a pickle.
                again = copy.copy(remote) if tls else pickle.loads(pickle.dumps(remote))
                for each in (again, remote, again):
                    self.assertEqual(each.refs(), self.origin.refs())
                self.assertEqual(proxy.connections, 2)
                self.assertEqual(copy.deepcopy(remote).refs(), self.origin.refs())
                self.assertEqual(proxy.connections, 3)

    def test_a_proxy_that_closes_after_every_answer(self) -> None:
        for tls, says in itertools.product((False, True), (b"close", b"keep-alive")):
            with self.subTest(tls=tls, says=says):
                proxy = self.proxy(tls=tls)

                def answer(client: socket.socket, request: bytes, proxy: TlsProxy = proxy, says: bytes = says) -> None:
                    client.sendall(proxy.ask(request).replace(b"Connection: close", b"Connection: " + says, 1))

                proxy.answer = answer
                self.replicate(self.remote(proxy), f"clone {tls} {says!r}")
                self.assertGreaterEqual(proxy.connections, 8)
                self.assertEqual({sent.count(b" HTTP/1.1\r\n") for sent in proxy.requests}, {1})

    def test_the_connection_goes_with_its_repository(self) -> None:
        def connected(proxy: TlsProxy) -> cg.RemoteRepository:
            remote = self.remote(proxy)
            remote.refs()
            return remote

        def fail() -> object:
            raise KeyError("while the connection is on the stack")

        for tls in (False, True):
            with self.subTest(tls=tls):
                proxy = self.proxy(tls=tls)
                remote = connected(proxy)
                self.assertEqual(proxy.ended, 0)
                del remote
                with self.assertRaisesRegex(KeyError, "on the stack"):
                    (connected(proxy), fail())
                gc.collect()
                deadline = time.monotonic() + 60
                while proxy.ended < 2 and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertEqual((proxy.connections, proxy.ended), (2, 2))

    def test_an_idle_connection_does_not_disturb_the_end_of_a_process(self) -> None:
        code = """
            import ssl, sys, chronograph
            remote = chronograph.RemoteRepository(sys.argv[1], token="s3cret", context=ssl._create_unverified_context())
            print(len(remote.refs()))
        """
        proxy = self.proxy()
        argv = [*PYTHON, "-X", "dev", "-c", textwrap.dedent(code), proxy.url]
        ended = subprocess.run(argv, capture_output=True, encoding="utf-8", timeout=60, check=False)
        self.assertEqual((ended.returncode, ended.stdout, ended.stderr), (0, "1\n", ""))

    def test_a_fork_does_not_share_the_connection(self) -> None:
        if sys.platform in ("win32", "darwin"):
            return  # Windows has no fork, and the libraries of macOS end a child that opens a connection.
        code = """
            import os, ssl, sys, chronograph
            context = ssl._create_unverified_context() if sys.argv[1].startswith("https") else None
            remote = chronograph.RemoteRepository(sys.argv[1], token="s3cret", context=context)
            remote.refs()
            child = os.fork()
            for _ in range(20):
                assert len(remote.refs()) == 1
            if child:
                assert os.waitpid(child, 0)[1] == 0
                remote.refs()
        """
        for tls in (False, True):
            with self.subTest(tls=tls):
                proxy = self.proxy(tls=tls)
                argv = [*PYTHON, "-c", textwrap.dedent(code), proxy.url]
                ended = subprocess.run(argv, capture_output=True, encoding="utf-8", timeout=60, check=False)
                self.assertEqual(ended.returncode, 0, ended.stderr)
                self.assertEqual([sent.count(b" HTTP/1.1\r\n") for sent in proxy.requests], [22, 20])

    def test_a_connection_is_not_kept_after_a_stop(self) -> None:
        for tls in (False, True):
            with self.subTest(tls=tls):
                proxy = self.proxy(tls=tls)
                remote = self.remote(proxy, timeout=600)
                remote.refs()
                proxy.silent = "second"
                with cg.cancellation() as token, ThreadPoolExecutor(1) as pool:

                    def stop(proxy: TlsProxy = proxy, token: cg.CancellationToken = token) -> None:
                        proxy.reached.wait(60)
                        token.cancel()

                    pool.submit(stop)
                    with self.assertRaises(cg.ComputationCancelledError):
                        remote.refs()
                proxy.silent = ""
                self.assertEqual(remote.refs(), self.origin.refs())
                self.assertEqual(proxy.connections, 2)

    def test_what_a_push_says_is_true(self) -> None:
        """Through a proxy that breaks off at random places, while others push on top."""
        for tls in (False, True):
            with self.subTest(tls=tls):
                self.push_and_break(tls, random.Random(969 + tls), 20)

    def push_and_break(self, tls: bool, rng: random.Random, pushes: int) -> None:
        """At least so many pushes, and more until every stage and every outcome has come (chance decides when)."""
        bad: set[str] = set()

        def check(push: cg.Push) -> None:
            if push.pushed.commit_id in bad:
                raise ValueError("bad")

        def answer(client: socket.socket, request: bytes) -> bool:
            stage = "whole"
            if rng.random() < 0.45:
                stage = rng.choice(["before", "no answer", "part", "reset", "on top"])
            stages.add(stage)
            if stage == "before":
                return False
            reply = proxy.ask(request).replace(b"Connection: close", b"Connection: keep-alive", 1)
            if stage == "on top" and request.startswith(b"POST /refs") and b" 200 " in reply[:20]:
                with cg.Repository(self.origin.path).transaction("main", message="other") as g:
                    g.add_node(f"other {rng.random()}")
            if stage in ("no answer", "on top"):
                return False
            client.sendall(reply[: rng.randrange(len(reply))] if stage == "part" else reply)
            if stage == "reset":
                client.setsockopt(
                    socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("hh" if os.name == "nt" else "ii", 1, 0)
                )
            return stage == "whole"

        stages: set[str] = set()
        every_stage = {"whole", "before", "no answer", "part", "reset", "on top"}
        outcomes: set[tuple[str, bool]] = set()
        every_outcome = {("pushed", True), ("NotFastForwardError", False), ("PushRejectedError", False)}
        proxy = self.proxy(tls=tls)
        with self.origin.serve(check=check) as server:
            proxy.target = server.address
            proxy.answer = answer
            remote = self.remote(proxy, timeout=20)
            direct = cg.RemoteRepository(server.url)
            clone = cg.Repository.clone_from(direct, self.root / f"clone {tls}")
            for i in range(10 * pushes):
                if i >= pushes and stages >= every_stage and outcomes >= every_outcome:
                    break
                tip = clone.fetch(direct, "main")
                if rng.random() < 0.2:
                    tip = clone.log(tip, limit=3)[-1].commit_id  # an old one: the push diverges
                g = clone.load(tip).branch()
                g.add_node(f"mine {tls} {i}")
                mine = clone.store(g.commit("mine"))
                clone.update_ref("main", mine, expected=clone.get_ref("main"))
                if rng.random() < 0.2:
                    bad.add(mine)
                try:
                    said = clone.push(remote, "main")
                except cg.ChronographError as error:
                    outcome, said = type(error).__name__, ""
                else:
                    outcome = "pushed"
                now = self.origin.get_ref("main")
                assert now is not None
                there = mine in self.origin and self.origin.is_ancestor(mine, now)
                with self.subTest(i=i, outcome=outcome):
                    if outcome == "pushed":
                        self.assertEqual((said, there), (mine, True))
                    elif outcome in ("NotFastForwardError", "PushRejectedError"):
                        self.assertFalse(there)
                    else:
                        self.assertEqual(outcome, "RepositoryError")
                outcomes.add((outcome, there))
        self.assertEqual(stages, every_stage)
        self.assertLessEqual(every_outcome, outcomes)

    def test_random_replication_follows_a_model(self) -> None:
        seen: set[tuple[object, ...]] = set()
        for seed in range(3):
            with self.subTest(seed=seed):
                root = self.root / f"model {seed}"
                root.mkdir()
                model = ReplicationModel(root, seed)
                with model.repos["server"].serve(check=model.check) as server:
                    proxy = self.proxy()
                    proxy.target = server.address
                    model.remotes = {
                        "http": cg.RemoteRepository(server.url),
                        "https": self.remote(proxy),
                        "directory": model.repos["server"],
                    }
                    for i in range(150):
                        model.step()
                        if i % 10 == 9:
                            model.compare()
                    clone = cg.Repository.clone_from(model.remotes["https"], root / "clone")
                    self.assertEqual(clone.refs(), model.refs["server"])
                self.assertTrue(any(len(parents) == 2 for parents in model.parents.values()))
                seen.update((kind, how, result) for _, kind, how, _, result in model.log)
        for how in ("http", "https", "directory", "peer"):
            for kind in ("push", "pull"):
                self.assertLessEqual({(kind, how, "str"), (kind, how, "NotFastForwardError")}, seen)
        self.assertLessEqual({("push", how, "PushRejectedError") for how in ("http", "https")}, seen)

    def test_errors_have_the_number_of_the_system(self) -> None:
        with socket.create_server(("127.0.0.1", 0)) as listener:
            port = listener.getsockname()[1]
        numbers = []
        for scheme in ("http", "https"):
            with self.assertRaises(cg.RepositoryError) as refused:
                cg.RemoteRepository(f"{scheme}://127.0.0.1:{port}").refs()
            numbers.append(refused.exception.errno)
        self.assertEqual(numbers[0], numbers[1])
        self.assertIn(numbers[1], (errno.ECONNREFUSED, 10061))
        proxy = self.proxy()
        proxy.breaks = ["answer"] * 5
        with self.assertRaises(cg.RepositoryError) as failed:
            cg.RemoteRepository(proxy.url).refs()
        self.assertIsNone(failed.exception.errno)  # a certificate, of which only OpenSSL has an opinion

    def test_exceptions_of_a_context_come_out_in_every_thread(self) -> None:
        raised = [RuntimeError("own"), KeyboardInterrupt("own")]

        class Context(ssl.SSLContext):
            def wrap_socket(self, *_: Any, **__: Any) -> ssl.SSLSocket:
                raise error

        def cancellable() -> None:
            with cg.cancellation(timeout=600):
                remote.refs()

        remote = self.remote(self.proxy(), context=Context(ssl.PROTOCOL_TLS_CLIENT))
        for error in raised:
            for call in (remote.refs, cancellable):
                with self.subTest(error=error, call=call.__name__):
                    with self.assertRaises(type(error)) as caught:
                        call()
                    self.assertIs(caught.exception, error)
                    with ThreadPoolExecutor(1) as pool:
                        self.assertIs(pool.submit(call).exception(60), error)

    def test_an_exception_that_another_thread_sends_comes_out(self) -> None:
        class Stop(BaseException):
            pass

        proxy = self.proxy()
        proxy.silent = "answer"
        remote, seen = self.remote(proxy), []

        def work() -> None:
            try:
                remote.refs()
            except BaseException as error:
                seen.append(type(error))

        thread = threading.Thread(target=work)
        thread.start()
        self.assertTrue(proxy.reached.wait(60))
        assert thread.ident is not None
        ctypes.pythonapi.PyThreadState_SetAsyncExc(ctypes.c_ulong(thread.ident), ctypes.py_object(Stop))
        proxy.over.set()
        thread.join(60)
        self.assertEqual(seen, [Stop])

    def test_arguments(self) -> None:
        context = ssl.create_default_context()
        with self.assertRaisesRegex(cg.InvalidValueError, "context is for https://"):
            cg.RemoteRepository("http://localhost", context=context)
        with self.assertRaisesRegex(TypeError, "context must be an ssl.SSLContext, not str"):
            cg.RemoteRepository("https://localhost", context="default")  # type: ignore[arg-type]
        remote = cg.RemoteRepository("https://localhost/team", token="t", timeout=5)
        again = pickle.loads(pickle.dumps(remote))
        self.assertEqual((again.url, again.timeout), ("https://localhost/team", 5))
        remote = cg.RemoteRepository("https://localhost/team", context=context)
        self.assertEqual(copy.copy(remote).url, remote.url)
        self.assertEqual(copy.deepcopy({"origin": remote})["origin"].url, remote.url)
        with self.assertRaisesRegex(TypeError, "SSLContext"):
            pickle.dumps(remote)

    def test_the_library_does_not_import_ssl(self) -> None:
        code = """
            import sys, chronograph
            chronograph.RemoteRepository("http://localhost")
            assert "ssl" not in sys.modules
            chronograph.RemoteRepository("https://localhost")
            assert "ssl" in sys.modules
        """
        subprocess.run([sys.executable, "-c", textwrap.dedent(code)], check=True, timeout=120)

    def test_certificates_that_do_not_fit_are_refused_before_anything_is_sent(self) -> None:
        trusted = ssl.create_default_context(cafile=self.authority)
        for certificate, context, reason in [
            ("localhost.pem", None, "unable to get local issuer certificate"),
            ("other-name.pem", trusted, "Hostname mismatch"),
            ("expired.pem", trusted, "certificate has expired"),
        ]:
            with self.subTest(certificate=certificate):
                proxy = self.proxy(certificate)
                with self.assertRaisesRegex(cg.RepositoryError, reason):
                    self.remote(proxy, context=context).refs()
                self.assertEqual((proxy.connections, proxy.requests), (1, []))

    def test_connections_that_break(self) -> None:
        proxy = self.proxy()
        remote = self.remote(proxy)
        proxy.breaks = ["handshake", "answer", "handshake"]
        self.assertEqual(remote.refs(), self.origin.refs())
        self.assertEqual(proxy.connections, 4)
        # An answer without its end is no answer. The connection that was kept has had its part already, so it ends
        # before an answer, which is no attempt.
        proxy.cut = 150
        with self.assertRaises(cg.RepositoryError):
            remote.refs()
        self.assertEqual(proxy.connections, 9)

    def test_silence_ends(self) -> None:
        def ask(remote: cg.RemoteRepository) -> None:
            while True:
                remote.refs()

        def cancelled(remote: cg.RemoteRepository, proxy: TlsProxy) -> None:
            def stop() -> None:
                proxy.reached.wait(60)
                token.cancel()

            with cg.cancellation() as token, ThreadPoolExecutor(1) as pool:
                stopper = pool.submit(stop)
                try:
                    ask(remote)
                finally:
                    stopper.result()

        def in_a_thread(remote: cg.RemoteRepository, _: TlsProxy) -> None:
            with ThreadPoolExecutor(1) as pool:
                pool.submit(ask, remote).result()

        ends: list[tuple[Callable[[cg.RemoteRepository, TlsProxy], object], float, type[Exception], str]] = [
            (lambda remote, _: ask(remote), 0.5, cg.RepositoryError, "timed out"),
            (in_a_thread, 0.5, cg.RepositoryError, "timed out"),
            (cancelled, 600, cg.ComputationCancelledError, ""),
        ]
        for silent in ("handshake", "answer", "second"):
            for end, timeout, error, reason in ends:
                with self.subTest(silent=silent, error=error):
                    proxy = self.proxy()
                    proxy.silent = silent
                    begin = time.monotonic()
                    with self.assertRaisesRegex(error, reason):
                        end(self.remote(proxy, timeout=timeout), proxy)
                    self.assertLess(time.monotonic() - begin, 30)

    def test_the_end_of_a_process_gives_up_requests(self) -> None:
        code = """
            import ssl, sys, threading, chronograph
            context = ssl._create_unverified_context()
            remote = chronograph.RemoteRepository(sys.argv[1], token="s3cret", context=context, timeout=600)
            def ask():
                while True: remote.refs()
            threading.Thread(target=ask, daemon=True).start()
        """
        for silent, (end, status) in itertools.product(("handshake", "answer", "second"), ENDS):
            with self.subTest(silent=silent, end=end):
                proxy = self.proxy()
                proxy.silent = silent
                argv = [*PYTHON, "-c", textwrap.dedent(code) + SLOW_END + end, proxy.url]
                pipe = subprocess.PIPE
                with subprocess.Popen(argv, stdin=pipe, stdout=pipe, stderr=pipe, encoding="utf-8") as child:
                    try:
                        self.assertTrue(proxy.reached.wait(60))
                        _, err = child.communicate("now\n", timeout=60)
                        self.assertEqual(child.returncode, status, err)
                    finally:
                        child.kill()

    def test_the_end_of_a_process_does_not_wait_for_an_address(self) -> None:
        code = """
            import threading, time, chronograph
            remote = chronograph.RemoteRepository("https://192.0.2.1", timeout=600)  # nobody has this address
            threading.Thread(target=remote.refs, daemon=True).start()
            time.sleep(0.5)
        """
        argv = [*PYTHON, "-c", textwrap.dedent(code)]
        ended = subprocess.run(argv, capture_output=True, encoding="utf-8", timeout=60, check=False)
        self.assertEqual(ended.returncode, 0, ended.stderr)

    def test_a_signal_ends_the_silence(self) -> None:
        code = """
            import signal, sys, threading, chronograph
            class Stop(TimeoutError): pass
            def stop(*_): raise Stop("by the handler")
            signal.signal(signal.SIGINT, stop)
            def told():
                sys.stdin.readline()
                signal.raise_signal(signal.SIGINT)
            threading.Thread(target=told, daemon=True).start()
            context = __import__("ssl")._create_unverified_context()
            remote = chronograph.RemoteRepository(sys.argv[1], token="s3cret", context=context)
            try:
                while True: remote.refs()
            except Stop as e:
                print(e)
        """
        for silent in ("handshake", "answer", "second"):
            with self.subTest(silent=silent):
                proxy = self.proxy()
                proxy.silent = silent
                argv = [*PYTHON, "-c", textwrap.dedent(code), proxy.url]
                with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
                    try:
                        self.assertTrue(proxy.reached.wait(60))
                        self.assertEqual(child.communicate("now\n", timeout=20)[0], "by the handler\n")
                        self.assertEqual(child.returncode, 0)
                    finally:
                        child.kill()

    def test_command_line(self) -> None:
        proxy = self.proxy()
        clone = self.root / "clone"

        def run(*arguments: object) -> tuple[int, str, str]:
            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.dict(os.environ, {"CHRONOGRAPH_TOKEN": "s3cret"}),
                contextlib.redirect_stdout(out),
                contextlib.redirect_stderr(err),
            ):
                status = command_line.main([str(argument) for argument in arguments])
            return status, out.getvalue(), err.getvalue()

        trust = ("--ca-file", self.authority)
        self.assertEqual(run("clone", *trust, proxy.url, clone)[0], 0)
        with cg.Repository(clone).transaction("main", message="next") as g:
            g.add_node("a")
        for command in ("push", "fetch", "pull"):
            refs = ["main"] if command == "pull" else []
            self.assertEqual(run(command, *trust, clone, proxy.url, *refs)[0], 0, command)
        self.assertEqual(self.origin.refs(), cg.Repository(clone).refs())
        self.assertEqual(run("repair", *trust, clone, proxy.url)[0], 0)
        status, _, err = run("fetch", clone, proxy.url)
        self.assertEqual(status, 1)
        self.assertIn("certificate verify failed", err)
        for remote in (self.origin.path, "http://localhost"):
            status, _, err = run("fetch", *trust, clone, remote)
            self.assertEqual(status, 2)
            self.assertIn("--ca-file is for https:// URLs", err)
        for file in (self.root / "nothing.pem", CERTIFICATES / "make_certificates.sh"):
            status, _, err = run("fetch", "--ca-file", file, clone, proxy.url)
            self.assertEqual(status, 2)
            self.assertIn(file.name, err)
        self.assertEqual(
            run("fetch", "--ca-file", "", clone, proxy.url), (2, "", "error: --ca-file must not be empty\n")
        )

        # A server that asks who the client is.
        proxy.context.load_verify_locations(CERTIFICATES / "client.pem")
        proxy.context.verify_mode = ssl.CERT_REQUIRED
        self.assertEqual(run("fetch", *trust, clone, proxy.url)[0], 1)
        cert, key = ("--cert", CERTIFICATES / "client.pem"), ("--key", CERTIFICATES / "test-only.key")
        for command in ("push", "fetch", "pull"):
            refs = ["main"] if command == "pull" else []
            self.assertEqual(run(command, *trust, *cert, *key, clone, proxy.url, *refs), (0, mock.ANY, ""), command)
        self.assertEqual(run("repair", *trust, *cert, *key, clone, proxy.url)[0], 0)
        self.assertEqual(run("clone", *trust, *cert, *key, proxy.url, self.root / "another")[0], 0)
        for options, remote, error in (
            (cert, self.origin.path, "--cert is for https:// URLs"),
            ((*cert, *key), "http://localhost", "--cert is for https:// URLs"),
            (key, self.origin.path, "--key is for https:// URLs"),
            (key, proxy.url, "--key is for the certificate of --cert"),
            (("--cert", ""), proxy.url, "--cert must not be empty"),
            ((*cert, "--key", ""), proxy.url, "--key must not be empty"),
            (cert, proxy.url, "client.pem"),  # which has no key in it
            (("--cert", self.root / "nothing.pem"), proxy.url, "nothing.pem"),
        ):
            with self.subTest(options=options, remote=remote):
                status, _, err = run("fetch", *trust[: 2 * (remote == proxy.url)], *options, clone, remote)
                self.assertEqual(status, 2, err)
                self.assertIn(error, err)

    def test_ctrl_c_ends_a_command_quietly(self) -> None:
        code = """
            import signal, sys, threading
            from chronograph.__main__ import main
            def told():
                sys.stdin.readline()
                signal.raise_signal(signal.SIGINT)
            threading.Thread(target=told, daemon=True).start()
            sys.exit(main(sys.argv[1:]))
        """
        proxy = self.proxy()
        proxy.silent = "answer"
        arguments = ["fetch", str(self.repo("clone").path), proxy.url, "--ca-file", str(self.authority)]
        with subprocess.Popen(
            [sys.executable, "-c", textwrap.dedent(code), *arguments],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ) as child:
            try:
                self.assertTrue(proxy.reached.wait(60))
                self.assertEqual(child.communicate("now\n", timeout=60), ("", ""))
                self.assertEqual(child.returncode, -signal.SIGINT if os.name == "posix" else 130)
            finally:
                child.kill()


# How a program can end, and with which status. Before 3.14, a thread that takes the interpreter again after the end has
# begun is unwound by force. So that there is time for this, something is slow to go.
ENDS = [("", 0), ("sys.exit(3)", 3), ("raise KeyError('the end')", 1)]
SLOW_END = """
import sys, time, types
class Late:
    def __del__(self, sleep=time.sleep): sleep(2)
sys.modules["late"] = types.ModuleType("late")
sys.modules["late"].late = Late()
del Late
sys.stdin.readline()
"""


class CheckedPushes(RepoTest):
    def served(self, check: Any) -> tuple[cg.Repository, cg.Repository, cg.RepositoryServer]:
        """A server with a check, and a clone with a commit that it does not have."""
        origin = self.repo("origin")
        origin.publish("main", cg.Graph().commit("base"), base=None)
        server = origin.serve(check=check)
        self.addCleanup(server.stop)
        clone = cg.Repository.clone_from(cg.RemoteRepository(server.url), self.root / "clone")
        with clone.transaction("main", message="next") as g:
            g.add_node("a")
        return origin, clone, server

    def test_the_end_of_a_process_waits_for_a_check(self) -> None:
        code = """
            import sys, time, chronograph as cg
            def check(push):
                print("asked", flush=True)
                end = time.monotonic() + 1
                while time.monotonic() < end:
                    time.sleep(PAUSE)
            server = cg.Repository(sys.argv[1]).serve(check=check)
            print(server.url, flush=True)
        """
        for pause, (end, status) in itertools.product(("1", "0"), ENDS):
            with self.subTest(pause=pause, end=end), tempfile.TemporaryDirectory() as folder:
                origin = cg.Repository.init(pathlib.Path(folder) / "origin")
                origin.publish("main", cg.Graph().commit("base"), base=None)
                clone = cg.Repository.clone_from(origin, pathlib.Path(folder) / "clone")
                with clone.transaction("main", message="next") as g:
                    g.add_node("a")
                program = textwrap.dedent(code).replace("PAUSE", pause) + SLOW_END + end
                with (
                    subprocess.Popen(
                        [*PYTHON, "-c", program, str(origin.path)],
                        stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        encoding="utf-8",
                    ) as child,
                    ThreadPoolExecutor(1) as pool,
                ):
                    try:
                        assert child.stdout is not None
                        remote = cg.RemoteRepository(child.stdout.readline().strip())
                        push = pool.submit(clone.push, remote, "main")
                        self.assertEqual(child.stdout.readline(), "asked\n")
                        _, err = child.communicate("now\n", timeout=60)
                        self.assertEqual(child.returncode, status, err)
                        push.result()
                        self.assertEqual(origin.get_ref("main"), clone.get_ref("main"))
                    finally:
                        child.kill()

    def test_a_check_accepts_or_rejects(self) -> None:
        calls: list[tuple[str, list[str] | None, list[str]]] = []
        answer: Any = None

        def check(push: cg.Push) -> Any:
            held = push.held
            calls.append((push.name, None if held is None else held.nodes(), push.pushed.nodes()))
            if isinstance(answer, BaseException):
                raise answer
            return answer

        origin, clone, server = self.served(check)
        remote = cg.RemoteRepository(server.url)
        before = origin.get_ref("main")
        no_reason = "the check of the server gives no reason"
        rejections: list[tuple[Any, str]] = [
            (ValueError("a\nb"), "a\nb"),
            (cg.InvalidValueError("not like this"), "not like this"),
            (False, no_reason),
            (ValueError(), no_reason),
        ]
        for answer, reason in rejections:
            with self.subTest(answer=answer), self.assertRaises(cg.PushRejectedError) as caught:
                clone.push(remote, "main")
            error = pickle.loads(pickle.dumps(caught.exception))
            self.assertEqual((error.name, error.reason), ("main", reason))
            self.assertIn(reason, str(error))
        # Each was asked once: a rejection is not worth another attempt.
        self.assertEqual(calls, [("main", [], ["a"])] * len(rejections))
        # A check that fails has not judged, and its text stays with the server, which goes on.
        secret = "/home/somebody/secret"
        for answer in [
            KeyError(secret),
            OSError(secret),
            cg.RepositoryError(secret),
            cg.CommitNotFoundError(secret),
            cg.RefNotFoundError(secret),
            cg.SnapshotFormatError(secret),
            cg.LimitExceededError(secret),
            cg.ComputationCancelledError(secret),
            SystemExit(secret),
            secret,
        ]:
            with (
                self.subTest(answer=answer),
                mock.patch.object(sys, "unraisablehook") as hook,
                self.assertRaisesRegex(cg.RepositoryError, "the check of the server failed") as failed,
            ):
                clone.push(remote, "main")
            self.assertNotIn(secret, str(failed.exception))
            hook.assert_called()
        self.assertEqual(origin.get_ref("main"), before)
        tip = clone.get_ref("main")
        assert tip is not None
        clone.update_ref("team/x", tip, expected=None)
        for answer, name in [(None, "main"), (True, "team/x")]:  # noqa: B007 (the check reads it)
            clone.push(remote, name)
            self.assertEqual(origin.get_ref(name), tip)
        self.assertEqual(calls[-1], ("team/x", None, ["a"]))
        with self.assertRaisesRegex(TypeError, "check"):
            origin.serve(check="shapes")  # type: ignore[arg-type]

    def test_a_check_knows_who_pushes(self) -> None:
        pushes: list[cg.Push] = []

        def check(push: cg.Push) -> None:
            pushes.append(push)
            if push.name.startswith("releases/") and push.user != "build":
                raise ValueError(f"only the build pushes releases, not {push.user}")

        origin = self.repo("origin")
        # Any mapping will do.
        tokens = types.MappingProxyType({"ann": "anns-token", "build": "builds-token"})
        clone = self.repo("clone")
        tip = clone.publish("releases/1", cg.Graph().commit("one"), base=None)
        clone.update_ref("main", tip.commit_id, expected=None)
        with origin.serve(token="shared", read_token="reader", tokens=tokens, check=check) as server:
            for token, user in [("anns-token", "ann"), ("shared", None)]:
                remote = cg.RemoteRepository(server.url, token=token)
                with self.assertRaises(cg.PushRejectedError) as refused:
                    clone.push(remote, "releases/1")
                self.assertEqual(refused.exception.reason, f"only the build pushes releases, not {user}")
            for token in ("reader", "other"):
                with self.assertRaises(cg.RepositoryError):
                    clone.push(cg.RemoteRepository(server.url, token=token), "releases/1")
            clone.push(cg.RemoteRepository(server.url, token="builds-token"), "releases/1")
            clone.push(cg.RemoteRepository(server.url, token="anns-token"), "main")
            self.assertNotIn("token", repr(server))
        self.assertEqual(origin.refs(), clone.refs())
        self.assertEqual([push.user for push in pushes], ["ann", None, "build", "ann"])
        push = pushes[-1]
        self.assertEqual((push.name, push.held, push.pushed.commit_id), ("main", None, tip.commit_id))
        self.assertIs(push.pushed, push.pushed)
        self.assertEqual(repr(push), f"Push(name='main', held=None, pushed=<commit {tip.commit_id}>, user='ann')")
        with self.assertRaises(AttributeError):
            push.user = "build"  # type: ignore[misc]

    def test_tokens_with_names_that_a_server_refuses(self) -> None:
        origin = self.repo("origin")

        class Name(str):
            __hash__ = object.__hash__

            def __eq__(self, other: object) -> bool:
                return self is other

        secret = "a-secret-token"
        refused: list[tuple[dict[str, Any], str]] = [
            ({"tokens": {}}, "must not be empty"),
            ({"tokens": {"": secret}}, "empty"),
            ({"tokens": {"ann": secret, "ben": secret}}, "different"),
            ({"tokens": {"ann": secret}, "token": secret}, "different"),
            ({"tokens": {"ann": secret}, "read_token": secret}, "different"),
            ({"tokens": {"ann": secret + " "}}, "token"),
            ({"tokens": {"ann": ""}}, "token"),
            ({"tokens": {Name("ann"): secret, Name("ann"): "another"}}, "twice"),
        ]
        for arguments, text in refused:
            with self.subTest(text=text), self.assertRaisesRegex(cg.InvalidValueError, text) as caught:
                origin.serve(**arguments)
            self.assertNotIn(secret, str(caught.exception))
        for tokens in ([("ann", secret)], secret, {1: secret}, {"ann": secret.encode()}):
            with self.subTest(kind=type(tokens)), self.assertRaisesRegex(TypeError, "tokens") as wrong:
                origin.serve(tokens=tokens)  # type: ignore[arg-type]
            self.assertNotIn(secret, str(wrong.exception))

    def test_a_check_may_take_longer_than_the_client_waits(self) -> None:
        begun, go = threading.Event(), threading.Event()
        self.addCleanup(go.set)

        def check(push: cg.Push) -> None:
            if push.name == "main":
                begun.set()
                go.wait(60)

        origin, clone, server = self.served(check)
        tip = clone.get_ref("main")
        assert tip is not None
        for patience in (1, 4, 16):
            with self.assertRaisesRegex(cg.RepositoryError, "timed out: ") as stopped:
                clone.push(cg.RemoteRepository(server.url, timeout=patience), "main")
            # (On a busy machine it gives up before the check has begun.)
            if begun.wait(patience):
                break
        self.assertIn('; it may still move ref "main"', str(stopped.exception))
        self.assertNotEqual(origin.get_ref("main"), tip)
        # Others can push to other refs meanwhile, and the check goes on without its client.
        clone.update_ref("other", tip, expected=None)
        clone.push(cg.RemoteRepository(server.url), "other")
        self.assertEqual(origin.get_ref("other"), tip)
        go.set()
        self.assertTrue(server.drain(60))
        self.assertEqual(origin.get_ref("main"), tip)

    def test_a_server_that_has_lost_a_commit_says_so(self) -> None:
        asked: list[str] = []

        def check(push: cg.Push) -> None:
            asked.append(push.name)

        origin = self.repo("origin")
        root = origin.publish("main", cg.Graph().commit("root"), base=None).commit_id
        with origin.transaction("main") as g:
            g.add_node("next")
        clone, held = cg.Repository.clone_from(origin, self.root / "clone"), origin.get_ref("main")
        with clone.transaction("main") as g:
            g.add_node("pushed")
        (origin.path / "objects" / root[:2] / root[2:]).unlink()
        with origin.serve(check=check) as server:
            remote = cg.RemoteRepository(server.url)
            with self.assertRaisesRegex(cg.RepositoryError, f"the server has lost commit {root}"):
                clone.push(remote, "main")
            self.assertEqual((asked, origin.get_ref("main")), ([], held))
            self.assertTrue(origin.repair(clone).left.ok)
            clone.push(remote, "main")
        self.assertEqual((asked, origin.refs()), (["main"], clone.refs()))

    def test_a_server_that_only_its_check_refers_to_is_garbage(self) -> None:
        class Catalog:
            def __init__(self, repo: cg.Repository) -> None:
                self.server = repo.serve(check=self.check)

            def check(self, _push: cg.Push) -> bool:
                return self.server.running

        catalog = Catalog(self.repo("origin"))
        address, server = catalog.server.address, weakref.ref(catalog.server)
        del catalog
        gc.collect()
        self.assertIsNone(server())
        with self.assertRaises(OSError):
            socket.create_connection(address, timeout=1)

    def test_a_push_in_progress_is_checked_when_the_server_object_has_gone(self) -> None:
        origin = self.repo("origin")
        base = origin.publish("main", cg.Graph().commit("base"), base=None)
        asked: list[str | None] = []

        def check(push: cg.Push) -> None:
            assert push.held is not None
            asked.append(push.held.message)
            if len(asked) == 1:
                # The ref moves, so the server asks again.
                origin.update_ref("main", between.commit_id, expected=base.commit_id)
                servers.pop().stop()

        servers = [origin.serve(check=check)]
        remote, server = cg.RemoteRepository(servers[0].url), weakref.ref(servers[0])
        clone = cg.Repository.clone_from(remote, self.root / "clone")
        for message in ("between", "last"):
            with clone.transaction("main", message=message) as g:
                g.add_node(message)
        last = clone.checkout("main")
        parent = last.parent()
        assert parent is not None
        between = parent
        self.assertEqual(clone.push(remote, "main"), last.commit_id)
        self.assertEqual((asked, server()), (["base", "between"], None))
        self.assertEqual(origin.get_ref("main"), last.commit_id)

    def test_command_line_server_with_shapes(self) -> None:
        shapes = self.root / "shapes.ttl"
        prefix = "PREFIX ex: <http://example.org/> "
        shapes.write_text(
            prefix + "PREFIX sh: <http://www.w3.org/ns/shacl#> ex:Product a sh:NodeShape ; sh:targetClass ex:Item ;"
            ' sh:property [ sh:path ex:price ; sh:minCount 1 ; sh:message "a price is missing" ] .',
            encoding="utf-8",
        )
        command = [*PYTHON, "-m", "chronograph"]
        path = self.root / "served"
        proc = subprocess.Popen(
            [*command, "serve", str(path), "--init", "--shapes", str(shapes), "--user-token-env", "ann=ANN"],
            env={**os.environ, "ANN": "hers"},
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            encoding="utf-8",
        )
        clone = self.repo("clone")

        def push(graph: cg.Snapshot, name: str) -> tuple[int, str]:
            clone.publish(name, graph, base=None)
            err = io.StringIO()
            with (
                mock.patch.dict(os.environ, CHRONOGRAPH_TOKEN="hers"),
                contextlib.redirect_stdout(io.StringIO()),
                contextlib.redirect_stderr(err),
            ):
                return command_line.main(["push", str(clone.path), url, name]), err.getvalue()

        try:
            assert proc.stdout is not None
            url = proc.stdout.readline().strip()
            status, err = push(rdf.parse(prefix + "".join(f"ex:i{i} a ex:Item ." for i in range(5)), "turtle"), "bad")
            self.assertEqual(status, 1, err)
            self.assertIn("the graph does not conform to the shapes", err)
            self.assertEqual(err.count("a price is missing"), 3, err)
            self.assertIn("and 2 more", err)
            good = rdf.parse(prefix + "ex:i a ex:Item ; ex:price 1 .", "turtle")
            plain, weighted, isolated, attributed = cg.Graph(), good.branch(), good.branch(), good.branch()
            plain.add_node("no IRI")
            weighted.add_parallel_edge("http://example.org/i", "http://example.org/Item", 7, key="http://example.org/p")
            isolated.add_node("http://example.org/alone")
            attributed.set_node_attr("http://example.org/i", "color", "red")
            for name, graph in {"a": plain, "b": weighted, "c": isolated, "d": attributed}.items():
                status, err = push(graph.commit("x"), name)
                self.assertEqual(status, 1, (name, err))
                self.assertIn("only RDF is taken here", err)
            status, err = push(good, "good")
            self.assertEqual(status, 0, err)
        finally:
            proc.terminate()
            _, told_owner = proc.communicate(timeout=60)
        self.assertEqual(list(cg.Repository(path).refs()), ["good"])
        refusals = [line for line in told_owner.splitlines() if line.startswith("refused")]
        self.assertEqual(
            [line.split(":")[0] for line in refusals], [f"refused a push to {n} by ann" for n in ("bad", *"abcd")]
        )
        self.assertRegex(
            refusals[0], "^refused a push to bad by ann: the graph does not conform to the shapes: .*i0.*missing"
        )
        self.assertIn("only RDF is taken here", refusals[1])
        # A file that cannot be read is told before the server listens.
        with contextlib.redirect_stderr(io.StringIO()) as told:
            shapes.write_text("no Turtle", encoding="utf-8")
            self.assertEqual(command_line.main(["serve", str(path), "--shapes", str(shapes)]), 2)
        self.assertIn("error:", told.getvalue())

    PRICES = """
        PREFIX ex: <http://example.org/> PREFIX sh: <http://www.w3.org/ns/shacl#>
        ex:Product a sh:NodeShape ; sh:targetClass ex:Item ; sh:property [ sh:path ex:price ; sh:minCount 1 ] .
    """

    def test_shapes_follow_what_each_ref_holds(self) -> None:
        def item(name: str, more: str = "") -> str:
            return f"PREFIX ex: <http://example.org/> ex:{name} a ex:Item {more} ."

        origin = self.repo("origin")
        check = _serve.conformity(shacl.Shapes(self.PRICES, "turtle"), origin)
        with (
            mock.patch.object(shacl, "validator", wraps=shacl.validator) as made,
            origin.serve(check=check) as server,
        ):
            remote = cg.RemoteRepository(server.url)
            origin.publish("main", rdf.parse(item("a", "; ex:price 1"), "turtle"), base=None)
            clone = cg.Repository.clone_from(remote, self.root / "clone")

            def push(name: str, text: str, ref: str = "main") -> None:
                with clone.transaction(ref, implied_nodes=True) as work:
                    rdf.append_into(work, item(name, text), "turtle")
                clone.push(remote, ref)

            push("b", "; ex:price 2")
            self.assertEqual(made.call_count, 1)
            push("c", "; ex:price 3")
            before = clone.get_ref("main")
            with self.assertRaisesRegex(cg.PushRejectedError, "does not conform"):
                push("d", "")
            clone.update_ref("main", before, expected=clone.get_ref("main"))
            push("e", "; ex:price 5")
            self.assertEqual(made.call_count, 1)
            # Somebody else moves the ref, also to what does not conform.
            with origin.transaction("main", implied_nodes=True) as work:
                rdf.append_into(work, item("f"), "turtle")
            clone.pull(remote, "main")
            with self.assertRaisesRegex(cg.PushRejectedError, "does not conform"):
                push("g", "; ex:price 7")
            self.assertEqual(made.call_count, 2)
            push("f", "; ex:price 6")
            self.assertEqual(made.call_count, 3)
            # A new ref has a validation of its own, and beyond the limit the oldest one goes.
            with mock.patch.object(_serve, "_MAX_KEPT", 1):
                clone.update_ref("side", clone.get_ref("main"), expected=None)
                push("h", "; ex:price 8", "side")
                push("i", "; ex:price 9", "side")
                self.assertEqual(made.call_count, 4)
                push("h", "; ex:price 8")
                self.assertEqual(made.call_count, 5)

    def test_the_validation_of_the_commit_at_the_ref_is_kept(self) -> None:
        def item(price: int) -> cg.Snapshot:
            return rdf.parse(f"PREFIX ex: <http://example.org/> ex:a a ex:Item ; ex:price {price} .", "turtle")

        origin = self.repo("origin")
        first = item(1)
        origin.publish("main", first, base=None)
        check = _serve.conformity(shacl.Shapes(self.PRICES, "turtle"), origin)
        versions: list[cg.Snapshot] = []
        for text in ("second", "slow", "third"):
            work = (versions[0] if text == "third" else first).branch()
            rdf.append_into(work, f"<urn:{text}> <urn:p> 1 .", "turtle")
            versions.append(work.commit(text))
        second, slow, third = versions
        slow_push, quick_push = (
            mock.Mock(spec_set=["name", "held", "pushed"], held=first, pushed=pushed) for pushed in (slow, second)
        )
        slow_push.name = quick_push.name = "main"
        plain = _native._rdf_check

        def overtaken(graph: cg.Snapshot, base: cg.Snapshot | None) -> None:
            plain(graph, base)
            if graph is slow:
                check(quick_push)
                origin.publish("main", second, base=first.commit_id)

        with (
            mock.patch.object(shacl, "validator", wraps=shacl.validator) as made,
            mock.patch.object(_serve, "_rdf_check", overtaken),
        ):
            check(slow_push)
            self.assertEqual(made.call_count, 2)
            quick_push.held, quick_push.pushed = second, third
            check(quick_push)
            self.assertEqual(made.call_count, 2)

    def test_shapes_of_a_server_in_several_files(self) -> None:
        shapes, prices = self.root / "shapes.data", self.root / "prices.ttl"
        shapes.write_text(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#> <> a owl:Ontology ; owl:imports <prices> .", encoding="utf-8"
        )
        prices.write_text(self.PRICES, encoding="utf-8")
        origin = self.repo("origin")

        def run(*args: object) -> tuple[int, str, Any]:
            err = io.StringIO()
            with (
                mock.patch.object(cg.Repository, "serve", side_effect=OSError("would listen")) as serve,
                contextlib.redirect_stderr(err),
            ):
                status = command_line.main(["serve", str(origin.path), *map(str, args)])
            return status, err.getvalue(), serve.call_args

        reading = ("--shapes", shapes, "--format", "turtle", "--base", "http://example.org/shapes")
        status, err, call = run(*reading)
        self.assertEqual((status, call), (2, None), err)
        self.assertIn("--shapes-import http://example.org/prices=FILE", err)
        status, err, call = run(*reading, "--shapes-import", f"http://example.org/prices={prices}")
        self.assertEqual((status, err), (1, "error: would listen\n"))
        bad = rdf.parse("PREFIX ex: <http://example.org/> ex:a a ex:Item .", "turtle")
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaisesRegex(ValueError, "does not conform"):
            call.kwargs["check"](types.SimpleNamespace(name="main", held=None, pushed=bad, user=None))
        # JSON-LD with a context of its own, and options without anything to read.
        context, document = self.root / "context.json", self.root / "shapes.jsonld"
        context.write_text(
            '{"@context": {"imports": {"@id": "http://www.w3.org/2002/07/owl#imports", "@type": "@id"}}}'
        )
        document.write_text(
            '{"@context": "http://example.org/c", "@id": "http://e.org/s", "imports": "http://e.org/p"}'
        )
        for options in (("--contexts", f"http://example.org/c={context}"), ("--expand-context", context)):
            if options[0] == "--expand-context":
                document.write_text('{"@id": "http://e.org/s", "imports": "http://e.org/p"}')
            status, err, _ = run("--shapes", document, *options)
            self.assertEqual(status, 2)
            self.assertIn("--shapes-import http://e.org/p=FILE", err)
            self.assertIn("for the shapes of --shapes", run(*options)[1])
            self.assertIn("are for JSON-LD files", run("--shapes", prices, *options)[1])


class RemoteReplication(RepoTest):
    def test_return_from_repository_contexts(self) -> None:
        repo = self.repo()

        def add_node() -> str:
            with repo.serve() as server, repo.transaction("main") as graph:
                graph.add_node(server.url)
                return server.url

        url = add_node()
        self.assertTrue(repo.checkout("main").has_node(url))

    def test_empty_host(self) -> None:
        with self.assertRaisesRegex(cg.InvalidValueError, "host"):
            self.repo().serve("")

    def test_command_line_reports_resolution_failure(self) -> None:
        with (
            mock.patch.dict(os.environ, clear=True),
            mock.patch.object(socket, "getaddrinfo", side_effect=socket.gaierror("unknown host")),
            contextlib.redirect_stderr(io.StringIO()) as err,
        ):
            self.assertEqual(command_line.main(["serve", "r", "--host", "no.such.host.invalid"]), 2)
        self.assertIn("unknown host", err.getvalue())
        self.assertNotIn("token", err.getvalue())

    def test_replication_over_http(self) -> None:
        origin = self.repo("origin")
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 2)
        base = origin.publish("main", g.commit("base"), base=None)
        with origin.serve(token="s3cret") as server:
            self.assertTrue(server.running)
            self.assertTrue(server.url.startswith("http://127.0.0.1:"), server.url)
            host, port = server.address
            self.assertEqual((host, server.url), ("127.0.0.1", f"http://127.0.0.1:{port}"))
            remote = cg.RemoteRepository(server.url, token="s3cret")
            self.assertEqual(remote.refs(), origin.refs())
            self.assertEqual(remote.get_ref("main"), base.commit_id)
            self.assertIsNone(remote.get_ref("nope"))
            self.assertEqual(remote.url, server.url)
            self.assertNotIn("s3cret", repr(remote))
            self.assertIn("running", repr(server))

            clone = cg.Repository.clone_from(remote, self.root / "clone", lock_timeout=3.0)
            self.assertEqual((clone.refs(), clone.lock_timeout), (origin.refs(), 3.0))
            self.assertTrue(same_content(clone.checkout("main"), base))
            other = cg.Repository.clone_from(remote, self.root / "other")
            with clone.transaction("main", message="from clone") as w:
                w.add_node("c")
            pushed = clone.push(remote, "main")
            self.assertEqual(origin.get_ref("main"), pushed)
            with other.transaction("main", message="from other") as w:
                w.add_node("d")
            with self.assertRaises(cg.NotFastForwardError) as caught:
                other.push(remote, "main")
            self.assertEqual((caught.exception.name, caught.exception.current), ("main", pushed))
            tip = other.load(other.fetch(remote, "main"))
            merged = cg.merge(tip, other.checkout("main"), "merge")
            other.publish("main", merged, base=other.get_ref("main"))
            self.assertEqual(other.push(remote, "main"), merged.commit_id)
            self.assertEqual(clone.pull(remote, "main"), merged.commit_id)
            self.assertTrue(clone.checkout("main").has_node("d"))

            again = pickle.loads(pickle.dumps(remote))
            self.assertEqual((again.url, again.timeout), (remote.url, remote.timeout))
            self.assertEqual(again.get_ref("main"), merged.commit_id)
            for client in (cg.RemoteRepository(server.url), cg.RemoteRepository(server.url, token="wrong")):
                with self.subTest(client=client), self.assertRaisesRegex(cg.RepositoryError, "token"):
                    client.refs()
        self.assertFalse(server.running)
        self.assertIn("stopped", repr(server))
        self.assertTrue(server.wait(timeout=0))
        server.stop()
        with self.assertRaises(cg.RepositoryError):
            cg.RemoteRepository(server.url, timeout=2).refs()

    def test_unexpected_replies_raise_repository_errors(self) -> None:
        class Page(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                data = b"Welcome!"
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, format: str, *args: object) -> None:
                pass

        with http.server.HTTPServer(("127.0.0.1", 0), Page) as page:
            thread = threading.Thread(target=page.serve_forever, args=(0.01,))
            thread.start()
            try:
                remote = cg.RemoteRepository(f"http://127.0.0.1:{page.server_port}", timeout=5)
                for call in (remote.refs, lambda: remote.get_ref("main")):
                    with self.subTest(call=call), self.assertRaisesRegex(cg.RepositoryError, "unexpected response"):
                        call()
                with self.assertRaises(cg.RepositoryError):
                    self.repo("local").fetch(remote, "main")
            finally:
                page.shutdown()
                thread.join()

    def test_read_only_tokens_and_the_health_endpoint(self) -> None:
        origin = self.repo("origin")
        base = origin.publish("main", cg.Graph().commit("base"), base=None).commit_id
        with origin.serve(token="w", read_token="r") as server:
            with urllib.request.urlopen(f"{server.url}/healthz", timeout=30) as answer:
                self.assertEqual((answer.status, answer.read()), (200, b"ok\n"))
            with self.assertRaises(urllib.error.HTTPError) as denied:
                urllib.request.urlopen(f"{server.url}/refs", timeout=30)
            with denied.exception as error:
                self.assertEqual(error.code, 401)
            reader = cg.RemoteRepository(server.url, token="r")
            clone = cg.Repository.clone_from(reader, self.root / "clone")
            self.assertEqual(clone.fetch(reader, "main"), base)
            with clone.transaction("main", message="next") as g:
                g.add_node("a")
            with self.assertRaisesRegex(cg.RepositoryError, "reading only"):
                clone.push(reader, "main")
            self.assertEqual(origin.refs(), {"main": base})
            pushed = clone.push(cg.RemoteRepository(server.url, token="w"), "main")
            self.assertEqual(origin.refs(), {"main": pushed})
        # Alone, the read token makes a server that nobody can write to.
        with origin.serve(read_token="r") as server:
            self.assertEqual(cg.RemoteRepository(server.url, token="r").get_ref("main"), pushed)
            for client in (cg.RemoteRepository(server.url), cg.RemoteRepository(server.url, token="w")):
                with self.assertRaisesRegex(cg.RepositoryError, "missing or wrong token"):
                    client.refs()
        for token, read_token in [("t", "t"), (None, ""), ("t", "a b")]:
            with self.subTest(token=token, read_token=read_token), self.assertRaises(cg.InvalidValueError):
                origin.serve(token=token, read_token=read_token)

    def test_hostile_and_chunked_answers(self) -> None:
        commit = "ab" * 32
        body = f"main {commit}\n"
        halves = [body[:20], body[20:]]
        chunks = "".join(f"{len(h):x}\r\n{h}\r\n" for h in halves) + "0\r\n\r\n"
        # What the server sends at once and what it repeats every 20 ms; the refs or the error.
        # Four interim responses are read, so the next one ends the request.
        interim = "HTTP/1.1 100 Continue\r\n\r\n"
        cases: list[tuple[str, str, str | None]] = [
            (f"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}", "", None),
            (f"HTTP/1.1 200 OK\r\nContent-Length: 999\r\nContent-Length: {len(body)}\r\n\r\n{body}", "", "conflicting"),
            (interim * 4, interim, "too many interim responses"),
            ("HTTP/1.1 200 OK\r\n", "X", "timed out"),
        ]
        for start, drip, error in cases:
            with self.subTest(start=start, drip=drip), socket.create_server(("127.0.0.1", 0)) as listener:

                def serve(listener: socket.socket = listener, start: str = start, drip: str = drip) -> None:
                    connection, _ = listener.accept()
                    with connection:
                        connection.recv(65536)
                        connection.sendall(start.encode())
                        try:
                            while drip:
                                connection.sendall(drip.encode())
                                time.sleep(0.02)
                        except OSError:
                            pass  # the client gave up

                thread = threading.Thread(target=serve)
                thread.start()
                # A server that does not stall gets time, because it may not have the processor.
                patience = 0.5 if error == "timed out" else 12
                remote = cg.RemoteRepository(f"http://127.0.0.1:{listener.getsockname()[1]}", timeout=patience)
                started = time.monotonic()
                if error is None:
                    self.assertEqual(remote.refs(), {"main": commit})
                else:
                    with self.assertRaisesRegex(cg.RepositoryError, error):
                        remote.refs()
                self.assertLess(time.monotonic() - started, 15)
                thread.join(timeout=30)
                self.assertFalse(thread.is_alive())

    def test_arguments_are_validated(self) -> None:
        repo = self.repo()
        for url in [
            "https://",
            "host:1",
            "http://",
            "http://host/a b",
            "http://127.0.0.1\r\nX-Injected",
            "http://127.0.0.1?query",
            "http://127.0.0.1#frag",
            "http://127.0.0.1 ",
            "http://[bad host]:80/",
        ]:
            with self.subTest(url=url), self.assertRaises(cg.InvalidValueError):
                cg.RemoteRepository(url)
        with self.assertRaises(cg.InvalidValueError):
            cg.RemoteRepository("http://host", token="has space")
        for bad in [0.0, -1.0, float("nan"), float("inf")]:
            with self.subTest(timeout=bad), self.assertRaises(cg.InvalidValueError):
                cg.RemoteRepository("http://host", timeout=bad)
        with self.assertRaisesRegex(TypeError, "Repository or a RemoteRepository, not str"):
            repo.push("http://host", "main")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            cg.Repository.clone_from(3, self.root / "x")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            repo.serve(token="bad token")
        with self.assertRaises(cg.RepositoryError):
            repo.serve(host="256.0.0.1")
        server = repo.serve()
        try:
            self.assertFalse(server.wait(timeout=0.05))
            with self.assertRaises(cg.InvalidValueError):
                server.wait(timeout=-1)
        finally:
            server.stop()
        self.assertTrue(server.wait())

    def test_command_line_server(self) -> None:
        path = self.root / "served"
        local = self.repo("local")
        with local.transaction("main", message="hello") as g:
            g.add_node("x")
        command = [*PYTHON, "-I", "-m", "chronograph", "serve"]
        proc = subprocess.Popen(
            [*command, str(path), "--init"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            encoding="utf-8",
            env=dict(os.environ, CHRONOGRAPH_TOKEN="cli-token"),
        )
        try:
            assert proc.stdout is not None
            url = proc.stdout.readline().strip()
            self.assertTrue(url.startswith("http://127.0.0.1:"), url)
            remote = cg.RemoteRepository(url, token="cli-token")
            self.assertEqual(local.push(remote, "main"), local.get_ref("main"))
            with self.assertRaisesRegex(cg.RepositoryError, "token"):
                cg.RemoteRepository(url).refs()
        finally:
            proc.terminate()
            _, err = proc.communicate(timeout=60)
        self.assertIn("a token is required", err)
        self.assertEqual(cg.Repository(path).get_ref("main"), local.get_ref("main"))
        missing = subprocess.run(
            [*command, str(self.root / "missing")],
            capture_output=True,
            encoding="utf-8",
            errors="replace",  # the cause in the language of the system
            timeout=60,
            check=False,
        )
        self.assertEqual(missing.returncode, 1, missing.stderr)
        self.assertIn("not a chronograph repository", missing.stderr)
        port = subprocess.run(
            [*command, str(path), "--port", "70000"], capture_output=True, encoding="utf-8", timeout=60, check=False
        )
        self.assertEqual(port.returncode, 2, port.stderr)

    def test_the_command_line_never_drops_a_token_silently(self) -> None:
        path = str(self.repo("served").path)
        command = [sys.executable, "-I", "-m", "chronograph", "serve", path]
        plain = {k: v for k, v in os.environ.items() if not k.startswith("CHRONOGRAPH_")}
        # In a process of its own: nothing is printed (the URL comes once the server listens).
        for args, env, error in [
            (["--token-env", "MY_MISSING_TOKEN"], {}, "MY_MISSING_TOKEN: the environment variable is not set"),
            ([], {"CHRONOGRAPH_TOKEN": ""}, "CHRONOGRAPH_TOKEN: the environment variable is empty"),
        ]:
            with self.subTest(args=args, env=env):
                done = subprocess.run(
                    [*command, *args], capture_output=True, text=True, timeout=60, check=False, env=plain | env
                )
                self.assertEqual((done.returncode, done.stdout), (2, ""), done.stderr)
                self.assertIn(error, done.stderr)

        # The other decisions, with a stand-in for the library that only records what would be served.
        served: list[tuple[str, str | None, str | None]] = []
        users: list[dict[str, str] | None] = []

        class Server:
            url = "http://stand-in"

            def wait(self, timeout: float) -> bool:
                return True

            def drain(self, timeout: float) -> bool:
                return True

        class Library:
            ChronographError = cg.ChronographError

            class Repository:
                def __init__(self, path: str) -> None:
                    self.path = path

                def serve(
                    self,
                    host: str,
                    port: int,
                    *,
                    token: str | None,
                    read_token: str | None,
                    tokens: dict[str, str] | None,
                    check: None,
                ) -> Server:
                    served.append((host, token, read_token))
                    users.append(tokens)
                    return Server()

        everywhere = ["--host", "0.0.0.0"]
        secret = {"CHRONOGRAPH_TOKEN": "s", "OTHER": "o", "EMPTY": ""}
        empty = {"CHRONOGRAPH_TOKEN": ""}
        cases: list[tuple[list[str], dict[str, str], int, str | None]] = [
            ([], {}, 0, None),
            ([], secret, 0, "s"),
            (["--host", "localhost"], {}, 0, None),
            (["--host", "127.0.0.2"], {}, 0, None),
            (["--host", "::1"], {}, 0, None),
            (["--token-env", "OTHER"], secret, 0, "o"),
            (["--token-env", "EMPTY"], secret, 2, None),
            (["--token-env", "MISSING"], secret, 2, None),
            (["--token-env", "CHRONOGRAPH_TOKEN"], {}, 2, None),
            (everywhere, secret, 0, "s"),
            (everywhere, {}, 2, None),
            (["--host", "::"], {}, 2, None),
            (["--host", "192.0.2.1"], {}, 2, None),
            (["--host", "no such host"], {}, 2, None),
            ([*everywhere, "--token-env", "MISSING"], secret, 2, None),
            ([*everywhere, "--allow-no-token"], {}, 0, None),
            ([*everywhere, "--allow-no-token"], empty, 0, None),
            # The option allows to go without a token, it does not switch one off.
            ([*everywhere, "--allow-no-token"], secret, 0, "s"),
            # A token that allows reading only is protection, too.
            (["--read-token-env", "OTHER"], secret, 0, "s"),
            ([*everywhere, "--read-token-env", "OTHER"], {"OTHER": "o"}, 0, None),
            (["--read-token-env", "MISSING"], secret, 2, None),
            (["--read-token-env", "EMPTY"], secret, 2, None),
            # So is that of a user.
            ([*everywhere, "--user-token-env", "a=b=OTHER"], {"OTHER": "o"}, 0, None),
            (["--user-token-env", "ann=MISSING"], secret, 2, None),
            (["--user-token-env", "ann=EMPTY"], secret, 2, None),
            (["--user-token-env", "OTHER"], secret, 2, None),
            (["--user-token-env", "=OTHER"], secret, 2, None),
            (["--user-token-env", "ann="], secret, 2, None),
            (["--user-token-env", "ann=OTHER", "--user-token-env", "ann=CHRONOGRAPH_TOKEN"], secret, 2, None),
        ]
        for args, env, status, token in cases:
            with (
                self.subTest(args=args, env=env),
                mock.patch.object(_serve, "cg", Library),
                mock.patch.dict(os.environ, plain | env, clear=True),
                contextlib.redirect_stdout(io.StringIO()),
                contextlib.redirect_stderr(io.StringIO()) as err,
            ):
                served.clear()
                users.clear()
                self.assertEqual(command_line.main(["serve", path, *args]), status, err.getvalue())
                host = args[1] if args[:1] == ["--host"] else "127.0.0.1"
                read_token = "o" if "--read-token-env" in args else None
                self.assertEqual(served, [(host, token, read_token)] if status == 0 else [])
                if status == 0:
                    named = {"a=b": "o"} if "--user-token-env" in args else None
                    self.assertEqual(users, [named])
                    protected = token or read_token or named
                    self.assertIn("a token is required" if protected else "no token", err.getvalue())
        with self.assertRaises(SystemExit) as stop, contextlib.redirect_stderr(io.StringIO()):
            command_line.main(["serve", path, "--token-env", "OTHER", "--allow-no-token"])
        self.assertEqual(stop.exception.code, 2)

    def test_interrupted_command_line_completes_requests_in_progress(self) -> None:
        self._interrupt_server("SIGINT")

    def test_terminating_command_line_completes_requests_in_progress(self) -> None:
        self._interrupt_server("SIGBREAK" if sys.platform == "win32" else "SIGTERM")

    def _interrupt_server(self, interrupt: str) -> None:
        origin = self.repo("origin")
        g = cg.Graph()
        g.add_node("a")
        base = origin.publish("main", g.commit("base"), base=None).commit_id
        local = cg.Repository.clone_from(origin, self.root / "local")
        with local.transaction("main", message="next") as w:
            w.add_node("b")
        new = local.get_ref("main")
        # The child runs the command line in its main thread. Once a push waits inside the server
        # for a ref lock held by "another writer", a signal interrupts `wait()`; the lock is
        # released only afterwards, so the push completes only if the command line drains.
        script = textwrap.dedent(
            """
            import _thread
            import signal
            import socket
            import sys
            import threading
            import time

            import chronograph as cg
            from chronograph.__main__ import main

            origin, local = cg.Repository(sys.argv[1]), cg.Repository(sys.argv[2])
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                port = probe.getsockname()[1]
            remote = cg.RemoteRepository(f"http://127.0.0.1:{port}", timeout=60)
            lock = origin.path / "refs" / "main.lock"
            lock.write_text("another writer\\n")
            pushed = []

            def push():
                for _ in range(400):
                    try:
                        remote.refs()
                        break
                    except cg.RepositoryError:
                        time.sleep(0.05)
                pushed.append(local.push(remote, "main"))

            def interrupt():
                new = local.get_ref("main")
                while new not in origin:
                    time.sleep(0.01)
                time.sleep(1.5)
                if sys.argv[3] == "SIGINT":
                    _thread.interrupt_main()
                else:
                    signal.raise_signal(getattr(signal, sys.argv[3]))
                time.sleep(1.5)
                lock.unlink()

            threads = [threading.Thread(target=push), threading.Thread(target=interrupt)]
            for t in threads:
                t.start()
            code = main(["serve", str(origin.path), "--port", str(port)])
            state = (code, origin.get_ref("main"), lock.exists())
            for t in threads:
                t.join()
            print(*state, *pushed)
            """
        )
        child = subprocess.run(
            [*PYTHON, "-I", "-c", script, str(origin.path), str(local.path), interrupt],
            capture_output=True,
            encoding="utf-8",
            timeout=120,
            check=False,
        )
        detail = f"stdout: {child.stdout!r}\nstderr: {child.stderr!r}"
        self.assertEqual(child.returncode, 0, detail)
        self.assertIn("completing the requests in progress", child.stderr, detail)
        # At the moment the command line returned, the push had completed and left no lock.
        url, result = child.stdout.splitlines()
        self.assertTrue(url.startswith("http://127.0.0.1:"), url)
        self.assertEqual(result.split(), ["0", str(new), "False", str(new)], detail)
        self.assertEqual(origin.get_ref("main"), new)
        self.assertNotEqual(new, base)

    def test_processes_push_to_one_server(self) -> None:
        origin = self.repo("origin")
        g = cg.Graph()
        g.add_node("root")
        origin.publish("main", g.commit("root"), base=None)
        script = textwrap.dedent(
            """
            import sys
            import chronograph as cg

            url, path, worker, rounds = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
            remote = cg.RemoteRepository(url, token="k")
            local = cg.Repository.clone_from(remote, path)
            for i in range(rounds):
                while True:
                    tip = local.load(local.fetch(remote, "main")).branch()
                    tip.add_node(f"w{worker}-{i}")
                    new = local.store(tip.commit(f"w{worker}-{i}"))
                    local.update_ref("main", new, expected=local.get_ref("main"))
                    try:
                        local.push(remote, "main")
                        break
                    except cg.NotFastForwardError:
                        continue
            """
        )
        workers, rounds = 3, 5
        with origin.serve(token="k") as server:
            procs = [
                subprocess.Popen(
                    [*PYTHON, "-c", script, server.url, str(self.root / f"w{w}"), str(w), str(rounds)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    encoding="utf-8",
                )
                for w in range(workers)
            ]
            for p in procs:
                _, err = p.communicate(timeout=300)
                self.assertEqual(p.returncode, 0, err)
        tip = origin.checkout("main")
        self.assertEqual(tip.node_count, 1 + workers * rounds)
        self.assertEqual(len(origin.log(tip.commit_id)), 1 + workers * rounds)


def object_file(repo: cg.Repository, commit: str) -> pathlib.Path:
    return repo.path / "objects" / commit[:2] / commit[2:]


def stored(repo: cg.Repository) -> set[str]:
    """The commits whose files are there."""
    return {file.parent.name + file.name for file in (repo.path / "objects").glob("*/*")}


def histories(repo: cg.Repository, tips: Iterable[str]) -> set[str]:
    """The commits that `tips` reach, read from the files as docs/format.md describes them."""
    found: set[str] = set()
    left = list(tips)
    while left:
        commit = left.pop()
        if commit not in found:
            found.add(commit)
            data = object_file(repo, commit).read_bytes()
            # The kind says how many commits this one links to.
            left += [data[at : at + 32].hex() for at in (11, 43)[: data[10]]]
    return found


def ref_files(repo: cg.Repository) -> set[str]:
    files = [f for f in (repo.path / "refs").rglob("*") if f.is_file()]
    return {f.read_text("ascii").strip() for f in files}


def everything(repo: cg.Repository) -> dict[pathlib.Path, tuple[bytes, int]]:
    files = [f for f in repo.path.rglob("*") if f.is_file()]
    return {f: (f.read_bytes(), f.stat().st_mtime_ns) for f in files}


class Repairs(RepoTest):
    def test_reports(self) -> None:
        repo = self.repo()
        base = cg.Graph().commit("base")
        side = base.branch().commit("side")
        tip = cg.merge(base.branch().commit("other"), side, "merge")
        repo.publish("main", tip, base=None)
        repo.publish("side", side, base=None)
        copy = repo.clone_to(self.root / "copy")
        report = repo.verify()
        self.assertEqual((report.ok, report.intact, report.missing, report.damaged, report.refs), (True, 4, [], {}, {}))
        path = object_file(repo, side.commit_id)
        path.unlink()
        path.mkdir()
        looked: list[int] = []
        report = repo.verify(progress=looked.append)
        self.assertEqual(looked, [1, 2, 3, 4])
        self.assertEqual((report.ok, report.intact, report.missing), (False, 3, []))
        self.assertIn("directory", report.damaged[side.commit_id])
        self.assertEqual(report.refs, {"main": [side.commit_id], "side": [side.commit_id]})
        self.assertEqual(report, repo.verify(commit_id=tip.commit_id))
        self.assertEqual(
            repr(report),
            "VerifyReport(intact=3, missing=<0 commits>, damaged=<1 commits>, refs=<2 refs>, "
            "damaged_refs=<0 refs>, files=<0 files>)",
        )
        for source in (tip, copy):
            with self.subTest(source=type(source)):
                done = repo.repair(source)
                self.assertEqual(done.mended, [side.commit_id] if source is tip else [])
                self.assertEqual(done.left, repo.verify())
                self.assertTrue(done.left.ok)
        self.assertEqual(path.read_bytes(), object_file(copy, side.commit_id).read_bytes())
        self.assertFalse(repo.repair(base).mended)

    def test_commits_that_no_ref_reaches(self) -> None:
        repo = self.repo()
        tip = repo.publish("main", cg.Graph().commit("main"), base=None)
        lost = repo.store(tip.branch().commit("lost"))
        object_file(repo, lost).write_bytes(b"")
        self.assertTrue(repo.verify().ok)
        looked: list[int] = []
        report = repo.verify(unreachable=True, progress=looked.append)
        self.assertEqual((report.ok, report.intact, list(report.damaged), report.refs), (False, 1, [lost], {}))
        self.assertEqual(looked, [1, 2])
        with self.assertRaisesRegex(cg.SnapshotFormatError, lost):
            repo.gc()
        with self.assertRaisesRegex(cg.InvalidValueError, "exclude each other"):
            repo.verify(commit_id=lost, unreachable=True)
        path = str(repo.path)
        self.assertEqual(run_command("verify", path)[0], 0)
        status, out, _ = run_command("verify", path, "--unreachable")
        self.assertEqual((status, out.split()[:2]), (1, ["damaged", lost]))
        self.assertEqual(run_command("verify", path, "--unreachable", "--commit", lost)[0], 2)

    def test_damaged_refs(self) -> None:
        repo = self.repo()
        tip = repo.publish("main", cg.Graph().commit("main"), base=None).commit_id
        for name in ("one", "two"):
            repo.update_ref(name, tip, expected=None)
            (repo.path / "refs" / name).write_text("?")
        report = repo.verify()
        self.assertEqual((report.ok, report.intact, list(report.damaged_refs)), (False, 1, ["one", "two"]))
        self.assertIn("damaged_refs=<2 refs>", repr(report))
        self.assertEqual(copy.deepcopy(report), report)
        self.assertEqual(repo.repair(cg.Graph().commit("main")).left, report)
        with self.assertRaisesRegex(cg.SnapshotFormatError, "one"):
            repo.gc()
        status, out, _ = run_command("verify", str(repo.path))
        lines = out.splitlines()
        self.assertEqual((status, len(lines)), (1, 3))
        self.assertTrue(lines[0].startswith("damaged ref one "), lines)
        self.assertEqual(lines[2], "1 intact commit, 0 missing, 0 damaged, 2 damaged refs")
        done = json.loads(run_command("verify", str(repo.path), "--json")[1])
        self.assertEqual(done["damaged_refs"], report.damaged_refs)

    def test_a_server_with_a_damaged_repository(self) -> None:
        line = history(4, 9)
        served, whole = self.repo("served"), self.repo("whole")
        for repo in (served, whole):
            repo.publish("main", line[-1], base=None)
        lost = [line[2].commit_id, line[6].commit_id]
        object_file(served, lost[0]).write_bytes(b"")
        object_file(served, lost[1]).unlink()
        mine = whole.clone_to(self.root / "mine")
        for s in (line[4], line[6]):
            object_file(mine, s.commit_id).unlink()
        with served.serve() as server:
            remote = cg.RemoteRepository(server.url)
            done = mine.repair(remote)
            self.assertEqual((done.mended, done.left.missing), ([], [lost[1]]))
            self.assertEqual(mine.repair(whole).mended, sorted([line[4].commit_id, lost[1]]))
            self.assertEqual(served.repair(mine).mended, sorted(lost))
            self.assertEqual(cg.Repository.clone_from(remote, self.root / "new").verify().intact, 9)

    def test_arguments_and_exceptions(self) -> None:
        repo = self.repo()
        repo.publish("main", history(1, 3)[-1], base=None)
        with self.assertRaisesRegex(TypeError, "progress must be a function, not int"):
            repo.verify(progress=3)  # type: ignore[arg-type]
        with self.assertRaisesRegex(
            TypeError, "source must be a Repository, a RemoteRepository or a Snapshot, not str"
        ):
            repo.repair("copy")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            repo.verify(commit_id="main")

        def stop(looked: int) -> None:
            if looked == 2:
                raise KeyError(looked)

        with self.assertRaises(KeyError):
            repo.verify(progress=stop)
        with cg.cancellation() as token:

            def cancel(looked: int) -> None:
                token.cancel()

            with self.assertRaises(cg.ComputationCancelledError):
                repo.verify(progress=cancel)


def run_command(*args: str, terminal: bool = False) -> tuple[int, str, str]:
    """The exit status, the output and the errors of a command that runs in this process."""
    out, err = io.StringIO(), io.StringIO()
    err.isatty = lambda: terminal  # type: ignore[method-assign]
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        status = command_line.main(args)
    return status, out.getvalue(), err.getvalue()


class Progress(RepoTest):
    def test_functions_tell_how_far_they_are(self) -> None:
        repo = self.repo()
        for version in history(5, 6):
            tip = repo.store(version)
        repo.update_ref("main", tip, expected=None)
        count = len(stored(repo))
        copy = repo.clone_to(self.root / "copy")
        calls: dict[str, Callable[..., Any]] = {
            "gc": repo.gc,
            "repair": lambda **progress: repo.repair(copy, **progress),
            "pack": lambda **progress: repo.pack(min_age_seconds=0, **progress),
        }
        for name, call in calls.items():
            with self.subTest(name):
                with self.assertRaisesRegex(TypeError, "progress must be a function, not int"):
                    call(progress=3)

                def stop(done: int) -> None:
                    raise KeyError(done)

                with self.assertRaises(KeyError):
                    call(progress=stop)
                self.assertEqual(len(stored(repo)), count)
                told: list[int] = []
                call(progress=told.append)
                self.assertEqual((told, told[-1]), (sorted(set(told)), count))

    def test_commands_write_to_a_terminal_only(self) -> None:
        repo = self.repo()
        repo.publish("main", history(5, 6)[-1], base=None)
        copy = str(repo.clone_to(self.root / "copy").path)
        path = str(repo.path)
        commands = {
            "read": ("gc", path),
            "looked at": ("repair", path, copy),
            "packed": ("pack", path, "--min-age", "0"),
        }
        with mock.patch.object(command_line, "_PROGRESS_SECONDS", 0.0):
            self.assertEqual(run_command("verify", path)[2], "")
            for what, command in {**commands, "looked at ": ("verify", path)}.items():
                with self.subTest(command[0]):
                    status, out, err = run_command(*command, "--json", terminal=True)
                    self.assertEqual(status, 0, err)
                    self.assertTrue(json.loads(out))
                    self.assertRegex(err.splitlines()[0], rf"^{what.strip()} \d+ commits? so far$")
        with mock.patch.object(command_line, "_PROGRESS_SECONDS", 3600.0):
            self.assertEqual(run_command("verify", path, terminal=True)[2], "")

    def test_many_loose_commits_are_worth_a_word(self) -> None:
        repo = self.repo()
        repo.publish("main", history(5, 6)[-1], base=None)
        count = len(stored(repo))
        self.assertEqual(repo.gc().loose, count)
        self.assertNotIn("run `pack`", run_command("gc", str(repo.path))[1])
        with mock.patch.object(command_line, "_MANY_FILES", count):
            self.assertIn(f"{count} commits in files of their own: run `pack`", run_command("gc", str(repo.path))[1])
            repo.pack(min_age_seconds=0)
            self.assertEqual(repo.gc().loose, 0)
            self.assertNotIn("run `pack`", run_command("gc", str(repo.path))[1])


def pack_entries(pack: pathlib.Path) -> dict[str, tuple[int, bytes]]:
    """The time and the bytes of every object in a pack, read as docs/format.md describes it."""
    data = pack.read_bytes()
    assert (data[:8], data[8:10], data[-8:]) == (b"CHRPACK\0", b"\1\0", b"CHRPKEND")
    begin, count = struct.unpack("<QQ", data[-56:-40])
    assert begin + 56 * count == len(data) - 56
    assert hashlib.sha256(data[:10] + data[begin:-40]).digest() == data[-40:-8]
    found = {}
    for at in range(begin, len(data) - 56, 56):
        place, length, stored = struct.unpack("<QQQ", data[at + 32 : at + 56])
        found[data[at : at + 32].hex()] = (stored, data[place : place + length])
    assert all(hashlib.sha256(content).hexdigest() == commit for commit, (_, content) in found.items())
    return found


class Packs(RepoTest):
    def packs(self, repo: cg.Repository) -> list[pathlib.Path]:
        return sorted((repo.path / "packs").glob("*.pack"))

    def test_commits_move_into_a_pack(self) -> None:
        repo = self.repo()
        line = history(5, 20)
        for version in line:
            repo.store(version)
        repo.update_ref("main", line[-1].commit_id, expected=None)
        files = {commit: object_file(repo, commit) for commit in stored(repo)}
        before = {commit: (file.stat().st_mtime_ns, file.read_bytes()) for commit, file in files.items()}
        young = repo.pack()
        self.assertEqual((young.packed, young.joined, young.packs), (0, 0, 0))
        report = repo.pack(min_age_seconds=0)
        self.assertEqual(repr(report), f"PackReport(packed={len(before)}, joined=0, packs=1, left=0)")
        self.assertNotEqual(report, young)
        self.assertEqual(repo.pack(min_age_seconds=0), repo.pack(min_age_seconds=0))
        self.assertEqual(stored(repo), set())
        self.assertEqual(pack_entries(self.packs(repo)[0]), before)
        for handle in (repo, cg.Repository(repo.path)):
            self.assertEqual(handle.checkout("main").to_bytes(), line[-1].to_bytes())
            self.assertEqual(len(handle.log(line[-1].commit_id)), len(before))
        self.assertEqual(repo.verify().intact, len(before))
        # What no ref reaches is deleted from a pack, too, and the space is free.
        repo.compact_ref("main")
        removed = repo.gc(min_age_seconds=0)
        self.assertEqual(removed.removed, sorted(before))
        self.assertEqual(removed.freed_bytes, sum(len(content) for _, content in before.values()))
        self.assertEqual(self.packs(repo), [])

    def test_a_little_garbage_stays_in_a_pack(self) -> None:
        repo = self.repo()
        line = history(5, 20)
        repo.publish("main", line[-1], base=None)
        lost = repo.store(line[-1].branch().commit("lost"))
        repo.pack(min_age_seconds=0)
        time.sleep(0.01)
        report = repo.gc(min_age_seconds=0.001)
        self.assertEqual((report.left_in_packs, report.removed), (1, []))
        self.assertIn("left_in_packs=1", repr(report))
        report = repo.gc(min_age_seconds=0)
        self.assertEqual((report.left_in_packs, report.removed), (0, [lost]))

    def test_a_pack_with_a_damaged_index_is_replaced(self) -> None:
        repo = self.repo()
        line = history(5, 20)
        repo.publish("main", line[-1], base=None)
        copy = repo.clone_to(self.root / "copy")
        repo.pack(min_age_seconds=0)
        (pack,) = self.packs(repo)
        entries = pack_entries(pack)
        data = pack.read_bytes()
        pack.write_bytes(data[:-1] + b"?")
        report = repo.verify()
        name = f"packs/{pack.name}"
        self.assertEqual((report.ok, report.missing, report.damaged, list(report.files)), (False, [], {}, [name]))
        self.assertEqual(report.intact, len(entries))
        self.assertEqual(cg.Repository(repo.path).checkout("main").to_bytes(), line[-1].to_bytes())
        done = repo.repair(copy)
        self.assertEqual((done.mended, done.files, done.left.ok, done.left.files), ([], [name], True, {}))
        self.assertIn("files=<1 files>", repr(done))
        (new,) = self.packs(repo)
        self.assertNotEqual(new.name, pack.name)
        self.assertEqual(pack_entries(new), entries)

    def test_arguments_and_errors(self) -> None:
        repo = self.repo(lock_timeout=0.05)
        commit = repo.publish("main", cg.Graph().commit(), base=None).commit_id
        for wrong in (-1.0, math.nan, math.inf):
            with self.subTest(wrong), self.assertRaisesRegex(cg.InvalidValueError, "min_age_seconds"):
                repo.pack(min_age_seconds=wrong)
        with self.assertRaises(TypeError):
            repo.pack(0)  # type: ignore[call-arg]
        lock = repo.path / "gc.lock"
        lock.write_text("1")
        with self.assertRaisesRegex(cg.RepositoryLockedError, "gc.lock"):
            repo.pack(min_age_seconds=0)
        self.assertEqual(stored(repo), {commit})

    def test_command_line(self) -> None:
        repo = self.repo()
        line = history(5, 6)
        repo.publish("main", line[-1], base=None)
        copy = repo.clone_to(self.root / "copy")
        count = len(stored(repo))
        path = str(repo.path)

        def run(*args: str, status: int = 0) -> str:
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                self.assertEqual(command_line.main(args), status, err.getvalue())
            return out.getvalue() + err.getvalue()

        self.assertEqual(run("pack", path), "packed 0 commits and joined 0 packs; 0 packs now\n")
        self.assertEqual(
            run("pack", path, "--min-age", "0"), f"packed {count} commits and joined 0 packs; 1 pack now\n"
        )
        self.assertEqual(json.loads(run("pack", path, "--json")), {"packed": 0, "joined": 0, "packs": 1, "left": 0})
        self.assertIn("min_age_seconds", run("pack", path, "--min-age", "-1", status=2))
        self.assertIn("error", run("pack", str(self.root / "gone"), status=1))
        (pack,) = self.packs(repo)
        pack.write_bytes(pack.read_bytes()[:-1])
        out = run("verify", path, status=1).splitlines()
        self.assertRegex(out[0], f"^damaged packs/{pack.name} .")
        self.assertEqual(out[1:], [f"{count} intact commits, 0 missing, 0 damaged, 1 damaged file besides"])
        done = json.loads(run("repair", path, str(copy.path), "--json"))
        self.assertEqual((done["mended"], done["mended_files"]), ([], [f"packs/{pack.name}"]))
        self.assertEqual((done["ok"], done["files"], done["intact"]), (True, {}, count))


class GarbageCollection(RepoTest):
    def test_the_commits_of_a_deleted_ref_are_deleted(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_node("a")
        base = repo.publish("main", g.commit("base"), base=None)
        with repo.transaction("main", message="main") as work:
            work.add_node("b")
        branch = base.branch()
        for name in ("x", "y"):
            branch.add_node(name)
            tip = branch.commit(name)
        trial = repo.publish("trial", tip, base=None).commit_id
        exclusive = histories(repo, [trial]) - {base.commit_id}
        self.assertEqual(len(exclusive), 2)
        repo.update_ref("trial", None, expected=trial)

        recent = repo.gc()
        self.assertEqual((recent.reachable, recent.recent, recent.removed), (2, 2, []))
        before = everything(repo)
        preview = repo.gc(min_age_seconds=0, dry_run=True)
        self.assertEqual(everything(repo), before)
        size = sum(object_file(repo, commit).stat().st_size for commit in exclusive)
        report = repo.gc(min_age_seconds=0)
        for result, dry_run in [(preview, True), (report, False)]:
            self.assertEqual((result.removed, result.dry_run), (sorted(exclusive), dry_run))
            self.assertEqual((result.reachable, result.recent), (2, 0))
            self.assertEqual((result.freed_bytes, result.temporary_files), (size, 0))
        self.assertEqual(
            repr(report),
            f"GcReport(reachable=2, recent=0, left_in_packs=0, removed=<2 commits>, freed_bytes={size}, "
            "loose=2, temporary_files=0, dry_run=False)",
        )
        self.assertNotEqual(preview, report)
        self.assertEqual(repo.gc(min_age_seconds=0), repo.gc(min_age_seconds=0))
        self.assertEqual(stored(repo), histories(repo, [repo.checkout("main").commit_id]))
        for handle in (repo, cg.Repository(repo.path)):
            for name, commit in handle.refs().items():
                self.assertEqual(handle.load(commit).commit_id, commit, name)
                self.assertEqual(len(handle.log(commit)), 2)
            for commit in exclusive:
                self.assertNotIn(commit, handle)
                with self.assertRaises(cg.CommitNotFoundError):
                    handle.load(commit)
        # The same history can be stored again and has the same ID.
        self.assertEqual(repo.publish("trial", tip, base=None).commit_id, trial)

    def test_a_reader_sees_what_another_handle_has_collected(self) -> None:
        reader = self.repo()
        g = cg.Graph()
        g.add_node("a")
        base = reader.publish("main", g.commit("base"), base=None).commit_id
        g.add_node("b")
        trial = reader.publish("trial", g.commit("trial"), base=None).commit_id
        unknown = "0" * 64
        with reader.serve(token="k") as server:
            remote = cg.RemoteRepository(server.url, token="k")

            def look() -> list[list[bool]]:
                commits = (base, trial, unknown)
                found = [[commit in place for commit in commits] for place in (reader, remote)]
                self.assertEqual(found[0], [object_file(reader, commit).is_file() for commit in commits])
                return found

            self.assertEqual(look(), [[True, True, False]] * 2)
            other = cg.Repository(reader.path)
            other.update_ref("trial", None, expected=trial)
            self.assertEqual(look(), [[True, True, False]] * 2)
            self.assertEqual(other.gc(min_age_seconds=0).removed, [trial])
            self.assertEqual(look(), [[True, False, False]] * 2)
            # The reader keeps what it has in memory, and can store it again.
            again = reader.load(trial)
            self.assertTrue(again.has_node("b"))
            self.assertEqual(look(), [[True, False, False]] * 2)
            self.assertEqual(reader.store(again), trial)
            self.assertEqual(look(), [[True, True, False]] * 2)

            for key in (None, 7, "main", base[:-1], base.encode()):
                self.assertNotIn(key, reader)
                self.assertNotIn(key, remote)
            with self.assertRaisesRegex(cg.RepositoryError, "token"):
                self.assertNotIn(base, cg.RemoteRepository(server.url))
        with self.assertRaises(cg.RepositoryError):
            self.assertNotIn(base, cg.RemoteRepository(server.url, timeout=2))

    def test_collections_follow_the_documented_rules(self) -> None:
        rng = random.Random(443)
        for seed in range(12):
            repo = self.repo(f"model-{seed}")
            versions = [cg.Graph().commit("root")]
            for i in range(40):
                a, b = rng.choice(versions[-8:]), rng.choice(versions[-8:])
                if rng.random() < 0.3:
                    versions.append(cg.merge(a, b, f"m{i}"))
                else:
                    g = a.branch()
                    g.add_node(f"n{i}")
                    versions.append(g.commit(f"c{i}"))
                repo.store(versions[-1])
            for name in ("main", "team/a", "team/b"):
                repo.update_ref(name, rng.choice(versions).commit_id, expected=None)
            keep = [rng.choice(versions).commit_id for _ in range(rng.randrange(3))]
            # Every commit gets an age, most of them more than the hour that is the default.
            now, young = time.time(), set()
            for commit in stored(repo):
                age = rng.choice([10, 1800, 5400, 90_000, 90_000, 90_000, 90_000, 90_000])
                os.utime(object_file(repo, commit), (now - age, now - age))
                if age < 3600:
                    young.add(commit)
            reachable = histories(repo, ref_files(repo) | set(keep))
            recent = histories(repo, young) - reachable
            removed = stored(repo) - reachable - recent
            size = sum(object_file(repo, commit).stat().st_size for commit in removed)
            for dry_run in (True, False):
                report = repo.gc(keep_commits=iter(keep), dry_run=dry_run)
                self.assertEqual(report.removed, sorted(removed))
                self.assertEqual((report.reachable, report.recent), (len(reachable), len(recent)))
                self.assertEqual(report.freed_bytes, size)
            self.assertEqual(stored(repo), reachable | recent)
            fresh = cg.Repository(repo.path)
            for commit in reachable | recent:
                fresh.load(commit)

    def test_nothing_is_deleted_on_errors(self) -> None:
        repo = self.repo(lock_timeout=0.05)
        g = cg.Graph()
        g.add_node("a")
        main = repo.publish("main", g.commit("base"), base=None).commit_id
        g.add_node("b")
        other = repo.store(g.commit("other"))
        unknown = "0" * 64
        cases: list[tuple[dict[str, Any], type[Exception]]] = [
            ({"keep_commits": ["abc"]}, cg.InvalidValueError),
            ({"keep_commits": [unknown]}, cg.CommitNotFoundError),
            ({"min_age_seconds": -1.0}, cg.InvalidValueError),
            ({"min_age_seconds": math.nan}, cg.InvalidValueError),
            ({"min_age_seconds": math.inf}, cg.InvalidValueError),
            ({"keep_commits": 1}, TypeError),
            ({"keep_commits": [1]}, TypeError),
        ]
        for arguments, error in cases:
            with self.subTest(arguments), self.assertRaises(error):
                repo.gc(**{"min_age_seconds": 0, **arguments})
        # One ID is not taken apart, and an empty text (of a variable that is not set, say) is an error,
        # as is what a lookup of a missing ref returns.
        for one in (other, other.encode(), "", b"", repo.get_ref("missing")):
            given: dict[str, Any] = {"min_age_seconds": 0, "keep_commits": one}
            message = f"keep_commits must be an iterable of commit IDs, not {type(one).__name__}$"
            with self.subTest(one), self.assertRaisesRegex(TypeError, message):
                repo.gc(**given)
        file = object_file(repo, main)
        whole = file.read_bytes()
        file.write_bytes(whole[:-1] + bytes([whole[-1] ^ 1]))
        with self.assertRaisesRegex(cg.SnapshotFormatError, main):
            repo.gc(min_age_seconds=0)
        file.write_bytes(whole)
        lock = repo.path / "gc.lock"
        lock.write_text("1")
        with self.assertRaisesRegex(cg.RepositoryLockedError, "gc.lock"):
            repo.gc(min_age_seconds=0)
        self.assertIn(other, repo)
        lock.unlink()
        self.assertEqual(repo.gc(min_age_seconds=0).removed, [other])

    def test_the_history_of_a_ref_can_be_shortened(self) -> None:
        for seed in range(4):
            repo = self.repo(f"short-{seed}")
            versions = history(seed, 12)
            old = repo.publish("main", versions[-1], base=None).commit_id
            tip = repo.compact_ref("main", keep_last=3)
            self.assertEqual(repo.get_ref("main"), tip.commit_id)
            self.assertNotEqual(tip.commit_id, old)
            kept = versions[-4:]
            log = repo.log(tip.commit_id)
            self.assertEqual([c.message for c in log], [v.message for v in kept])
            # The root has the time of its version, which can come from an earlier commit.
            self.assertEqual([c.timestamp for c in log[1:]], [v.timestamp for v in kept[1:]])
            self.assertEqual(log[0].timestamp, kept[0].without_history().timestamp)
            self.assertIsNone(log[0].parent)
            self.assertEqual(sorted(repo.gc(min_age_seconds=0).removed), sorted(v.commit_id for v in versions))
            fresh = cg.Repository(repo.path)
            for commit, version in zip(log, kept, strict=True):
                self.assertEqual(fresh.load(commit.commit_id).content_digest(), version.content_digest())
            self.assertEqual(repo.compact_ref("main", keep_last=3).commit_id, tip.commit_id)
            # Whoever still works on the old history is told so.
            g = versions[-1].branch()
            g.add_node("late")
            with self.assertRaises(cg.LineageError):
                repo.publish("main", g.commit("late"), base=old)
            self.assertEqual(repo.compact_ref("main").depth, 0)
        with self.assertRaises(cg.RefNotFoundError):
            repo.compact_ref("missing")
        with self.assertRaisesRegex(cg.LimitExceededError, "keep_last"):
            repo.compact_ref("main", keep_last=-1)

    def test_command_line(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        main = repo.publish("main", g.commit("main"), base=None)
        g.add_node("a")
        first = repo.store(g.commit("first"))
        second = repo.store(main.branch().commit("second"))
        sizes = {commit: object_file(repo, commit).stat().st_size for commit in (first, second)}

        def run(*args: str, status: int = 0) -> str:
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                self.assertEqual(command_line.main(["gc", *args]), status, err.getvalue())
            self.assertEqual(bool(err.getvalue()), status != 0)
            return out.getvalue() + err.getvalue()

        path = str(repo.path)
        self.assertEqual(
            run(path), "deleted 0 commits (0 bytes) and 0 temporary files; kept 1 reachable commit and 2 recent ones\n"
        )
        total = sum(sizes.values())
        self.assertEqual(
            run(path, "--dry-run", "--min-age", "0"),
            f"would delete 2 commits ({total} bytes) and 0 temporary files; "
            "would keep 1 reachable commit and 0 recent ones\n",
        )
        done = subprocess.run(
            [sys.executable, "-I", "-m", "chronograph", "gc", path, "--min-age", "0", "--keep", first, "--json"],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual((done.returncode, done.stderr), (0, ""))
        self.assertEqual(
            json.loads(done.stdout),
            {
                "reachable": 2,
                "recent": 0,
                "left_in_packs": 0,
                "removed": [second],
                "freed_bytes": sizes[second],
                "loose": 2,
                "temporary_files": 0,
                "dry_run": False,
            },
        )
        self.assertEqual(stored(repo), {main.commit_id, first})
        self.assertIn("no such ref: abc", run(path, "--keep", "abc", status=1))
        self.assertIn("would delete 1 commit ", run(path, "--dry-run", "--min-age", "0", "--keep", "main"))
        self.assertIn("min_age_seconds", run(path, "--min-age", "-1", status=2))
        self.assertIn("not a chronograph repository", run(str(self.root / "missing"), status=1))
        self.assertEqual(stored(repo), {main.commit_id, first})

    def test_processes_work_during_collections(self) -> None:
        repo = self.repo(lock_timeout=60)
        script = textwrap.dedent(
            """
            import pathlib, random, sys, time
            import chronograph as cg

            path, url, worker, rounds = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
            repo = cg.Repository(path, lock_timeout=60)
            if worker < 0:
                removed, begin = 0, time.monotonic()
                while not pathlib.Path(path + ".done").exists():
                    removed += len(repo.gc(min_age_seconds=0).removed)
                    # A push needs two requests without a whole collection between them, a hundred times at
                    # most. On a busy machine this process does not wait for its turn as often as the others.
                    late = time.monotonic() - begin - 2
                    time.sleep(random.uniform(0, min(max(late, 0) / 10, 1)))
                print(removed)
                sys.exit()

            def increment(tip):
                g = cg.Graph() if tip is None else tip.branch()
                if tip is None:
                    g.add_node("counter")
                value = 0 if tip is None else tip.node_attr("counter", "value")
                g.set_node_attr("counter", "value", value + 1)
                return g.commit("increment")

            local = cg.Repository.init(f"{path}.{worker}")
            remote = cg.RemoteRepository(url)
            for i in range(rounds):
                # Everybody counts in one ref,
                repo.update("main", increment)
                # and has refs that come and go, whose next commits build on garbage.
                for name, target in ((f"own/{worker}", repo), (f"pushed/{worker}", local)):
                    with target.transaction(name, message=f"{i}") as g:
                        g.add_node(f"{i}")
                    if target is local:
                        local.push(remote, name)
                    tip = cg.Repository(path).checkout(name)
                    assert tip.has_node(f"{i}"), (name, i)
                    if i % 3 != 2:
                        repo.update_ref(name, None, expected=tip.commit_id)
            """
        )
        workers, rounds = 3, 9
        with repo.serve() as server:

            def start(worker: int) -> subprocess.Popen[str]:
                return subprocess.Popen(
                    [sys.executable, "-c", script, str(repo.path), server.url, str(worker), str(rounds)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    errors="replace",
                )

            running = [start(worker) for worker in range(workers)]
            collectors = [start(-1), start(-2)]
            results = [process.communicate(timeout=300) for process in running]
            pathlib.Path(f"{repo.path}.done").touch()
            results += [process.communicate(timeout=300) for process in collectors]
        for process, (_, err) in zip(running + collectors, results, strict=True):
            self.assertEqual(process.returncode, 0, err)
        last = repo.gc(min_age_seconds=0)
        self.assertGreater(sum(int(out) for out, _ in results[workers:]) + len(last.removed), 0)
        self.assertEqual(last.recent, 0)
        fresh = cg.Repository(repo.path)
        self.assertEqual(counter(fresh.checkout("main")), workers * rounds)
        self.assertEqual(len(fresh.refs()), 1 + 2 * workers)
        for name in fresh.refs():
            fresh.checkout(name)
        self.assertEqual(stored(repo), histories(repo, ref_files(repo)))
        self.assertEqual(list(repo.path.rglob("*.tmp")), [])


class Failures(RepoTest):
    def test_corruption_is_detected(self) -> None:
        repo = self.repo()
        tip = history(5, commits=4)[-1]
        repo.store(tip)
        objects = sorted(p for p in (repo.path / "objects").rglob("*") if p.is_file())
        self.assertEqual(len(objects), 4)
        victim = objects[0]
        data = bytearray(victim.read_bytes())
        data[len(data) // 2] ^= 0x01
        victim.write_bytes(bytes(data))
        with self.assertRaises(cg.SnapshotFormatError):
            cg.Repository(repo.path).load(tip.commit_id)
        # The handle that stored the history returns it from memory until it forgets it.
        self.assertEqual(repo.load(tip.commit_id).commit_id, tip.commit_id)
        repo.forget()
        with self.assertRaises(cg.SnapshotFormatError):
            repo.load(tip.commit_id)
        repo.update_ref("main", tip.commit_id, expected=None)
        (repo.path / "refs" / "main").write_text("not a commit id\n")
        with self.assertRaises(cg.SnapshotFormatError):
            repo.get_ref("main")

    def test_well_formed_objects_that_do_not_apply_are_rejected(self) -> None:
        repo = self.repo()
        g = cg.Graph()
        g.add_node("a")
        root = g.commit("root")
        repo.store(root)

        def plant(changes: bytes, message: str) -> str:
            """Writes a correctly named change object on top of ``root``; returns its ID."""
            data = b"CHRCOMIT" + struct.pack("<H", 1) + b"\x01" + bytes.fromhex(root.commit_id)
            data += text(message) + b"\x00" + changes
            commit_id = hashlib.sha256(data).hexdigest()
            target = repo.path / "objects" / commit_id[:2] / commit_id[2:]
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
            return commit_id

        # An edge to a node the parent does not have does not apply.
        dangling = plant(varint(0) * 2 + varint(1) + text("a") + text("ghost") + varint(1) + varint(0) * 4, "edge")
        self.assertIn(dangling, repo)
        self.assertEqual([c.message for c in repo.log(dangling)], ["root", "edge"])
        with self.assertRaisesRegex(cg.SnapshotFormatError, "does not apply"):
            cg.Repository(repo.path).load(dangling)
        # Removing a node the parent does not have is a no-op under the three-way rule, so the
        # rebuilt commit has no changes and a different ID.
        noop = plant(varint(0) + varint(1) + text("missing") + varint(0) * 5, "remove")
        with self.assertRaisesRegex(cg.SnapshotFormatError, "does not reproduce its ID"):
            cg.Repository(repo.path).load(noop)
        # Trailing bytes and truncation.
        empty = varint(0) * 7
        for bad in (empty + b"\x00", empty[:-1], b"\x02"):
            with self.subTest(bad=bad), self.assertRaises(cg.SnapshotFormatError):
                cg.Repository(repo.path).load(plant(bad, "bad"))
        self.assertEqual(cg.Repository(repo.path).load(plant(empty, "empty")).message, "empty")

    def test_a_history_that_leads_in_circles_is_a_format_error(self) -> None:
        repo = self.repo()
        root = repo.publish("main", cg.Graph().commit("root"), base=None).commit_id
        circle = "b" * 64

        class Hostile(http.server.BaseHTTPRequestHandler):
            requests = 0

            def do_GET(self) -> None:
                Hostile.requests += 1
                data = f"{circle}\n" if self.path.startswith("/refs/") else f"{circle}\nnext {circle}\n"
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data.encode())

            def log_message(self, format: str, *args: object) -> None:
                pass

        with http.server.HTTPServer(("127.0.0.1", 0), Hostile) as server:
            thread = threading.Thread(target=server.serve_forever, args=(0.01,))
            thread.start()
            try:
                remote = cg.RemoteRepository(f"http://127.0.0.1:{server.server_port}", timeout=5)
                for call in (repo.fetch, repo.pull):
                    with self.subTest(call=call), self.assertRaisesRegex(cg.SnapshotFormatError, "listed incorrectly"):
                        call(remote, "main")
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(Hostile.requests, 4)
        # A corrupted object whose header names itself as the parent.
        target = repo.path / "objects" / circle[:2] / circle[2:]
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"CHRCOMIT" + struct.pack("<H", 1) + b"\x01" + bytes.fromhex(circle))
        with self.assertRaisesRegex(cg.SnapshotFormatError, "leads back"):
            repo.is_ancestor(root, circle)
        (repo.path / "refs" / "bad").write_text(circle + "\n")
        with self.assertRaisesRegex(cg.SnapshotFormatError, "leads back"):
            repo.push(self.repo("other"), "bad")
        with repo.serve() as served, self.assertRaisesRegex(cg.SnapshotFormatError, "leads back"):
            self.repo("other").fetch(cg.RemoteRepository(served.url), "bad")

    def test_a_decreasing_stored_timestamp_is_a_format_error(self) -> None:
        repo = self.repo()
        root = cg.Graph().commit("root", timestamp=3)
        repo.store(root)
        # A well-formed, correctly named change object at time 1 on a parent at time 3.
        data = b"CHRCOMIT" + struct.pack("<H", 1) + b"\x01" + bytes.fromhex(root.commit_id)
        data += text("child") + b"\x01" + varint(zigzag(1)) + varint(0) * 7
        commit_id = hashlib.sha256(data).hexdigest()
        target = repo.path / "objects" / commit_id[:2] / commit_id[2:]
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        with self.assertRaisesRegex(cg.SnapshotFormatError, commit_id):
            cg.Repository(repo.path).load(commit_id)
        # The same timestamp in a direct commit is still an argument error.
        with self.assertRaises(cg.InvalidValueError) as caught:
            root.branch().commit("child", timestamp=1)
        self.assertNotIsInstance(caught.exception, cg.SnapshotFormatError)

    def test_membership_checks_release_the_interpreter(self) -> None:
        repo = self.repo()
        ids = [repo.store(s) for s in history(6, commits=3)]
        self.assertIn(ids[-1], repo)
        self.assertNotIn("f" * 64, repo)
        self.assertNotIn("not an id", repo)
        self.assertNotIn(42, repo)
        if not getattr(sys, "_is_gil_enabled", lambda: True)():
            self.skipTest("no GIL to release")
        self.assertTrue(others_run_during(lambda: ids[0] in repo))

    def test_paths_locks_and_timeouts(self) -> None:
        with self.assertRaises(cg.RepositoryError) as caught:
            cg.Repository(self.root / "missing")
        self.assertIsInstance(caught.exception, OSError)
        self.assertEqual(caught.exception.errno, errno.ENOENT)
        self.assertIn("missing", str(caught.exception))
        repo = self.repo(lock_timeout=0.05)
        self.assertEqual(repo.lock_timeout, 0.05)
        tip = repo.store(cg.Graph().commit())
        (repo.path / "refs" / "main.lock").write_text("12345\n")
        with self.assertRaises(cg.RepositoryLockedError) as locked:
            repo.update_ref("main", tip, expected=None)
        self.assertIsInstance(locked.exception, TimeoutError)
        self.assertIn("main.lock", str(locked.exception))
        (repo.path / "refs" / "main.lock").unlink()
        repo.update_ref("main", tip, expected=None)
        for bad in [-1.0, float("nan"), float("inf")]:
            with self.subTest(timeout=bad), self.assertRaises(cg.InvalidValueError):
                cg.Repository(repo.path, lock_timeout=bad)
        with self.assertRaisesRegex(cg.InvalidValueError, r"< 2\*\*64.*1e300"):
            cg.Repository(repo.path, lock_timeout=1e300)

    def test_relative_paths_are_resolved_once(self) -> None:
        tips = {}
        for name in ("a", "b"):
            g = cg.Graph()
            g.add_node(f"in-{name}")
            tips[name] = self.repo(f"{name}/repo").publish("main", g.commit(name), base=None).commit_id
        # The working directory is process-wide: change it in a child process only.
        script = textwrap.dedent(
            """
            import os
            import pickle
            import sys
            import chronograph as cg

            first = os.getcwd()
            repo = cg.Repository("repo")
            assert repo.path.is_absolute() and str(repo.path) == os.path.join(first, "repo"), repo.path
            main = repo.get_ref("main")
            os.chdir(sys.argv[1])
            assert repo.refs() == {"main": main}
            g = repo.checkout("main").branch()
            g.add_node("published")
            published = repo.publish("main", g.commit("from the child"), base=main).commit_id
            copy = pickle.loads(pickle.dumps(repo))
            assert copy.path == repo.path and copy.get_ref("main") == published
            with repo.serve() as server:
                assert cg.RemoteRepository(server.url).refs() == {"main": published}
            assert cg.Repository("repo").get_ref("main") != published
            print(published)
            """
        )
        child = subprocess.run(
            [*PYTHON, "-I", "-c", script, str(self.root / "b")],
            cwd=self.root / "a",
            capture_output=True,
            encoding="utf-8",
            timeout=120,
            check=False,
        )
        self.assertEqual(child.returncode, 0, child.stderr)
        published = child.stdout.strip()
        self.assertEqual(cg.Repository(self.root / "a" / "repo").get_ref("main"), published)
        self.assertTrue(cg.Repository(self.root / "a" / "repo").checkout("main").has_node("published"))
        self.assertEqual(cg.Repository(self.root / "b" / "repo").get_ref("main"), tips["b"])

    def test_pickle_and_repr(self) -> None:
        repo = self.repo(lock_timeout=2.5)
        again = pickle.loads(pickle.dumps(repo))
        self.assertEqual((again.path, again.lock_timeout), (repo.path, 2.5))
        self.assertIsInstance(repo.path, pathlib.Path)
        self.assertEqual(os.fspath(repo.path), str(self.root / "repo"))
        self.assertTrue(repr(repo).startswith("Repository("))


if __name__ == "__main__":
    unittest.main()
