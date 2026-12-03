"""The checker's bounded snapshots, the build context and the free-disk floor
of the bring-up (CLOACINA-T-1316). Temp folders and a fake disk: nothing here
runs docker or reaches a server."""

from __future__ import annotations

import collections
import contextlib
import io
import json
import os
import tempfile
import unittest
from unittest import mock

from suite import check, disk, engine, sources

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", "..", ".."))

Usage = collections.namedtuple("Usage", "total used free")


def touch(path, size=0):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(b"x" * size)


class PruneSnapshots(unittest.TestCase):
    def test_keeps_the_newest_and_deletes_the_rest(self):
        with tempfile.TemporaryDirectory() as folder:
            names = [f"snapshot-20261202T0000{s:02d}Z.json" for s in range(5)]
            for name in names:
                touch(os.path.join(folder, name))
            touch(os.path.join(folder, "notes.txt"))
            deleted = sources.prune_snapshots(folder, 2)
            self.assertEqual(sorted(os.path.basename(p) for p in deleted), names[:3])
            self.assertEqual(sorted(os.listdir(folder)), sorted(names[3:] + ["notes.txt"]))

    def test_no_folder_and_few_snapshots_delete_nothing(self):
        with tempfile.TemporaryDirectory() as folder:
            self.assertEqual(sources.prune_snapshots(os.path.join(folder, "absent"), 3), [])
            touch(os.path.join(folder, "snapshot-20261202T000000Z.json"))
            self.assertEqual(sources.prune_snapshots(folder, 3), [])

    def test_keep_must_be_positive(self):
        with self.assertRaises(ValueError):
            sources.prune_snapshots("unused", 0)


class CheckerKeepsSnapshots(unittest.TestCase):
    def test_each_recorded_pass_prunes_to_keep_snapshots(self):
        with open(HEALTHY, "r", encoding="utf-8") as handle:
            healthy = json.load(handle)
        # A pass that collects writes the time as seconds since the epoch.
        taken = [engine.parse_time(healthy["taken_at"])]

        def fake_collect(*_args, **_kwargs):
            taken[0] += 60
            data = json.loads(json.dumps(healthy))
            data["taken_at"] = taken[0]
            return data

        with tempfile.TemporaryDirectory() as out:
            keys = os.path.join(out, "keys.json")
            with open(keys, "w", encoding="utf-8") as handle:
                json.dump({"team_a": "k", "team_b": "k", "team_c": "k"}, handle)
            os.chmod(keys, 0o600)
            argv = ["--server", "http://127.0.0.1:9", "--keys", keys, "--out", out,
                    "--once", "--record", "--keep-snapshots", "2", "--port", "0"]
            with mock.patch.object(sources, "collect", fake_collect), \
                    contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                for _ in range(4):
                    check.main(argv)
            kept = sorted(os.listdir(os.path.join(out, "snapshots")))
            self.assertEqual(len(kept), 2)
            newest = sources.read_snapshot(os.path.join(out, "snapshots", kept[-1]))
            self.assertEqual(newest["taken_at"], taken[0])

    def test_keep_snapshots_under_one_is_refused(self):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(check.main(["--keep-snapshots", "0", "--server", "x"]), 2)

    def test_the_default_is_small(self):
        self.assertEqual(check.parse_args([]).keep_snapshots, check.DEFAULT_KEEP_SNAPSHOTS)
        self.assertLessEqual(check.DEFAULT_KEEP_SNAPSHOTS, 500)


class FreeDiskFloor(unittest.TestCase):
    def test_under_the_floor_is_a_problem(self):
        usage = lambda _path: Usage(100 * disk.GIB, 80 * disk.GIB, 20 * disk.GIB)  # noqa: E731
        problem = disk.floor_problem("/", 30, usage=usage)
        self.assertIn("20.0 GiB", problem)
        self.assertIn("floor of 30 GiB", problem)

    def test_at_or_over_the_floor_is_fine(self):
        usage = lambda _path: Usage(100 * disk.GIB, 70 * disk.GIB, 30 * disk.GIB)  # noqa: E731
        self.assertIsNone(disk.floor_problem("/", 30, usage=usage))


class BuildContext(unittest.TestCase):
    def test_ignored_paths_are_not_counted(self):
        with tempfile.TemporaryDirectory() as root:
            with open(os.path.join(root, ".dockerignore"), "w", encoding="utf-8") as handle:
                handle.write("# comment\ntarget/\n**/target/\nbdd-*-report.txt\nlogs\n!logs/keep.txt\n")
            touch(os.path.join(root, "Cargo.toml"), 10)
            touch(os.path.join(root, "target", "big"), 1000)
            touch(os.path.join(root, "crates", "a", "target", "big"), 1000)
            touch(os.path.join(root, "crates", "a", "src", "lib.rs"), 20)
            touch(os.path.join(root, "bdd-standing-report.txt"), 1000)
            touch(os.path.join(root, "logs", "drop.txt"), 1000)
            touch(os.path.join(root, "logs", "keep.txt"), 5)
            total, files = disk.context_size(root)
            # Cargo.toml, lib.rs, logs/keep.txt and .dockerignore itself.
            self.assertEqual(files, 4)
            self.assertEqual(total, 10 + 20 + 5 + os.path.getsize(os.path.join(root, ".dockerignore")))
            self.assertIn("in 4 files", disk.describe_context(root))

    def test_the_repository_leaves_out_run_output_and_keeps_the_sources(self):
        rules = disk.read_ignore(os.path.join(REPO, ".dockerignore"))
        for path in ("bdd-standing-report/snapshots/snapshot-20261202T000000Z.json",
                     "bdd-standing-report/state.json", "bdd-publish-report.txt",
                     "bdd-standing-report.txt", "target/debug/x", "crates/cloacina/target/x",
                     ".angreal/test/soak/runs/x", "tests/data/run.db"):
            self.assertTrue(disk.ignored(path, rules), path)
        for path in ("Cargo.toml", "Cargo.lock", "crates/cloacina/src/lib.rs",
                     "crates/cloacina-server/test-fixtures/rust-workflow.cloacina",
                     "ui/package.json", "examples/README.md"):
            self.assertFalse(disk.ignored(path, rules), path)


if __name__ == "__main__":
    unittest.main()
