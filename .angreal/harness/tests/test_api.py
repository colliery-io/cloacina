"""Unit tests of `harness.api`, `harness.metrics` and `harness.fleet_api`."""

import io
import unittest
import urllib.error
from unittest import mock

from harness import api, metrics
from harness.fleet_api import fleet_counts, set_desired


class Request(unittest.TestCase):
    def test_a_body_that_is_not_json_stays_text(self):
        self.assertEqual(api.parse_body("not found"), "not found")
        self.assertEqual(api.parse_body(""), {})
        self.assertEqual(api.parse_body('{"a": 1}'), {"a": 1})

    def test_a_refused_call_gives_its_status_and_body(self):
        refused = urllib.error.HTTPError("http://x", 409, "Conflict", {}, io.BytesIO(b'{"code": "limit"}'))
        with mock.patch.object(api, "_send", side_effect=refused):
            self.assertEqual(api.request("POST", "http://x"), (409, {"code": "limit"}))

    def test_a_status_that_is_not_expected_raises(self):
        with mock.patch.object(api, "_send", return_value=(500, "broken")), \
                self.assertRaisesRegex(AssertionError, "GET http://x/a -> 500 .*broken"):
            api.Api("http://x", "key").request("GET", "/a")

    def test_nothing_that_answers_is_status_0(self):
        with mock.patch.object(api, "_send", side_effect=urllib.error.URLError("refused")):
            self.assertEqual(api.status_of("http://x"), 0)


class Metrics(unittest.TestCase):
    TEXT = '# HELP a_total x\na_total{kind="x"} 2\na_total{kind="y"} 3\na_total_more 9\nb 1.5\n'

    def test_first_series(self):
        self.assertEqual(metrics.metric(self.TEXT, "a_total"), 2)
        self.assertEqual(metrics.metric(self.TEXT, "b"), 1.5)
        self.assertEqual(metrics.metric(self.TEXT, "c"), 0)

    def test_sum(self):
        self.assertEqual(metrics.metric_sum(self.TEXT, "a_total"), 5)
        self.assertEqual(metrics.metric_sum(self.TEXT, "a_total", 'kind="y"'), 3)


class Fleet:
    """The fleet routes of a server with a limit."""

    def __init__(self, desired, limit=99):
        self.desired, self.limit = desired, limit

    def request(self, method, path, expect=None):
        if method == "GET":
            return 200, {"desired_count": self.desired, "actual_count": 0}
        if path.endswith("/deprovision"):
            self.desired -= 1
        elif self.desired >= self.limit:
            return 409, {}
        else:
            self.desired += 1
        return 200, {}


class SetDesired(unittest.TestCase):
    def test_up_and_down(self):
        fleet = Fleet(1)
        self.assertEqual(set_desired(fleet, "t", 3), 2)
        self.assertEqual(fleet.desired, 3)
        self.assertEqual(set_desired(fleet, "t", 0), 0)
        self.assertEqual(fleet.desired, 0)

    def test_stops_at_the_limit(self):
        fleet = Fleet(0, limit=2)
        self.assertEqual(set_desired(fleet, "t", 5), 2)

    def test_an_unknown_tenant_has_no_counts(self):
        refused = mock.Mock()
        refused.request.return_value = (404, {})
        self.assertEqual(fleet_counts(refused, "t"), (None, None))
        self.assertEqual(set_desired(refused, "t", 2), 0)
