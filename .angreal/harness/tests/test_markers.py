"""Unit tests of `harness.markers`."""

import tempfile
import unittest
from pathlib import Path

from harness.markers import marker_records

FIELDS = {"task": str, "event": str, "at": int, "agent": str}


class MarkerRecords(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.marker = Path(folder.name) / "marker.txt"

    def test_whole_lines(self):
        self.marker.write_text("small start 1796733805541 default\nbig start 1796733805542 large\n")
        self.assertEqual(
            marker_records(self.marker, **FIELDS)[1],
            {"task": "big", "event": "start", "at": 1796733805542, "agent": "large"},
        )

    def test_no_file(self):
        self.assertEqual(marker_records(self.marker, **FIELDS), [])

    def test_a_mixed_line_is_an_error_that_shows_the_line(self):
        for line in ("small start big1796733805542 default", "small startbig start 17967 large x"):
            self.marker.write_text(f"small start 1796733805541 default\n{line}\n")
            with self.assertRaises(AssertionError) as caught:
                marker_records(self.marker, **FIELDS)
            self.assertIn(f"line 2 of marker.txt is not `task event at agent`: {line!r}", str(caught.exception))
