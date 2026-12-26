"""Tests of the per-run database: names, commands, and what a run drops."""

import os
import subprocess
import unittest
from unittest import mock

from harness import docker, postgres


def _done(stdout="", returncode=0, stderr=""):
    return subprocess.CompletedProcess([], returncode, stdout=stdout, stderr=stderr)


class Names(unittest.TestCase):
    def test_two_runs_of_one_lane_get_two_names(self):
        self.assertNotEqual(postgres.new_database_name("cli"), postgres.new_database_name("cli"))

    def test_a_label_becomes_a_plain_postgres_name(self):
        name = postgres.new_database_name("Tutorial 06: Multi-Tenancy, with a very long title")
        self.assertRegex(name, r"^cloacina_tutorial_06_multi_tenancy_[a-z0-9_]+$")
        self.assertLess(len(name), 63)

    def test_the_database_of_a_dead_process_is_abandoned(self):
        with mock.patch.object(postgres, "_process_runs", lambda pid: pid == 11):
            found = postgres.abandoned_databases("cli", [
                "cloacina", "postgres",
                "cloacina_cli_11_0123abcd",   # its run is alive
                "cloacina_cli_22_0123abcd",   # its run was killed
                "cloacina_auth_22_0123abcd",  # a different lane
                "cloacina_cli_22_notarun",
            ])
        self.assertEqual(found, ["cloacina_cli_22_0123abcd"])

    def test_this_process_runs(self):
        self.assertTrue(postgres._process_runs(os.getpid()))


class Named(unittest.TestCase):
    def test_a_named_database_is_used_as_it_is(self):
        url = "postgres://robin:secret@localhost:25432/scratch"
        with mock.patch.object(postgres, "_checked_sql") as sql, mock.patch.object(
            postgres, "start_dev_services"
        ) as start:
            database = postgres.named_database(url)
        self.assertEqual((database.url, database.name), (url, "scratch"))
        sql.assert_not_called()
        start.assert_not_called()

    def test_an_address_that_is_not_a_postgres_database_is_refused(self):
        for url in ("localhost:5432", "mysql://robin@localhost/scratch", "postgres://localhost:5432", "postgres:///scratch"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                postgres.named_database(url)


class Psql(unittest.TestCase):
    URL = postgres.database_url("some_db")

    def test_uses_the_program_of_the_machine(self):
        with mock.patch("shutil.which", return_value="/usr/bin/psql"):
            self.assertEqual(postgres.psql_command(self.URL, ["-c", "SELECT 1"]),
                             ["psql", "-X", self.URL, "-c", "SELECT 1"])

    def test_falls_back_to_the_container(self):
        with mock.patch("shutil.which", return_value=None):
            self.assertEqual(postgres.psql_command(self.URL, []),
                             ["docker", "exec", "cloacina-postgres", "psql", "-X", "-U", "cloacina", "-d", "some_db"])

    def test_the_container_is_not_a_different_server(self):
        with mock.patch("shutil.which", return_value=None), self.assertRaises(RuntimeError):
            postgres.psql_command("postgres://u:p@db.example:5432/x", [])

    def test_a_failed_statement_raises_with_the_error(self):
        with mock.patch("subprocess.run", return_value=_done(returncode=1, stderr="no such table")), \
                self.assertRaisesRegex(RuntimeError, "no such table"):
            postgres.sql_text(self.URL, "SELECT 1")

    def test_a_row_keeps_its_empty_columns(self):
        with mock.patch("subprocess.run", return_value=_done("\t1\nb\t\n")):
            self.assertEqual(postgres.sql_rows(self.URL, "q"), [["", "1"], ["b", ""]])


class Drop(unittest.TestCase):
    def test_refuses_a_database_that_no_run_made(self):
        for name in ("cloacina", "postgres", "cloacina_dev", "graph_runner"):
            with self.subTest(name), mock.patch("subprocess.run") as run:
                with self.assertRaises(ValueError):
                    postgres._drop(name)
                run.assert_not_called()

    def _run(self, body):
        """Run `run_database` with `body` on a server that answers each call.
        Returns the statements it got."""
        statements = []

        def answer(argv, **_kwargs):
            sent = [argv[i + 1] for i, word in enumerate(argv) if word == "-c"]
            statements.extend(sent)
            return _done("acme\n" if sent and "pg_shdepend" in sent[0] else "")

        with mock.patch("subprocess.run", answer), mock.patch("time.sleep"), mock.patch("builtins.print"), \
                postgres.run_database("lane", start=False) as database:
            body()
        return database, statements

    def test_the_end_of_a_run_drops_its_database_and_its_roles(self):
        database, statements = self._run(lambda: None)
        self.assertIn(f'CREATE DATABASE "{database.name}" OWNER cloacina', statements)
        self.assertEqual(statements[-2:], [
            f'DROP DATABASE IF EXISTS "{database.name}" WITH (FORCE)', 'DROP ROLE IF EXISTS "acme"',
        ])

    def test_a_failed_run_drops_its_database(self):
        statements = []

        def answer(argv, **_kwargs):
            statements.extend(argv[i + 1] for i, word in enumerate(argv) if word == "-c")
            return _done()

        with mock.patch("subprocess.run", answer), mock.patch("time.sleep"), mock.patch("builtins.print"), \
                self.assertRaisesRegex(AssertionError, "the lane failed"), \
                postgres.run_database("lane", start=False):
            raise AssertionError("the lane failed")
        self.assertTrue(statements[-1].startswith("DROP DATABASE"), statements)


class DevServices(unittest.TestCase):
    def _commands(self, call):
        with mock.patch("subprocess.run", return_value=_done()) as run:
            call()
        return [c.args[0][4:] for c in run.call_args_list]

    def test_a_start_does_not_recreate_a_running_service(self):
        self.assertEqual(self._commands(lambda: docker.start_dev_services("postgres")),
                         [["up", "-d", "--no-recreate", "postgres"]])

    def test_a_stop_keeps_the_volumes(self):
        self.assertEqual(self._commands(docker.stop_dev_services), [["down"]])

    def test_a_failed_start_raises(self):
        with mock.patch("subprocess.run", return_value=_done(returncode=1)), self.assertRaises(RuntimeError):
            docker.start_dev_services("postgres")


if __name__ == "__main__":
    unittest.main()
