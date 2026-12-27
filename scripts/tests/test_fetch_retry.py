"""Unit tests of `scripts/fetch_retry.py` (CLOACINA-T-1687).

    python3 -I scripts/tests/test_fetch_retry.py

Standard library only. No test uses the network and no test waits: each one
gives `fetch` a function in place of the request and in place of the sleep.
"""

from __future__ import annotations

import contextlib
import http.client
import io
import os
import socket
import sys
import unittest
import urllib.error
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_install_address  # noqa: E402
import check_latest_release  # noqa: E402
import check_package_links  # noqa: E402
import fetch_retry  # noqa: E402

URL = "https://host.example/install.sh"
OK = fetch_retry.Answer(URL, b"the script")


def status(code: int, reason: str) -> urllib.error.HTTPError:
    return urllib.error.HTTPError(URL, code, reason, http.client.HTTPMessage(), None)


def no_host() -> urllib.error.URLError:
    return urllib.error.URLError(socket.gaierror(socket.EAI_NONAME, "Name or service not known"))


class Server:
    """Gives each item of `answers` in turn: an Answer, or an error to raise."""

    def __init__(self, *answers: object) -> None:
        self.answers = list(answers)
        self.calls: list[tuple[str, dict[str, str], int | None]] = []
        self.waits: list[float] = []

    def get(self, url: str, headers: dict[str, str], limit: int | None) -> fetch_retry.Answer:
        self.calls.append((url, headers, limit))
        answer = self.answers.pop(0)
        if isinstance(answer, Exception):
            raise answer
        return answer

    def fetch(self, **options: object) -> fetch_retry.Answer:
        with contextlib.redirect_stderr(io.StringIO()) as self.log:
            return fetch_retry.fetch(URL, get=self.get, sleep=self.waits.append, **options)


class FetchRetry(unittest.TestCase):
    def test_a_503_and_then_a_200_is_an_answer(self):
        """The fault of the merge queue run: one 503 from GitHub."""
        server = Server(status(503, "Backend.max_conn reached"), OK)
        self.assertEqual(server.fetch(), OK)
        self.assertEqual(len(server.calls), 2)
        self.assertEqual(server.waits, [2])
        self.assertIn("try 1 of", server.log.getvalue())
        self.assertIn("503", server.log.getvalue())

    def test_a_first_answer_makes_one_request_and_no_wait(self):
        server = Server(OK)
        self.assertEqual(server.fetch(), OK)
        self.assertEqual(len(server.calls), 1)
        self.assertEqual(server.waits, [])

    def test_a_503_each_time_fails_after_four_tries(self):
        server = Server(*(status(503, "Service Unavailable") for _ in range(4)))
        with self.assertRaises(urllib.error.HTTPError) as raised:
            server.fetch()
        self.assertEqual(len(server.calls), 4)
        self.assertEqual(server.waits, [2, 5, 10])
        self.assertEqual(raised.exception.code, 503)
        self.assertIn("try 4 of", server.log.getvalue())
        self.assertIn("no more tries", server.log.getvalue())

    def test_the_longest_time_for_one_address_is_under_a_minute(self):
        longest = fetch_retry.TRIES * fetch_retry.TIMEOUT + sum(fetch_retry.WAITS)
        self.assertLess(longest, 60)
        self.assertEqual(len(fetch_retry.WAITS), fetch_retry.TRIES - 1)

    def test_a_404_fails_at_once(self):
        server = Server(status(404, "Not Found"), OK)
        with self.assertRaises(urllib.error.HTTPError) as raised:
            server.fetch()
        self.assertEqual(raised.exception.code, 404)
        self.assertEqual(len(server.calls), 1)
        self.assertEqual(server.waits, [])

    def test_a_404_after_a_503_is_still_a_404_for_the_caller(self):
        """`provider_wave.py` reads a 404 from crates.io as "not published"."""
        server = Server(status(503, "Service Unavailable"), status(404, "Not Found"))
        with self.assertRaises(urllib.error.HTTPError) as raised:
            server.fetch()
        self.assertEqual(raised.exception.code, 404)
        self.assertEqual(len(server.calls), 2)

    def test_a_429_and_a_timeout_get_the_next_try(self):
        server = Server(status(429, "Too Many Requests"), TimeoutError("timed out"), OK)
        self.assertEqual(server.fetch(), OK)
        self.assertEqual(server.waits, [2, 5])

    def test_a_host_that_does_not_resolve_gets_one_more_try(self):
        server = Server(no_host(), no_host(), OK)
        with self.assertRaises(urllib.error.URLError):
            server.fetch()
        self.assertEqual(len(server.calls), 2)
        self.assertEqual(server.waits, [2])

    def test_a_host_that_resolves_on_the_second_try_is_an_answer(self):
        server = Server(no_host(), OK)
        self.assertEqual(server.fetch(), OK)

    def test_an_answer_that_ends_early_is_a_fault_to_try_again(self):
        """`http.client` raises an error that is not an OSError."""
        server = Server(http.client.IncompleteRead(b""), OK)
        self.assertEqual(server.fetch(), OK)
        server = Server(*(http.client.IncompleteRead(b"") for _ in range(4)))
        with self.assertRaises(OSError):
            server.fetch()

    def test_the_headers_and_the_limit_go_to_the_request(self):
        server = Server(OK)
        server.fetch(headers={"User-Agent": "a-check"}, limit=1)
        self.assertEqual(server.calls, [(URL, {"User-Agent": "a-check"}, 1)])


class TheChecksUseIt(unittest.TestCase):
    """Each check that opens an outside address makes its request with
    `fetch_retry.fetch`: one 503 does not fail it."""

    def setUp(self) -> None:
        self.server = Server(status(503, "Backend.max_conn reached"), OK)
        for target, name, stand_in in ((fetch_retry, "open_once", self.server.get),
                                       (fetch_retry.time, "sleep", self.server.waits.append)):
            patch = mock.patch.object(target, name, stand_in)
            patch.start()
            self.addCleanup(patch.stop)

    def run_quiet(self, call: object, *args: object) -> object:
        with contextlib.redirect_stderr(io.StringIO()):
            return call(*args)

    def test_the_install_address_check(self):
        self.assertEqual(self.run_quiet(check_install_address.fetch, URL), "the script")
        self.assertEqual(self.server.waits, [2])

    def test_the_package_links_check(self):
        self.assertIsNone(self.run_quiet(check_package_links.fetch, URL))
        self.assertEqual(self.server.waits, [2])
        self.assertEqual(self.server.calls[-1][2], 1)

    def test_the_live_latest_release_check(self):
        tag = "https://github.com/colliery-io/cloacina/releases/tag/v0.15.0"
        self.server.answers[1] = fetch_retry.Answer(tag, b"")
        self.assertEqual(self.run_quiet(check_latest_release.latest_tag), "v0.15.0")
        self.assertEqual(self.server.waits, [2])


if __name__ == "__main__":
    unittest.main()
