"""Fixtures for tests that run repository scripts in this interpreter."""

import contextlib
import io
import tempfile
import unittest
from collections.abc import Callable, Iterator
from pathlib import Path


def temporary_directory(case: unittest.TestCase, *, ignore_cleanup_errors: bool = False) -> Path:
    return Path(case.enterContext(tempfile.TemporaryDirectory(ignore_cleanup_errors=ignore_cleanup_errors)))


@contextlib.contextmanager
def quiet() -> Iterator[io.StringIO]:
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as errors:
        yield errors


def run_script(main: Callable[[list[str]], int], *args: str) -> tuple[int, str]:
    with quiet() as errors:
        code = main(list(args))
    return code, errors.getvalue()
