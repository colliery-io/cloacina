"""Wait for a condition, with a time limit."""

from __future__ import annotations

import subprocess
import time
import urllib.request
from collections.abc import Callable
from typing import TypeVar

T = TypeVar("T")


def wait_until(ready: Callable[[], T], timeout_s: float, interval_s: float = 1.0) -> T:
    """Call `ready` until it gives a true value, or until the time is over.
    Returns the last value, so a false value means that the time was over."""
    deadline = time.time() + timeout_s
    while True:
        value = ready()
        if value or time.time() >= deadline:
            return value
        time.sleep(interval_s)


def wait_for(what: str, ready: Callable[[], T], timeout_s: float = 120.0, interval_s: float = 1.0) -> T:
    """`wait_until`, but raise an error that names `what` when the time is over."""
    value = wait_until(ready, timeout_s, interval_s)
    if not value:
        raise AssertionError(f"timed out after {timeout_s:.0f} s waiting for {what}; last: {value!r}")
    return value


def http_answers(url: str, timeout_s: float = 1.0) -> bool:
    """True when a GET of the URL gives a status of 2xx or 3xx."""
    try:
        with urllib.request.urlopen(url, timeout=timeout_s):
            return True
    except Exception:
        return False


def wait_http(
    url: str,
    timeout_s: float = 30.0,
    proc: subprocess.Popen | None = None,
    interval_s: float = 0.5,
    request_timeout_s: float = 1.0,
) -> bool:
    """Wait until the URL answers. Returns False when the time is over, or
    when `proc`, the process that must answer, ends first."""
    def ready() -> str:
        if http_answers(url, request_timeout_s):
            return "answered"
        return "ended" if proc is not None and proc.poll() is not None else ""

    return wait_until(ready, timeout_s, interval_s) == "answered"


def require_http(
    url: str,
    label: str,
    timeout_s: float = 30.0,
    proc: subprocess.Popen | None = None,
    interval_s: float = 0.5,
    request_timeout_s: float = 1.0,
) -> None:
    """`wait_http`, but raise an error that names `label` when the URL does
    not answer."""
    if wait_http(url, timeout_s, proc, interval_s, request_timeout_s):
        return
    if proc is not None and proc.poll() is not None:
        raise RuntimeError(f"{label} exited with code {proc.returncode} before {url} answered")
    raise RuntimeError(f"{label} at {url} did not answer within {timeout_s:g} s")
