"""The host folder of the standing deployment, its one-time copy from
`$TMPDIR`, the restore of the kubeconfigs from a k3s container that runs,
and the checker's error for a cluster that does not answer (CLOACINA-T-1580).
Temp folders and a fake Docker: nothing here runs docker or kubectl."""

from __future__ import annotations

import contextlib
import io
import json
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

from suite import check, disturb, engine, hoststate, report, rules, sources

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
PROJECT = "cloacina-k8s-bdd-standing"
CONTAINER = f"{PROJECT}-k3s-1"
KUBECONFIG_TEXT = {
    "kubeconfig.host.yaml": "server: https://localhost:6443\n",
    "kubeconfig.docker.yaml": "server: https://k3s:6443\n",
}


class FakeDocker:
    """Answers `docker ps -a` with one k3s container (or none) and `docker
    exec ... cat /output/<name>` from a dictionary. Any other call fails
    the test: the harness must not start, stop, remove or make a container."""

    def __init__(self, state="running", output=None):
        self.state = state
        self.output = dict(KUBECONFIG_TEXT if output is None else output)
        self.calls = []

    def __call__(self, args):
        self.calls.append(list(args))
        if args[:2] == ["ps", "-a"]:
            return 0, "" if self.state is None else f"{CONTAINER}\t{self.state}\n"
        if args[:2] == ["exec", CONTAINER] and args[2] == "cat":
            name = os.path.basename(args[3])
            if args[3] == f"{hoststate.OUTPUT}/{name}" and name in self.output:
                return 0, self.output[name]
            return 1, f"cat: can't open '{args[3]}': No such file or directory"
        raise AssertionError(f"docker {' '.join(args)} must not run")


def write(path, text="x"):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


class StateDir(unittest.TestCase):
    def test_xdg_state_home_wins(self):
        self.assertEqual(hoststate.state_dir(PROJECT, {"XDG_STATE_HOME": "/s", "HOME": "/h"}),
                         Path("/s/cloacina") / PROJECT)

    def test_without_xdg_it_is_under_the_home_folder(self):
        self.assertEqual(hoststate.state_dir(PROJECT, {"HOME": "/h"}),
                         Path("/h/.local/state/cloacina") / PROJECT)

    def test_it_is_not_in_the_temp_folder(self):
        self.assertNotEqual(hoststate.state_dir(PROJECT).parent,
                            Path(tempfile.gettempdir()))
        self.assertEqual(hoststate.legacy_dir(PROJECT), Path(tempfile.gettempdir()) / PROJECT)

    def test_the_disturbance_schedule_uses_the_same_folder(self):
        self.assertEqual(disturb.hostdir(), str(hoststate.state_dir(disturb.PROJECT)))


class MigrateOnce(unittest.TestCase):
    def test_copies_the_old_files_once_and_keeps_them(self):
        with tempfile.TemporaryDirectory() as root:
            old, new = Path(root, "tmp", PROJECT), Path(root, "state", PROJECT)
            write(old / "kubeconfig.host.yaml", "host")
            write(old / "checker-settings.json", "{}")
            os.chmod(old / "checker-settings.json", 0o600)
            write(old / "disturb.lock", "{}")
            write(old / "disturb.stop", "now")
            copied = hoststate.migrate_once(old, new)
            self.assertEqual(copied, ["checker-settings.json", "kubeconfig.host.yaml"])
            self.assertEqual((new / "kubeconfig.host.yaml").read_text(), "host")
            self.assertEqual(stat.S_IMODE((new / "checker-settings.json").stat().st_mode), 0o600)
            self.assertFalse((new / "disturb.lock").exists())
            self.assertFalse((new / "disturb.stop").exists())
            # The old files stay.
            self.assertEqual(sorted(p.name for p in old.iterdir()),
                             ["checker-settings.json", "disturb.lock", "disturb.stop",
                              "kubeconfig.host.yaml"])
            # The second call copies nothing, also when the old file changed.
            write(old / "kubeconfig.host.yaml", "older")
            self.assertEqual(hoststate.migrate_once(old, new), [])
            self.assertEqual((new / "kubeconfig.host.yaml").read_text(), "host")

    def test_a_new_folder_with_files_is_not_touched(self):
        with tempfile.TemporaryDirectory() as root:
            old, new = Path(root, "tmp"), Path(root, "state")
            write(old / "kubeconfig.host.yaml", "old")
            write(new / "kubeconfig.host.yaml", "new")
            self.assertEqual(hoststate.migrate_once(old, new), [])
            self.assertEqual((new / "kubeconfig.host.yaml").read_text(), "new")

    def test_no_old_folder_makes_an_empty_new_folder(self):
        with tempfile.TemporaryDirectory() as root:
            new = Path(root, "state", PROJECT)
            self.assertEqual(hoststate.migrate_once(Path(root, "gone"), new), [])
            self.assertTrue(new.is_dir())
            self.assertEqual(list(new.iterdir()), [])


class Attach(unittest.TestCase):
    def attach(self, hostdir, fake, reachable=True):
        brought_up = []
        logged = []
        result = hoststate.attach(
            PROJECT, hostdir, hostdir / "kubeconfig.host.yaml",
            reachable=lambda kubeconfig: reachable and kubeconfig.exists(),
            bring_up=lambda: brought_up.append(True), run=fake, log=logged.append)
        return result, brought_up, logged

    def test_a_missing_host_folder_with_a_running_container_is_restored(self):
        with tempfile.TemporaryDirectory() as root:
            hostdir = Path(root, "state", PROJECT)
            fake = FakeDocker("running")
            result, brought_up, logged = self.attach(hostdir, fake)
            self.assertEqual(result, "restored")
            self.assertEqual(brought_up, [], "a running k3s container is never brought up again")
            for name, text in KUBECONFIG_TEXT.items():
                self.assertEqual((hostdir / name).read_text(), text)
                self.assertEqual(stat.S_IMODE((hostdir / name).stat().st_mode), 0o600)
            self.assertEqual([c[0] for c in fake.calls], ["ps", "exec", "exec"])
            self.assertIn("restored", logged[0])

    def test_a_present_kubeconfig_is_reused_and_not_read_again(self):
        with tempfile.TemporaryDirectory() as root:
            hostdir = Path(root, PROJECT)
            for name in KUBECONFIG_TEXT:
                write(hostdir / name, "mine")
            fake = FakeDocker("running")
            result, brought_up, _ = self.attach(hostdir, fake)
            self.assertEqual(result, "reused")
            self.assertEqual(brought_up, [])
            self.assertEqual([c[0] for c in fake.calls], ["ps"])
            self.assertEqual((hostdir / "kubeconfig.host.yaml").read_text(), "mine")

    def test_a_running_container_that_does_not_answer_stops_the_bring_up(self):
        with tempfile.TemporaryDirectory() as root:
            hostdir = Path(root, PROJECT)
            with self.assertRaisesRegex(RuntimeError, "does not recreate"):
                self.attach(hostdir, FakeDocker("running"), reachable=False)

    def test_a_stopped_container_is_not_made_again(self):
        with tempfile.TemporaryDirectory() as root:
            with self.assertRaisesRegex(RuntimeError, f"docker start {CONTAINER}"):
                self.attach(Path(root, PROJECT), FakeDocker("exited"))

    def test_no_container_brings_the_cluster_up(self):
        with tempfile.TemporaryDirectory() as root:
            result, brought_up, _ = self.attach(Path(root, PROJECT), FakeDocker(None))
            self.assertEqual(result, "brought up")
            self.assertEqual(brought_up, [True])

    def test_a_kubeconfig_the_container_does_not_have_is_an_error(self):
        with tempfile.TemporaryDirectory() as root:
            fake = FakeDocker("running", output={"kubeconfig.host.yaml": "x\n"})
            with self.assertRaisesRegex(RuntimeError, "kubeconfig.docker.yaml"):
                self.attach(Path(root, PROJECT), fake)

    def test_a_failed_docker_ps_is_an_error(self):
        with self.assertRaisesRegex(RuntimeError, "docker ps failed"):
            hoststate.k3s_container(PROJECT, run=lambda args: (1, "no daemon"))


class Probe(unittest.TestCase):
    def test_a_missing_kubeconfig_does_not_answer(self):
        probe = sources.ClusterProbe("/nowhere/kubeconfig.host.yaml",
                                     run=lambda *a, **k: self.fail("kubectl must not run"))
        entry = probe.read()
        self.assertFalse(entry["reachable"])
        self.assertIn("missing", entry["error"])

    def test_the_answer_of_kubectl(self):
        with tempfile.TemporaryDirectory() as root:
            kubeconfig = write(Path(root, "kubeconfig.host.yaml"))
            seen = []

            def run(args, **kwargs):
                seen.append((args, kwargs["env"]["KUBECONFIG"]))
                return subprocess.CompletedProcess(args, code, "", "connection refused")

            code = 0
            self.assertEqual(sources.ClusterProbe(kubeconfig, run=run).read(), {"reachable": True})
            code = 1
            self.assertEqual(sources.ClusterProbe(kubeconfig, run=run).read(),
                             {"reachable": False, "error": "connection refused"})
            self.assertEqual(seen[0], (["kubectl", "get", "--raw", "/healthz"], str(kubeconfig)))


class Watch(unittest.TestCase):
    def test_unreachable_after_one_pass_window(self):
        watch = check.ClusterWatch(60)
        down = {"reachable": False, "error": "refused"}
        self.assertIsNone(watch.observe(None, 0))
        self.assertEqual(watch.observe({"reachable": True}, 0)["state"], report.CLUSTER_REACHABLE)
        first = watch.observe(down, 100)
        self.assertEqual(first["state"], report.CLUSTER_NOT_ANSWERING)
        later = watch.observe(down, 160)
        self.assertEqual(later["state"], report.CLUSTER_UNREACHABLE)
        self.assertEqual(later["for_seconds"], 60)
        self.assertEqual(later["since"], engine.format_time(100))
        self.assertEqual(watch.observe({"reachable": True}, 220)["state"], report.CLUSTER_REACHABLE)
        self.assertEqual(watch.observe(down, 280)["state"], report.CLUSTER_NOT_ANSWERING)


def with_cluster(entry, at):
    data = sources.read_snapshot(HEALTHY)
    data["taken_at"] = at
    data["cluster"] = entry
    return data


class CheckerError(unittest.TestCase):
    def test_an_unreachable_cluster_makes_the_report_red_and_logs_an_error(self):
        registry = rules.load()
        ledger = engine.Ledger()
        watch = check.ClusterWatch(60)
        down = {"reachable": False, "error": "the kubeconfig /x is missing"}
        start = engine.Snapshot(sources.read_snapshot(HEALTHY)).now
        with tempfile.TemporaryDirectory() as out:
            first = check.one_pass(registry, ledger, with_cluster(down, start), out, 60, watch)
            self.assertEqual(first["errors"], [])
            self.assertEqual(first["cluster"]["state"], report.CLUSTER_NOT_ANSWERING)
            second = check.one_pass(registry, ledger, with_cluster(down, start + 60), out, 60, watch)
            self.assertTrue(second["red"])
            self.assertEqual(second["cluster"]["state"], report.CLUSTER_UNREACHABLE)
            self.assertIn("the cluster is unreachable for 1 min", second["errors"][0])
            self.assertIn("cluster unreachable", check.summary_line(second))
            with open(os.path.join(out, "report", "report.json"), encoding="utf-8") as handle:
                written = json.load(handle)
            self.assertTrue(written["red"])
            self.assertEqual(written["cluster"]["state"], report.CLUSTER_UNREACHABLE)
            self.assertIn("ERROR: the cluster is unreachable", report.render(second))
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                check.print_errors(second)
            self.assertTrue(err.getvalue().startswith("ERROR: the cluster is unreachable for 1 min"))

    def test_replay_writes_the_error_line(self):
        start = engine.Snapshot(sources.read_snapshot(HEALTHY)).now
        down = {"reachable": False, "error": "refused"}
        with tempfile.TemporaryDirectory() as folder:
            paths = []
            for n in range(2):
                path = os.path.join(folder, f"snapshot-{n}.json")
                with open(path, "w", encoding="utf-8") as handle:
                    json.dump(with_cluster(down, start + 60 * n), handle)
                paths.append(path)
            err, outp = io.StringIO(), io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(outp):
                code = check.main(["--out", os.path.join(folder, "out"), "--replay", *paths])
            self.assertEqual(code, 1)
            self.assertEqual(err.getvalue().count("ERROR: the cluster is unreachable"), 1)


if __name__ == "__main__":
    unittest.main()
