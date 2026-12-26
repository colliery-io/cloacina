"""Tests of `harness.steps`."""

import contextlib
import io
import unittest
from contextlib import contextmanager

from harness.steps import run_steps, step_name


class RunSteps(unittest.TestCase):
    def setUp(self):
        self.calls = []

    @contextmanager
    def lane(self):
        self.calls.append("set up")
        try:
            yield self
        finally:
            self.calls.append("tear down")

    def first_check(self, lane):
        self.assertIs(lane, self)
        self.calls.append("first")

    def broken_check(self, _lane):
        raise AssertionError("no")

    def last_check(self, _lane):
        self.calls.append("last")

    def run_lane(self, set_up, steps, error=None):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            if error is None:
                run_steps(set_up, steps)
            else:
                with self.assertRaises(error):
                    run_steps(set_up, steps)
        return out.getvalue()

    def test_steps_run_in_order_between_set_up_and_tear_down(self):
        out = self.run_lane(self.lane(), [self.first_check, self.last_check])
        self.assertEqual(self.calls, ["set up", "first", "last", "tear down"])
        self.assertIn("Step 2 of 2: last check", out)
        self.assertNotIn("FAILED", out)

    def test_a_failed_step_stops_the_lane_names_itself_and_is_torn_down(self):
        out = self.run_lane(self.lane(), [self.first_check, self.broken_check, self.last_check], AssertionError)
        self.assertEqual(self.calls, ["set up", "first", "tear down"])
        self.assertIn("FAILED in step 2 of 3, 'broken check': AssertionError", out)

    def test_an_exit_in_a_step_is_a_failure(self):
        def leave(_lane):
            raise SystemExit("aborted")

        self.assertIn("'leave': SystemExit", self.run_lane(self.lane(), [leave], SystemExit))
        self.assertEqual(self.calls[-1], "tear down")

    def test_a_set_up_that_swallows_the_error_does_not_hide_it(self):
        out = self.run_lane(contextlib.suppress(AssertionError), [self.broken_check], AssertionError)
        self.assertIn("'broken check'", out)

    def test_a_failed_set_up_and_a_failed_tear_down_are_named(self):
        @contextmanager
        def no_set_up():
            raise RuntimeError("no server")
            yield

        @contextmanager
        def no_tear_down():
            yield
            raise RuntimeError("still there")

        self.assertIn("FAILED in the set up", self.run_lane(no_set_up(), [self.first_check], RuntimeError))
        self.assertEqual(self.calls, [])
        self.assertIn("FAILED in the tear down", self.run_lane(no_tear_down(), [lambda _lane: None], RuntimeError))

    def test_step_name(self):
        self.assertEqual(step_name(self.first_check), "first check")


if __name__ == "__main__":
    unittest.main()
