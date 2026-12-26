"""Unit tests of `harness.waits`."""

import unittest
from unittest import mock

from harness import waits


class Clock:
    """A clock that `sleep` moves."""

    def __init__(self):
        self.now = 0.0

    def time(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class Waits(unittest.TestCase):
    def setUp(self):
        self.clock = Clock()
        patch = mock.patch.object(waits, "time", self.clock)
        patch.start()
        self.addCleanup(patch.stop)

    def test_returns_the_first_true_value(self):
        values = iter(["", "", "ready"])
        self.assertEqual(waits.wait_until(lambda: next(values), 10, 2), "ready")
        self.assertEqual(self.clock.now, 4)

    def test_stops_at_the_limit(self):
        self.assertFalse(waits.wait_until(lambda: False, 10, 2))
        self.assertEqual(self.clock.now, 10)

    def test_checks_one_time_with_no_time_left(self):
        self.assertTrue(waits.wait_until(lambda: True, 0))

    def test_wait_for_raises_with_the_name_and_the_last_value(self):
        with self.assertRaisesRegex(AssertionError, "the agent; last: None"):
            waits.wait_for("the agent", lambda: None, timeout_s=3)

    def test_an_error_of_the_condition_is_not_swallowed(self):
        def broken():
            raise ValueError("bad row")

        with self.assertRaisesRegex(ValueError, "bad row"):
            waits.wait_for("the row", broken)


class WaitHttp(Waits):
    def test_a_process_that_ended_stops_the_wait(self):
        ended = mock.Mock(returncode=3)
        ended.poll.return_value = 3
        with mock.patch.object(waits, "http_answers", return_value=False):
            self.assertFalse(waits.wait_http("http://x", 60, ended))
            self.assertEqual(self.clock.now, 0)
            with self.assertRaisesRegex(RuntimeError, "server exited with code 3"):
                waits.require_http("http://x", "server", 60, ended)

    def test_no_answer_raises(self):
        with mock.patch.object(waits, "http_answers", return_value=False), \
                self.assertRaisesRegex(RuntimeError, "server at http://x did not answer within 5 s"):
            waits.require_http("http://x", "server", 5)

    def test_an_answer_ends_the_wait(self):
        with mock.patch.object(waits, "http_answers", side_effect=[False, True]):
            waits.require_http("http://x", "server", 5)
