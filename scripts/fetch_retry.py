"""One request with retries, for the checks that open an outside address
(CLOACINA-T-1687).

A check that made one request failed on one short fault of the other side:
a merge queue run failed on `HTTP Error 503` from GitHub, and the address
answered 200 a few minutes later.

`fetch(url)` gives the answer of `url`. When a try fails:

- HTTP 408, 425, 429 and each 5xx: the next try, up to TRIES tries, with
  the waits of WAITS between them;
- a different HTTP status (404, for example): no more tries. A wait does not
  change it;
- a host name that does not resolve: one more try;
- each other fault (a timeout, a connection reset): the next try, up to
  TRIES tries.

One try waits TIMEOUT seconds for the answer at most. The longest time for
one address is TRIES x TIMEOUT plus the waits: 57 seconds.

Each try that fails is a line on stderr. The error of the last try goes to
the caller as it is, so a caller can still read the status of an HTTPError.

Used by `check_install_address.py`, `check_package_links.py`,
`check_latest_release.py` and the crates.io reads of `provider_wave.py`.
Standard library only.
"""

from __future__ import annotations

import http.client
import socket
import sys
import time
import urllib.error
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass

TRIES = 4
# The wait in seconds after try 1, 2 and 3.
WAITS = (2, 5, 10)
TIMEOUT = 10
# The HTTP statuses below 500 that a wait can change.
RETRY_STATUS = (408, 425, 429)


@dataclass(frozen=True)
class Answer:
    """What an address gave: `url` is the address after each redirect."""

    url: str
    body: bytes


def open_once(url: str, headers: dict[str, str], limit: int | None) -> Answer:
    """One request. `limit` is the most bytes of the body to read."""
    request = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
        return Answer(response.geturl(), response.read(limit))


def tries_after(error: Exception) -> int:
    """How many tries an address gets in all, when a try ends with `error`."""
    if isinstance(error, urllib.error.HTTPError):
        return TRIES if error.code in RETRY_STATUS or error.code >= 500 else 1
    if isinstance(error, urllib.error.URLError) and isinstance(error.reason, socket.gaierror):
        return 2
    return TRIES


def fetch(url: str, *, headers: dict[str, str] | None = None, limit: int | None = None,
          get: Callable[[str, dict[str, str], int | None], Answer] | None = None,
          sleep: Callable[[float], None] | None = None) -> Answer:
    """The answer of `url`, with the retries of this module. Raises the
    error of the last try, an OSError. `get` and `sleep` take the place of
    the request and of the wait in a test."""
    get = get or open_once
    sleep = sleep or time.sleep
    attempt = 0
    while True:
        attempt += 1
        try:
            return get(url, headers or {}, limit)
        except (OSError, http.client.HTTPException) as error:
            if attempt >= tries_after(error):
                if attempt > 1:
                    print(f"try {attempt} of {url} failed: {error}; no more tries",
                          file=sys.stderr)
                if isinstance(error, OSError):
                    raise
                raise OSError(f"{type(error).__name__}: {error}") from error
            wait = WAITS[attempt - 1]
            print(f"try {attempt} of {url} failed: {error}; the next try is in {wait} s",
                  file=sys.stderr)
            sleep(wait)
