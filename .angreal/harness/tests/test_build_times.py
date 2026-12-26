"""Tests of `harness.build_times`."""

import unittest

from harness import build_times as times

REPORT = """<script>
DURATION = 9;
const UNIT_DATA = [
  {"i": 0, "name": "serde", "target": "", "features": [], "start": 0.5, "duration": 1.0},
  {"i": 1, "name": "cloacina", "target": "", "features": ["postgres", "sqlite"], "start": 1.5, "duration": 4.0},
  {"i": 2, "name": "cloacina", "target": " integration \\"test\\" (test)", "features": [], "start": 5.5, "duration": 3.0}
];
const CONCURRENCY_DATA = [
];
</script>"""


def job(name="Crate Tests", conclusion="success", **more):
    return {
        "name": name, "conclusion": conclusion,
        "created_at": "2026-01-01T10:00:00Z", "started_at": "2026-01-01T10:01:00Z", "completed_at": "2026-01-01T10:11:30Z",
        "steps": [
            {"name": "Build", "conclusion": "success", "started_at": "2026-01-01T10:01:00Z", "completed_at": "2026-01-01T10:05:00Z"},
            {"name": "Never", "conclusion": "skipped", "started_at": "2026-01-01T10:05:00Z", "completed_at": "2026-01-01T10:05:00Z"},
            {"name": "Test", "conclusion": "success", "started_at": "2026-01-01T10:05:00Z", "completed_at": "2026-01-01T10:11:30Z"},
        ],
        **more,
    }


class CargoReport(unittest.TestCase):
    def setUp(self):
        self.units = times.units(REPORT)

    def test_a_crate_is_the_sum_of_its_units_and_the_others_are_one_row(self):
        self.assertEqual(
            times.crate_rows(self.units, {"cloacina"}), [("cloacina", 2, 7.0), ("third-party crates", 1, 1.0)]
        )

    def test_units_are_slowest_first_with_their_features(self):
        rows = times.unit_rows(self.units, {"cloacina"}, top=5)
        self.assertEqual(rows[0], ("cloacina", 4.0, "postgres, sqlite"))
        self.assertEqual(rows[1][0], 'cloacina integration "test" (test)')
        self.assertEqual(len(times.unit_rows(self.units, {"cloacina"}, top=1)), 1)

    def test_the_build_ends_with_its_last_unit(self):
        self.assertEqual(times.end_of_build(self.units), 8.5)

    def test_a_report_with_no_units_is_an_error(self):
        with self.assertRaises(ValueError):
            times.units("<html></html>")


class CiRun(unittest.TestCase):
    def test_times_of_a_job_and_of_the_run(self):
        late = job("CI result", completed_at="2026-01-01T10:20:00Z")
        self.assertEqual(times.minutes(job()), 10.5)
        self.assertEqual(times.queued(job()), 1.0)
        self.assertEqual(times.wall_clock([job(), late]), 20.0)

    def test_skipped_jobs_did_not_run(self):
        ran = times.jobs_that_ran([job("a", completed_at="2026-01-01T10:02:00Z"), job("b", "skipped"), job("c")])
        self.assertEqual([one["name"] for one in ran], ["c", "a"])

    def test_a_compile_belongs_to_the_step_that_ran_at_its_time(self):
        log = "\n".join([
            "\ufeff2026-01-01T10:01:02.0000000Z \x1b[1m\x1b[92m   Compiling\x1b[0m cloacina v0.15.0 (/w/crates/cloacina)",
            "2026-01-01T10:02:00.0000000Z    Compiling cloacina-server v0.15.0",
            "2026-01-01T10:05:00.0000000Z     Checking cloacina v0.15.0 (/w/crates/cloacina)",
            "2026-01-01T10:06:00.0000000Z #23 61.2    Compiling cloacina v0.15.0 (/build/crates/cloacina)",
        ])
        self.assertEqual(
            times.compiles(job(), log), [("Build", "Compiling"), ("Test", "Checking"), ("Test", "Compiling")]
        )


class Table(unittest.TestCase):
    def test_floats_have_one_decimal(self):
        self.assertEqual(times.table(("A", "B"), [("x", 1.25), ("y", 2)]), "| A | B |\n| --- | --- |\n| x | 1.2 |\n| y | 2 |")


if __name__ == "__main__":
    unittest.main()
