"""The message of a failed build, and the order of the builds of the standing
bring-up (CLOACINA-T-1394). A fake server: nothing here reaches a cluster."""

from __future__ import annotations

import contextlib
import io
import os
import sys
import unittest
from unittest import mock

from suite import builds, workload

HERE = os.path.dirname(os.path.abspath(__file__))
# The folder that holds the `bdd` package.
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(HERE))))

from bdd.standing_world import StandingWorld  # noqa: E402
from bdd.world import PublishWorld  # noqa: E402

# The end of a compiler's output for a build that had no address space left,
# after many lines of warnings.
WARNINGS = "".join(f"warning: unused variable: `v{n}`\n  --> src/lib.rs:{n}:9\n" for n in range(200))
NO_MEMORY = (
    "failed to bundle [metadata.providers] for standing-providers-py v0.1.0: "
    "`cargo run --bin emit_manifest` failed: " + WARNINGS +
    "error[E0786]: found invalid metadata files for crate `tokio_util` which `aws_config` "
    "depends on\n"
    "  |\n"
    "  = note: failed to mmap file '/workspace/target/debug/deps/libtokio_util-0123456789abcd41"
    ".rlib': Cannot allocate memory (os error 12)\n"
    "\n"
    "error: could not compile `cloacina-provider-duckdb` (lib) due to 1 previous error\n")


class ErrorTextTest(unittest.TestCase):
    def test_the_first_line_names_the_error_and_the_last_lines_follow(self):
        text = builds.error_text(NO_MEMORY)
        lines = text.splitlines()
        self.assertTrue(lines[0].startswith("error[E0786]: found invalid metadata files"), lines[0])
        self.assertIn("Cannot allocate memory (os error 12)", text)
        self.assertEqual(lines[-1],
                         "error: could not compile `cloacina-provider-duckdb` (lib) due to "
                         "1 previous error")
        # Whole lines only, and the count of the lines that are left out.
        self.assertEqual(len(lines), 2 + builds.TAIL_LINES)
        self.assertRegex(lines[1], r"^the last 40 lines of the build error \(\d+ more lines")
        for line in lines[2:]:
            self.assertIn(line, NO_MEMORY)

    def test_a_cut_by_characters_showed_a_fragment_first(self):
        # What the messages did before: the last 600 characters. Their first
        # line is the end of a line, and it does not name the error.
        first = NO_MEMORY[-600:].splitlines()[0]
        self.assertFalse(first.startswith(("error", "warning")), first)
        self.assertTrue(builds.error_text(NO_MEMORY).startswith("error[E0786]"))

    def test_a_short_error_is_given_as_it_is(self):
        self.assertEqual(builds.error_text("the build gave no metadata document\n"),
                         "the build gave no metadata document")

    def test_an_error_with_no_error_line_gives_its_last_line_first(self):
        text = builds.error_text("vendoring for aarch64-linux failed\nno wheel for `x`\n")
        self.assertEqual(text.splitlines()[0], "no wheel for `x`")
        self.assertIn("vendoring for aarch64-linux failed", text)

    def test_a_record_with_no_error_says_so(self):
        for empty in (None, "", "  \n"):
            self.assertEqual(builds.error_text(empty), "the build record has no build_error")

    def test_a_long_line_keeps_its_start(self):
        text = builds.error_text("error: " + "x" * 5000 + "\nnote: more\n")
        self.assertTrue(all(len(line) <= builds.LINE_LIMIT for line in text.splitlines()))


class FakeServer:
    """The versions list of each tenant, and a compiler that ends each build
    the moment the bring-up waits for it."""

    def __init__(self, fail=()):
        self.rows = {}       # (tenant, name) -> rows, newest first
        self.fail = set(fail)  # (tenant, name): the build of it fails
        self.published, self.removed, self.waits = [], [], []

    def world(self, tenants=workload.TENANTS):
        world = StandingWorld.__new__(StandingWorld)
        world.tenants = tenants
        world.keys = {tenant: f"key-{tenant}" for tenant in tenants}
        world.workload_ready = False
        world.list_versions = lambda tenant, name, key: list(self.rows.get((tenant, name), []))
        world.stage_fixture = lambda fixture, version=None: fixture
        world.pack = lambda staged: f"{staged}.cloacina"
        world.publish_archive = self.publish
        world.remove_version = self.remove
        world.wait_build_status = self.wait
        world.active_version = self.active
        for name in ("ensure_driver_secret", "ensure_probe_secret", "setup_schedules"):
            setattr(world, name, lambda tenant: None)
        return world

    def publish(self, archive, *, tenant, key):
        name = archive[:-len(".cloacina")]
        # A build is in hand: no other build is.
        building = [key for key, rows in self.rows.items()
                    if any(row["build_status"] in ("pending", "building") for row in rows)]
        assert not building, f"{name} published in {tenant} while {building} builds"
        version = next(p.version for p in workload.PACKAGES if p.name == name)
        self.rows.setdefault((tenant, name), []).insert(
            0, {"version": version, "build_status": "pending", "active": False})
        self.published.append((tenant, name))
        return 0, "", ""

    def remove(self, tenant, name, version, *, key):
        self.removed.append((tenant, name))
        self.rows[(tenant, name)] = []

    def wait(self, tenant, name, expected, *, key, version=None, timeout_s=900):
        self.waits.append((tenant, name, timeout_s))
        row = self.rows[(tenant, name)][0]
        if (tenant, name) in self.fail:
            row.update(build_status="failed", build_error=NO_MEMORY)
        else:
            row.update(build_status="success", active=True)
        return row

    def active(self, tenant, name, *, key):
        return next((row for row in self.rows.get((tenant, name), []) if row.get("active")), None)


def quiet(fn, *args):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        result = fn(*args)
    return result, out.getvalue()


class BuildOrderTest(unittest.TestCase):
    def test_each_build_ends_before_the_next_one_starts(self):
        server = FakeServer()
        world = server.world()
        _, said = quiet(world.ensure_workload)
        names = [package.name for package in workload.PACKAGES]
        # Tenant by tenant, and package by package in a tenant. `publish`
        # fails the test when a build is in hand at a publish.
        self.assertEqual(server.published,
                         [(tenant, name) for tenant in workload.TENANTS for name in names])
        self.assertEqual([wait[:2] for wait in server.waits], server.published)
        self.assertIn("team_a (tenant 1 of 3)", said)
        self.assertIn(f"team_c: {workload.PROVIDERS_PACKAGE} {workload.JOB_BUILD_VERSION} "
                      "in service after", said)

    def test_the_wait_of_a_package_is_its_own_limit(self):
        server = FakeServer()
        quiet(server.world().ensure_workload)
        limits = {name: limit for _tenant, name, limit in server.waits}
        for package in workload.PACKAGES:
            self.assertEqual(limits[package.name], package.build_timeout_s)

    def test_a_second_bring_up_publishes_nothing(self):
        server = FakeServer()
        quiet(server.world().ensure_workload)
        first = list(server.published)
        # A new command of the driver: a new world, the same server.
        quiet(server.world().ensure_workload)
        self.assertEqual(server.published, first)
        self.assertEqual(server.removed, [])

    def test_the_first_failed_build_stops_the_bring_up_with_the_error(self):
        failed = ("team_a", workload.PROVIDERS_PACKAGE)
        server = FakeServer(fail=[failed])
        world = server.world()
        with self.assertRaises(AssertionError) as raised:
            quiet(world.ensure_workload)
        message = str(raised.exception)
        first = message.splitlines()[0]
        self.assertTrue(first.startswith(
            f"{workload.PROVIDERS_PACKAGE} {workload.JOB_BUILD_VERSION} did not build in "
            "team_a: error[E0786]"), first)
        self.assertIn("Cannot allocate memory (os error 12)", message)
        # Nothing after it was published: not the next package, not team_b.
        self.assertEqual(server.published[-1], failed)
        self.assertTrue(all(tenant == "team_a" for tenant, _name in server.published))

    def test_the_next_bring_up_tries_a_failed_build_again(self):
        failed = ("team_a", workload.PROVIDERS_PACKAGE)
        server = FakeServer(fail=[failed])
        with self.assertRaises(AssertionError):
            quiet(server.world().ensure_workload)
        before = len(server.published)
        server.fail.clear()
        quiet(server.world().ensure_workload)
        # The failed version is removed and published one more time; the
        # packages of team_a that were built are not published again.
        self.assertEqual(server.removed, [failed])
        self.assertEqual(server.published[before], failed)
        self.assertEqual(server.published.count(failed), 2)
        team_a = [name for tenant, name in server.published if tenant == "team_a"]
        self.assertEqual(len(team_a), len(workload.PACKAGES) + 1)


class CompilerLimitsTest(unittest.TestCase):
    def test_the_suites_own_compilers_get_the_address_space_limit(self):
        from suite.tests import test_compilers
        self.assertEqual(StandingWorld.compiler_build_rlimit_mem,
                         workload.COMPILER_BUILD_RLIMIT_MEM)
        fake = test_compilers.FakeWorld([], chart_compilers=False, tenants=("team_a",))
        fake.provision("registry.example/compiler@sha256:1")
        args = fake.applied[0][1]["spec"]["template"]["spec"]["containers"][0]["args"]
        self.assertNotIn("--build-rlimit-mem", args)
        fake = test_compilers.FakeWorld([], chart_compilers=False, tenants=("team_a",))
        fake.world.compiler_build_timeout_s = workload.COMPILER_BUILD_TIMEOUT_S
        fake.world.compiler_build_rlimit_mem = workload.COMPILER_BUILD_RLIMIT_MEM
        fake.provision("registry.example/compiler@sha256:1")
        args = fake.applied[0][1]["spec"]["template"]["spec"]["containers"][0]["args"]
        self.assertEqual(args[-4:], ["--build-timeout-s", "3600", "--build-rlimit-mem", "8G"])

    def test_the_limits_are_in_the_forms_their_readers_take(self):
        # The compiler reads bytes or K, M, G; Kubernetes reads a quantity.
        self.assertRegex(workload.COMPILER_BUILD_RLIMIT_MEM, r"^[1-9][0-9]*[KMG]?$")
        # The chart reads a whole number of builds above zero.
        self.assertIsInstance(workload.COMPILER_MAX_BUILDS, int)
        self.assertGreater(workload.COMPILER_MAX_BUILDS, 0)


class WaitTest(unittest.TestCase):
    def test_a_wait_that_ends_gives_the_error_of_the_last_row(self):
        world = PublishWorld.__new__(PublishWorld)
        world.list_versions = lambda tenant, name, key: [
            {"version": "0.1.0", "build_status": "failed", "build_error": NO_MEMORY}]
        with mock.patch("bdd.world.time.sleep"), self.assertRaises(AssertionError) as raised:
            world.wait_build_status("team_a", "p", {"success"}, key="k", version="0.1.0",
                                    timeout_s=0.05)
        self.assertIn("build_error: error[E0786]", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
