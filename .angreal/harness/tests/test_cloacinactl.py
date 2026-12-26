"""Unit tests of `harness.cloacinactl` and `harness.binaries`."""

import tempfile
import unittest
from pathlib import Path
from unittest import mock

from harness import binaries, cloacinactl

ID = "8c5b3f3e-31c5-4c0b-9b0e-0d6f5a1f7a11"


class Answers(unittest.TestCase):
    def answer(self, *answers):
        patch = mock.patch.object(cloacinactl, "cloacinactl", side_effect=answers)
        self.call = patch.start()
        self.addCleanup(patch.stop)
        sleep = mock.patch("time.sleep")
        sleep.start()
        self.addCleanup(sleep.stop)

    def test_execution_id(self):
        self.assertEqual(cloacinactl.execution_id_of(f'{{"execution_id": "{ID}"}}'), ID)
        self.assertEqual(cloacinactl.execution_id_of(f"accepted\n{ID}\n"), ID)
        self.assertIsNone(cloacinactl.execution_id_of("accepted"))
        self.assertIsNone(cloacinactl.execution_id_of(""))

    def test_a_run_is_tried_again_until_the_server_has_the_workflow(self):
        self.answer((1, "", "404"), (0, ID, ""))
        self.assertEqual(cloacinactl.run_workflow(Path("."), "wf"), ID)

    def test_a_run_that_is_never_accepted_raises_with_the_last_error(self):
        self.answer((1, "", "404 not loaded"))
        with self.assertRaisesRegex(AssertionError, "404 not loaded"):
            cloacinactl.run_workflow(Path("."), "wf", timeout_s=0)

    def test_a_failed_build_raises(self):
        self.answer((0, '{"build_status": "failed", "build_error": "E0425"}', ""))
        with self.assertRaisesRegex(AssertionError, "E0425"):
            cloacinactl.require_build(Path("."), ID)

    def test_an_execution_with_the_wrong_end_raises(self):
        self.answer((0, '{"status": "Failed"}', ""))
        with self.assertRaisesRegex(AssertionError, "last: 'Failed'"):
            cloacinactl.wait_execution(Path("."), ID, {"Completed"}, timeout_s=0)

    def test_an_upload_with_no_id_raises(self):
        self.answer((0, "", ""), (0, "refused", ""))
        with self.assertRaisesRegex(AssertionError, "didn't print a package id"):
            cloacinactl.upload_package(Path("."), Path("pkg"))


class Command(unittest.TestCase):
    def run_with(self, code, **options):
        done = mock.Mock(returncode=code, stdout="out", stderr="err")
        with mock.patch.object(cloacinactl.subprocess, "run", return_value=done) as run:
            result = cloacinactl.cloacinactl(Path("/home"), "package", "list", **options)
        return run.call_args[0][0], result

    def test_a_failed_call_raises_with_both_outputs(self):
        with self.assertRaisesRegex(AssertionError, "(?s)exited 2.*out.*err"):
            self.run_with(2)

    def test_check_false_gives_the_exit_code(self):
        self.assertEqual(self.run_with(2, check=False)[1], (2, "out", "err"))

    def test_the_tenant_comes_before_the_command(self):
        command, _ = self.run_with(0, tenant="acme")
        self.assertEqual(command[1:], ["--home", "/home", "--tenant", "acme", "package", "list"])


class Prebuilt(unittest.TestCase):
    def test_a_missing_binary_stops_the_lane(self):
        with tempfile.TemporaryDirectory() as folder, \
                mock.patch.dict("os.environ", {"CLOACINA_PREBUILT_BINARIES": "1"}), \
                mock.patch.object(binaries, "PROFILE", "debug"), \
                mock.patch.object(binaries, "REPO_ROOT", Path(folder)), \
                self.assertRaisesRegex(RuntimeError, "has no cloacina-server"):
            binaries.build_binaries("cloacina-server")

    def test_a_development_machine_builds_all_in_one_command(self):
        with mock.patch.dict("os.environ", clear=True), \
                mock.patch.object(binaries.subprocess, "run") as run:
            binaries.build_binaries("cloacina-server", "cloacinactl")
        run.assert_called_once()
        self.assertEqual(run.call_args[0][0][-4:], ["--bin", "cloacina-server", "--bin", "cloacinactl"])
