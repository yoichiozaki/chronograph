"""Tells whether a call releases the interpreter."""

from __future__ import annotations

import sys
import threading
import time
from collections.abc import Callable


def others_run_during(op: Callable[[], object], within: float = 5.0) -> bool:
    """Whether another Python thread runs while ``op`` runs in this one. Timeslicing is suppressed
    meanwhile (the switch interval outlasts the attempts), so on a GIL build the other thread only
    runs if ``op`` releases the interpreter. ``op`` repeats for up to ``within`` seconds: waking the
    other thread can take longer than one call on a busy machine."""
    ready, go, ran = threading.Event(), threading.Event(), threading.Event()

    def other() -> None:
        ready.set()
        go.wait()
        ran.set()

    thread = threading.Thread(target=other)
    thread.start()
    ready.wait()
    interval = sys.getswitchinterval()
    sys.setswitchinterval(30)
    try:
        go.set()
        deadline = time.monotonic() + within
        op()
        while not ran.is_set() and time.monotonic() < deadline:
            op()
        seen = ran.is_set()
    finally:
        sys.setswitchinterval(interval)
        thread.join()
    return seen
