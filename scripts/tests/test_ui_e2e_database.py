"""Unit tests of the database choice of `angreal test ui-e2e` (CLOACINA-T-1637).

    python3 -I scripts/tests/test_ui_e2e_database.py

The lane dropped the database `cloacina` of the compose Postgres, which other
work uses. Standard library only: no test starts the lane, Docker or a
database.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / ".angreal"))

import ui_e2e_database as database

OWN = "postgres://robin:secret@192.0.2.10:5433/scratch"
TASK = ROOT / ".angreal" / "test" / "e2e" / "ui_e2e.py"


class Choice(unittest.TestCase):
    def test_with_no_address_the_lane_uses_its_own_database(self) -> None:
        chosen = database.choose(None, {})
        self.assertTrue(chosen.owned)
        self.assertEqual(chosen.url, database.COMPOSE_URL)
        self.assertTrue(chosen.url.endswith("/" + database.LANE_DATABASE))

    def test_the_own_database_is_not_the_database_of_the_dev_services(self) -> None:
        self.assertNotEqual(database.LANE_DATABASE, "cloacina")
        self.assertFalse(database.COMPOSE_URL.endswith("/cloacina"))

    def test_the_option_names_a_database_that_the_lane_does_not_own(self) -> None:
        chosen = database.choose(OWN, {})
        self.assertEqual(chosen, database.LaneDatabase(url=OWN, owned=False))

    def test_the_variable_names_a_database_that_the_lane_does_not_own(self) -> None:
        chosen = database.choose(None, {database.VARIABLE: OWN})
        self.assertEqual(chosen, database.LaneDatabase(url=OWN, owned=False))

    def test_the_option_wins_over_the_variable(self) -> None:
        other = "postgresql://sam:secret@192.0.2.11/other"
        self.assertEqual(database.choose(OWN, {database.VARIABLE: other}).url, OWN)

    def test_an_empty_variable_is_no_address(self) -> None:
        self.assertTrue(database.choose(None, {database.VARIABLE: ""}).owned)

    def test_an_address_that_is_not_a_postgres_database_is_refused(self) -> None:
        for bad in ("localhost:5432", "mysql://robin@192.0.2.10/scratch",
                    "postgres://robin@192.0.2.10", "postgres://robin@192.0.2.10/",
                    "postgres:///scratch"):
            with self.assertRaises(ValueError, msg=bad):
                database.choose(bad, {})


class Reset(unittest.TestCase):
    def statements(self) -> list[str]:
        args = database.reset_sql(("acme",))
        return [args[i + 1] for i, arg in enumerate(args) if arg == "-c"]

    def test_the_reset_drops_and_creates_the_own_database_only(self) -> None:
        statements = self.statements()
        named = [s for s in statements if "DATABASE" in s]
        self.assertEqual(named, [
            f"DROP DATABASE IF EXISTS {database.LANE_DATABASE} WITH (FORCE);",
            f"CREATE DATABASE {database.LANE_DATABASE} OWNER cloacina;",
        ])

    def test_the_reset_drops_the_tenant_roles_between_the_two(self) -> None:
        self.assertEqual(self.statements()[1], "DROP ROLE IF EXISTS acme;")

    def test_the_reset_stops_at_the_first_statement_that_fails(self) -> None:
        args = database.reset_sql(("acme",))
        self.assertEqual(args[:2], ["-v", "ON_ERROR_STOP=1"])


class TaskFile(unittest.TestCase):
    """The task file takes its database from the choice, and names no other."""

    def setUp(self) -> None:
        self.text = TASK.read_text()

    def test_the_task_names_no_database_address(self) -> None:
        self.assertNotIn("15432/", self.text)
        self.assertNotIn("DROP DATABASE", self.text)
        self.assertNotIn("CREATE DATABASE", self.text)

    def test_the_task_resets_only_a_database_that_it_owns(self) -> None:
        self.assertIn("choose(database_url, os.environ)", self.text)
        self.assertRegex(self.text, r"if database\.owned:\n\s+_start_postgres\(\)\n\s+_fresh_database\(\)")
        self.assertEqual(self.text.count("_fresh_database()"), 2)  # the definition and one call


if __name__ == "__main__":
    unittest.main()
