"""Unit tests of `scripts/provider_wave.py` (CLOACINA-T-1345, CLOACINA-T-1365).

    python3 -I scripts/tests/test_provider_wave.py

Standard library only. Each test writes a small `providers/` tree into a
temporary folder and points the script at it.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
sys.path.insert(0, SCRIPTS)

import provider_wave as wave  # noqa: E402

# A provider on main before a release: path deps on core, `publish = false`.
PATH_FORM = """[workspace]

[package]
exclude = ["certify"]
name = "cloacina-provider-demo"
version = "0.1.0"
publish = false

[package.metadata.cloacina]
wasm-target = "wasm32-wasip3"

[dependencies]
cloacina-macros = { path = "../../crates/cloacina-macros" }
cloacina-constructor-contract = { path = "../../crates/cloacina-constructor-contract", features = ["http"] }
serde = { version = "1", features = ["derive"] }

[dev-dependencies]
cloacina-testing = { path = "../../crates/cloacina-testing", version = "0.13" }
"""

CERTIFY = """[package]
name = "certify-demo"
version = "0.1.0"
publish = false

[workspace]

[dependencies]
cloacina = { path = "../../../crates/cloacina", features = ["constructors-wasm"] }
cloacina-workflow = { path = "../../../crates/cloacina-workflow" }
tokio = { version = "1.0", features = ["full"] }

[build-dependencies]
cloacina-build = { path = "../../../crates/cloacina-build" }
"""

NATIVE = """[workspace]

[package]
name = "cloacina-provider-db"
version = "0.2.0"

[package.metadata.cloacina]
runtime = "native"
certify-services = ["postgres", "kafka"]

[dependencies]
cloacina-constructor-contract = "0.13"
"""


class WaveTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        self.providers = self.repo / "providers"
        self.saved = (wave.REPO, wave.PROVIDERS_DIR, wave.COMPAT, wave.DEV_PATCH)
        wave.REPO = self.repo
        wave.PROVIDERS_DIR = self.providers
        wave.COMPAT = self.providers / "COMPAT.toml"
        wave.DEV_PATCH = self.providers / ".cargo" / "config.toml"
        for name, extra in (("cloacina-macros", ""), ("cloacina-testing", "publish = false\n")):
            (self.repo / "crates" / name).mkdir(parents=True)
            (self.repo / "crates" / name / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "0.13.0"\n{extra}')
        self.demo = self.write("cloacina-provider-demo", PATH_FORM, CERTIFY)
        self.db = self.write("cloacina-provider-db", NATIVE)
        # Not a provider: no Cargo.toml at its root, and not the prefix.
        (self.providers / "aws-emulator" / "smoke").mkdir(parents=True)
        (self.providers / "aws-emulator" / "smoke" / "Cargo.toml").write_text("[package]\n")

    def tearDown(self):
        wave.REPO, wave.PROVIDERS_DIR, wave.COMPAT, wave.DEV_PATCH = self.saved
        self.tmp.cleanup()

    def write(self, name, manifest, certify=None):
        d = self.providers / name
        d.mkdir(parents=True)
        (d / "Cargo.toml").write_text(manifest)
        if certify:
            (d / "certify").mkdir()
            (d / "certify" / "Cargo.toml").write_text(certify)
        return d

    # --- discovery and metadata ---------------------------------------

    def test_providers_are_found_by_prefix(self):
        self.assertEqual([d.name for d in wave.providers()],
                         ["cloacina-provider-db", "cloacina-provider-demo"])

    def test_a_support_crate_is_not_a_provider(self):
        self.write("cloacina-provider-sql-common", """[workspace]

[package]
name = "cloacina-provider-sql-common"
version = "0.1.0"

[package.metadata.cloacina]
provider = false
""")
        self.assertEqual([d.name for d in wave.providers()],
                         ["cloacina-provider-db", "cloacina-provider-demo"])

    # --- support crates (CLOACINA-T-1593) -------------------------------

    SUPPORT = """[workspace]

[package]
name = "cloacina-provider-sql-common"
version = "0.2.0"

[package.metadata.cloacina]
provider = false
"""

    def sql_provider(self):
        self.write("cloacina-provider-sql-common", self.SUPPORT)
        return self.write("cloacina-provider-pg", NATIVE.replace("cloacina-provider-db", "cloacina-provider-pg")
                          + 'cloacina-provider-sql-common = "0.2"\n'
                          + '\n[dev-dependencies]\n'
                          + 'cloacina-provider-sql-common = { version = "0.2", features = ["test-support"] }\n')

    def test_a_support_crate_is_a_candidate_when_its_version_is_not_on_crates_io(self):
        self.sql_provider()
        self.assertEqual([d.name for d in wave.support_crates()], ["cloacina-provider-sql-common"])
        rows = wave.support_rows(lambda name: ["0.1.0"])
        self.assertEqual(rows, [{"dir": "cloacina-provider-sql-common", "name": "cloacina-provider-sql-common",
                                 "version": "0.2.0", "candidate": True}])
        self.assertFalse(wave.support_rows(lambda name: ["0.1.0", "0.2.0"])[0]["candidate"])
        self.assertTrue(wave.support_rows(lambda name: [])[0]["candidate"])  # never published

    def test_support_deps(self):
        pg = self.sql_provider()
        self.assertEqual([(n, v) for _, n, v in wave.support_deps(pg)],
                         [("cloacina-provider-sql-common", "0.2.0")])
        self.assertEqual(wave.support_deps(self.db), [])

    def test_support_patch_names_the_unpublished_support_crate_only(self):
        pg = self.sql_provider()
        config = self.repo / "cargo-home" / "config.toml"
        self.assertEqual(wave.support_patch(pg, config, lambda name: ["0.1.0"]),
                         [("cloacina-provider-sql-common", "0.2.0")])
        text = config.read_text()
        self.assertIn("[patch.crates-io]", text)
        path = (self.providers / "cloacina-provider-sql-common").resolve()
        self.assertIn(f'cloacina-provider-sql-common = {{ path = "{path}" }}', text)
        self.assertNotIn("crates/", text)  # never core
        patches = [line for line in text.splitlines() if "= { path" in line]
        self.assertEqual(len(patches), 1)
        # It does not write over a cargo config, and boundary still holds.
        with self.assertRaises(ValueError):
            wave.support_patch(pg, config, lambda name: [])
        self.assertEqual(wave.boundary(pg), [])

    def test_support_patch_writes_nothing_when_crates_io_has_the_version(self):
        pg = self.sql_provider()
        config = self.repo / "cargo-home" / "config.toml"
        self.assertEqual(wave.support_patch(pg, config, lambda name: ["0.2.0"]), [])
        self.assertFalse(config.exists())
        self.assertEqual(wave.support_patch(self.db, config, lambda name: []), [])
        self.assertFalse(config.exists())

    def test_boundary_still_refuses_a_committed_patch_of_a_support_crate(self):
        pg = self.sql_provider()
        (pg / "Cargo.toml").write_text((pg / "Cargo.toml").read_text()
                                       + '\n[patch.crates-io]\ncloacina-provider-sql-common = { path = "../cloacina-provider-sql-common" }\n')
        self.assertTrue(any("[patch] table" in f for f in wave.boundary(pg)))

    # The entry of a lock file that was written with the support patch.
    LOCAL_ENTRY = """version = 4

[[package]]
name = "cloacina-provider-pg"
version = "0.2.0"
dependencies = [
 "cloacina-provider-sql-common",
]

[[package]]
name = "cloacina-provider-sql-common"
version = "0.2.0"
dependencies = [
 "serde_json",
]
"""
    PUBLISHED_ENTRY = LOCAL_ENTRY.replace(
        'sql-common"\nversion = "0.2.0"\n',
        'sql-common"\nversion = "0.2.0"\n'
        'source = "registry+https://github.com/rust-lang/crates.io-index"\n')

    def test_boundary_refuses_a_lock_file_with_a_support_crate_from_its_folder(self):
        # CLOACINA-T-1595: `cargo publish` refused duckdb, mysql and postgres.
        pg = self.sql_provider()
        (pg / "certify").mkdir()
        for lock in (pg / "Cargo.lock", pg / "certify" / "Cargo.lock"):
            lock.write_text(self.LOCAL_ENTRY)
            fails = wave.boundary(pg)
            self.assertEqual(len(fails), 1, fails)
            self.assertIn(f"{lock.relative_to(self.repo)}: takes the support crate "
                          "cloacina-provider-sql-common 0.2.0 from its folder", fails[0])
            self.assertIn("cargo update --workspace", fails[0])
            lock.write_text(self.PUBLISHED_ENTRY)
            self.assertEqual(wave.boundary(pg), [])

    def test_a_lock_file_names_the_provider_itself_by_folder(self):
        (self.db / "Cargo.lock").write_text(self.LOCK)
        self.assertEqual(wave.boundary(self.db), [])

    def test_support_check_and_wait(self):
        pg = self.sql_provider()
        self.assertEqual(wave.support_check(pg, lambda n, v: True), [])
        fails = wave.support_check(pg, lambda n, v: False)
        self.assertEqual(len(fails), 1)
        self.assertIn("cloacina-provider-sql-common 0.2.0 is not on crates.io", fails[0])
        self.assertEqual(wave.support_check(self.db, lambda n, v: False), [])
        seen = iter([False, False, True])
        slept = []
        self.assertTrue(wave.support_wait("x", "1.0.0", timeout=60, every=10,
                                          has=lambda n, v: next(seen), sleep=slept.append))
        self.assertEqual(slept, [10, 10])
        self.assertFalse(wave.support_wait("x", "1.0.0", timeout=20, every=10,
                                           has=lambda n, v: False, sleep=lambda s: None))

    def test_index_path(self):
        self.assertEqual(wave.index_path("cloacina-provider-sql-common"),
                         "cl/oa/cloacina-provider-sql-common")
        self.assertEqual(wave.index_path("abc"), "3/a/abc")
        self.assertEqual(wave.index_path("ab"), "2/ab")

    def test_a_leg_on_the_local_support_crate_says_so(self):
        pg = {"name": "cloacina-provider-pg", "dir": "cloacina-provider-pg", "version": "0.2.0",
              "candidate": True, "published": "dry-run", "core": "0.13", "certified": True,
              "local_support": "cloacina-provider-sql-common 0.2.0"}
        d = self.legs(pg, {"name": "cloacina-provider-sql-common", "dir": "cloacina-provider-sql-common",
                           "version": "0.2.0", "stage": "support", "published": "dry-run"})
        v = wave.read_verdicts(d)
        self.assertNotIn("cloacina-provider-sql-common", v)  # not a provider leg
        self.assertIn("certified against the local cloacina-provider-sql-common 0.2.0, not on crates.io",
                      wave.provider_state(v["cloacina-provider-pg"]))
        self.assertEqual(wave.gate_rows(v), [
            {"dir": "cloacina-provider-pg", "name": "cloacina-provider-pg", "version": "0.2.0"}])
        support = wave.read_support_verdicts(d)
        notes = wave.wave_notes("2026.12", v, dry_run=True, support=support)
        self.assertIn("| `cloacina-provider-sql-common` | 0.2.0 | `cargo publish --dry-run` of 0.2.0 passed |",
                      notes)
        self.assertEqual(wave.support_state({"published": "yes", "version": "0.2.0"}), "published 0.2.0")
        self.assertEqual(wave.support_state({"published": "failed", "version": "0.2.0"}),
                         "publish of 0.2.0 failed")

    def test_matrix_rows(self):
        rows = {r["dir"]: r for r in wave.matrix_rows(
            lambda name: "0.2.0" if name.endswith("db") else None, lambda name: ["0.13.0"])}
        self.assertEqual(rows["cloacina-provider-demo"]["wasm_target"], "wasm32-wasip3")
        self.assertEqual(rows["cloacina-provider-demo"]["runtime"], "wasm")
        self.assertEqual(rows["cloacina-provider-demo"]["services"], [])
        self.assertTrue(rows["cloacina-provider-demo"]["candidate"])
        self.assertEqual(rows["cloacina-provider-db"]["wasm_target"], "")
        self.assertEqual(rows["cloacina-provider-db"]["services"], ["postgres", "kafka"])
        self.assertFalse(rows["cloacina-provider-db"]["candidate"])

    def test_wasm_target_defaults_to_wasip2(self):
        (self.demo / "Cargo.toml").write_text(PATH_FORM.replace('wasm-target = "wasm32-wasip3"\n', ""))
        self.assertEqual(wave.wasm_target(self.demo / "Cargo.toml"), "wasm32-wasip2")

    def test_unknown_wasm_target_and_service_fail(self):
        (self.demo / "Cargo.toml").write_text(PATH_FORM.replace("wasip3", "wasip9"))
        with self.assertRaises(ValueError):
            wave.wasm_target(self.demo / "Cargo.toml")
        (self.db / "Cargo.toml").write_text(NATIVE.replace('"kafka"', '"redis"'))
        with self.assertRaises(ValueError):
            wave.certify_services(self.db / "Cargo.toml")

    # --- build boundary and dev patch ---------------------------------

    def test_boundary_refuses_path_deps_on_core(self):
        fails = wave.boundary(self.demo)
        self.assertEqual(len([f for f in fails if "path dep on core" in f]), 6)
        self.assertTrue(any("certify/Cargo.toml: path dep on core: cloacina-build" in f
                            for f in fails))
        self.assertEqual(wave.boundary(self.db), [])

    def test_boundary_refuses_a_patch_table(self):
        (self.db / "Cargo.toml").write_text(NATIVE + '\n[patch.crates-io]\nx = { path = "y" }\n')
        self.assertEqual(len(wave.boundary(self.db)), 1)

    def test_dev_patch_on_and_off(self):
        self.assertIn("off", wave.dev_patch("status"))
        wave.dev_patch("on")
        text = wave.DEV_PATCH.read_text()
        self.assertIn("[patch.crates-io]", text)
        self.assertIn(f'cloacina-macros = {{ path = "{(self.repo / "crates" / "cloacina-macros").resolve()}" }}', text)
        self.assertNotIn("cloacina-testing", text)  # publish = false: not on crates.io
        # A release refuses to build with the dev patch on.
        self.assertTrue(any("dev patch is on" in f for f in wave.boundary(self.db)))
        self.assertTrue(any("dev patch is on" in f for f in wave.guard(self.db)))
        wave.dev_patch("off")
        self.assertFalse(wave.DEV_PATCH.exists())
        self.assertFalse(wave.DEV_PATCH.parent.exists())
        self.assertEqual(wave.boundary(self.db), [])

    def test_guard_names_each_path_dep_once(self):
        fails = wave.guard(self.demo)
        self.assertEqual(len([f for f in fails if "cloacina-macros" in f]), 1)
        self.assertTrue(any("publish = false" in f for f in fails))

    def test_core_floor(self):
        self.assertIsNone(wave.core_floor(self.demo / "Cargo.toml"))  # a path dep
        self.assertEqual(wave.core_floor(self.db / "Cargo.toml"), "0.13")
        table = NATIVE.replace('cloacina-constructor-contract = "0.13"',
                               'cloacina-constructor-contract = { version = ">=0.14, <0.17", features = ["http"] }')
        (self.db / "Cargo.toml").write_text(table)
        self.assertEqual(wave.core_floor(self.db / "Cargo.toml"), "0.14")

    def test_floor_of_a_requirement(self):
        for req, floor in (("0.13", "0.13"), ("^0.13", "0.13"), ("=0.13.2", "0.13"),
                           ("~0.13.1", "0.13"), (">=0.13, <0.16", "0.13"), ("1", "1.0"),
                           ("<0.16", None), ("*", None), (">0.13", None)):
            self.assertEqual(wave.floor_of(req), floor, req)

    # --- the core window (CLOACINA-T-1365) ------------------------------

    def test_window_of_the_first_wave_holds_the_floor_only(self):
        self.assertEqual(wave.core_window("0.13", ["0.13.0"]), ["0.13"])

    def test_window_is_the_floor_and_the_next_two_published_minors(self):
        published = ["0.13.0", "0.13.1", "0.14.0", "0.15.2", "0.16.0"]
        self.assertEqual(wave.core_window("0.13", published), ["0.13", "0.14", "0.15"])

    def test_window_skips_older_minors_and_pre_releases(self):
        published = ["0.10.0", "0.12.0", "0.13.0", "0.14.0-rc.1", "0.15.0"]
        self.assertEqual(wave.core_window("0.13", published), ["0.13", "0.15"])
        # The floor is not published yet: the window has what is, from it up.
        self.assertEqual(wave.core_window("0.13", ["0.12.0"]), [])
        self.assertEqual(wave.core_window("0.13", ["0.12.0", "0.14.1"]), ["0.14"])

    def test_newest_patch(self):
        self.assertEqual(wave.newest_patch(["0.13.0", "0.13.10", "0.13.2", "0.14.0"], "0.13"), "0.13.10")
        self.assertIsNone(wave.newest_patch(["0.12.0"], "0.13"))

    def test_matrix_has_one_row_per_provider_and_core(self):
        published = ["0.12.0", "0.13.0", "0.14.0", "0.15.0", "0.16.0"]
        rows = wave.matrix_rows(lambda name: None, lambda name: published)
        db = [(r["core"], r["first"]) for r in rows if r["dir"] == "cloacina-provider-db"]
        self.assertEqual(db, [("0.13", True), ("0.14", False), ("0.15", False)])
        self.assertTrue(all(r["window"] == ["0.13", "0.14", "0.15"]
                            for r in rows if r["dir"] == "cloacina-provider-db"))
        # A path dep has no floor: one leg, which fails and names why.
        demo = [r for r in rows if r["dir"] == "cloacina-provider-demo"]
        self.assertEqual(len(demo), 1)
        self.assertEqual(demo[0]["core"], "")
        self.assertIn("no core floor", demo[0]["core_error"])

    def test_matrix_row_with_no_published_core_in_the_window(self):
        rows = wave.matrix_rows(lambda name: None, lambda name: ["0.12.0"])
        db = [r for r in rows if r["dir"] == "cloacina-provider-db"]
        self.assertEqual([r["core"] for r in db], [""])
        self.assertIn("no published core at or above the floor 0.13", db[0]["core_error"])

    # --- pin-core: the leg's lock files take the published core -----------

    LOCK = """version = 4

[[package]]
name = "cloacina"
version = "0.14.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "cloacina-macros"
version = "0.14.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "cloacina-provider-db"
version = "0.2.0"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""

    def fake_cargo(self, lock, refuse=()):
        calls = []

        class Done:
            def __init__(self, rc):
                self.returncode = rc

        def run(cmd, cwd):
            calls.append(cmd)
            spec, target = cmd[3], cmd[5]
            name, _, version = spec.partition("@")
            if name in refuse:
                return Done(101)
            text = lock.read_text().replace(
                f'name = "{name}"\nversion = "{version}"', f'name = "{name}"\nversion = "{target}"')
            lock.write_text(text)
            return Done(0)
        return run, calls

    def test_lock_core_packages(self):
        self.assertEqual(wave.lock_core_packages(self.LOCK),
                         [("cloacina", "0.14.0"), ("cloacina-macros", "0.14.0")])

    def test_pin_core_resolves_each_core_crate_to_the_newest_patch(self):
        lock = self.db / "Cargo.lock"
        lock.write_text(self.LOCK)
        run, calls = self.fake_cargo(lock)
        fails = wave.pin_core(self.db, "0.13", lambda name: ["0.13.0", "0.13.2", "0.14.0"], run)
        self.assertEqual(fails, [])
        self.assertEqual(wave.lock_core_packages(lock.read_text()),
                         [("cloacina", "0.13.2"), ("cloacina-macros", "0.13.2")])
        self.assertEqual(calls[0], ["cargo", "update", "-p", "cloacina@0.14.0", "--precise", "0.13.2"])
        # Already there: nothing to run.
        run, calls = self.fake_cargo(lock)
        self.assertEqual(wave.pin_core(self.db, "0.13", lambda name: ["0.13.2"], run), [])
        self.assertEqual(calls, [])

    def test_pin_core_fails_and_names_the_core(self):
        lock = self.db / "Cargo.lock"
        lock.write_text(self.LOCK)
        run, _ = self.fake_cargo(lock, refuse=("cloacina",))
        fails = wave.pin_core(self.db, "0.15", lambda name: ["0.15.0"], run)
        self.assertEqual(len(fails), 1)
        self.assertIn("core 0.15", fails[0])
        self.assertIn("does the committed range admit it", fails[0])
        run, _ = self.fake_cargo(lock)
        fails = wave.pin_core(self.db, "0.15", lambda name: ["0.14.0"], run)
        self.assertIn("has no published release of core 0.15", fails[0])

    # --- verdicts, notes and COMPAT -------------------------------------

    def verdicts(self, demo, db):
        d = self.repo / "verdicts"
        (d / "a").mkdir(parents=True)
        (d / "a" / "demo.json").write_text(json.dumps(demo))
        (d / "db.json").write_text(json.dumps(db))
        return d

    def test_notes_and_compat_from_verdicts(self):
        d = self.verdicts(
            {"name": "cloacina-provider-demo", "version": "0.1.0", "certified": False,
             "published": "no", "failed_step": "certify", "core": "0.13"},
            {"name": "cloacina-provider-db", "version": "0.2.0", "certified": True,
             "published": "yes", "core": "0.13"},
        )
        notes = wave.wave_notes("2026.12", wave.read_verdicts(d), dry_run=False)
        self.assertIn("| `cloacina-provider-demo` | 0.1.0 | wasm | 0.13 fail | left out: certify failed |", notes)
        self.assertIn("| `cloacina-provider-db` | 0.2.0 | native | 0.13 pass | published 0.2.0 |", notes)

        class Args:
            wave = "2026.12"
            certified = None
            verdicts = str(d)
        wave.cmd_compat(Args)
        rows = wave.compat_latest()
        self.assertEqual(rows["cloacina-provider-db"]["wave"], "2026.12")
        self.assertEqual(rows["cloacina-provider-db"]["certified_core"], "0.13")
        self.assertEqual(rows["cloacina-provider-demo"]["wave"], "never-certified")

    def legs(self, *legs):
        d = self.repo / "legs"
        d.mkdir(exist_ok=True)
        for i, leg in enumerate(legs):
            (d / f"certify-{i}.json").write_text(json.dumps(leg))
        return d

    def test_one_failed_leg_refuses_the_publish_and_names_the_core(self):
        db = {"name": "cloacina-provider-db", "dir": "cloacina-provider-db", "version": "0.2.0",
              "candidate": True, "published": "dry-run"}
        demo = {"name": "cloacina-provider-demo", "dir": "cloacina-provider-demo",
                "version": "0.1.0", "candidate": True, "published": "no"}
        d = self.legs(
            dict(db, core="0.14", certified=False, failed_step="certify against core 0.14",
                 published="no"),
            dict(db, core="0.13", certified=True),
            dict(db, core="0.15", certified=True, published="no"),
            dict(demo, core="0.13", certified=True),
        )
        v = wave.read_verdicts(d)
        self.assertFalse(v["cloacina-provider-db"]["certified"])
        self.assertEqual(v["cloacina-provider-db"]["cores"], {"0.13": True, "0.14": False, "0.15": True})
        self.assertEqual(wave.provider_state(v["cloacina-provider-db"]),
                         "left out: certify against core 0.14 failed")
        self.assertEqual(wave.gate_rows(v), [
            {"dir": "cloacina-provider-demo", "name": "cloacina-provider-demo", "version": "0.1.0"}])
        notes = wave.wave_notes("2026.12", v, dry_run=True)
        self.assertIn("| 0.13 pass, 0.14 fail, 0.15 pass | left out: certify against core 0.14 failed |",
                      notes)

    def test_a_leg_with_no_verdict_refuses_the_publish_and_names_the_core(self):
        """CLOACINA-T-1751: a leg that gets no runner writes no verdict file."""
        published = ["0.13.0", "0.14.0"]
        matrix = [r for r in wave.matrix_rows(lambda name: None, lambda name: published)
                  if r["dir"] == "cloacina-provider-db"]
        self.assertEqual([r["core"] for r in matrix], ["0.13", "0.14"])
        db = {"name": matrix[0]["name"], "dir": "cloacina-provider-db", "version": "0.2.0",
              "candidate": True, "published": "pending", "certified": True}
        d = self.legs(dict(db, core="0.13"))
        out, err = io.StringIO(), io.StringIO()
        args = ["--verdicts", str(d), "--matrix", json.dumps(matrix)]
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            self.assertEqual(wave.main(["gate", *args]), 0)
        self.assertEqual(json.loads(out.getvalue()), [])
        self.assertIn(f"{db['name']} is left out: certify against core 0.14 (no verdict) failed",
                      err.getvalue())
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            wave.main(["notes", "--wave", "2026.12", *args])
        self.assertIn("| 0.13 pass, 0.14 fail | left out: certify against core 0.14 (no verdict) failed |",
                      out.getvalue())
        # No leg of the provider wrote a verdict.
        v = wave.read_verdicts(self.repo / "no-verdicts", matrix)
        self.assertEqual(wave.gate_rows(v), [])
        self.assertEqual(v[db["name"]]["cores"], {"0.13": False, "0.14": False})
        # Each leg wrote one.
        d = self.legs(dict(db, core="0.13"), dict(db, core="0.14"))
        self.assertEqual([r["name"] for r in wave.gate_rows(wave.read_verdicts(d, matrix))], [db["name"]])

    def test_compat_records_the_passing_legs_of_a_refused_provider(self):
        db = {"name": "cloacina-provider-db", "dir": "cloacina-provider-db", "version": "0.2.0",
              "candidate": True, "published": "no"}
        d = self.legs(dict(db, core="0.13", certified=True),
                      dict(db, core="0.14", certified=False, failed_step="certify against core 0.14"),
                      dict(db, core="0.15", certified=True))
        v = wave.read_verdicts(d)
        self.assertEqual(wave.gate_rows(v), [])  # the failed leg refuses the publish

        class Args:
            wave = "2027.05"
            certified = None
            verdicts = str(d)
        wave.cmd_compat(Args)
        rows = [r for r in wave.compat_rows() if r["name"] == "cloacina-provider-db"]
        self.assertEqual([(r["certified_core"], r["wave"]) for r in rows],
                         [("0.13", "2027.05"), ("0.15", "2027.05")])

    def test_compat_has_one_row_per_provider_and_core(self):
        db = {"name": "cloacina-provider-db", "dir": "cloacina-provider-db", "version": "0.2.0",
              "candidate": False, "published": "no"}
        d = self.legs(*(dict(db, core=c, certified=True) for c in ("0.13", "0.14", "0.15")))

        class Args:
            wave = "2027.03"
            certified = None
            verdicts = str(d)
        wave.cmd_compat(Args)
        rows = [r for r in wave.compat_rows() if r["name"] == "cloacina-provider-db"]
        self.assertEqual([(r["certified_core"], r["wave"]) for r in rows],
                         [("0.13", "2027.03"), ("0.14", "2027.03"), ("0.15", "2027.03")])
        self.assertEqual(wave.compat_latest()["cloacina-provider-db"]["certified_core"], "0.15")

        # A later wave where db fails one leg: its rows stay as they were.
        d2 = self.repo / "legs2"
        d2.mkdir()
        (d2 / "a.json").write_text(json.dumps(dict(db, core="0.13", certified=False,
                                                   failed_step="certify against core 0.13")))
        Args.wave, Args.verdicts = "2027.04", str(d2)
        wave.cmd_compat(Args)
        rows = [r for r in wave.compat_rows() if r["name"] == "cloacina-provider-db"]
        self.assertEqual([(r["certified_core"], r["wave"]) for r in rows],
                         [("0.13", "2027.03"), ("0.14", "2027.03"), ("0.15", "2027.03")])

    def test_publish_verdict_updates_the_certify_verdict(self):
        d = self.verdicts(
            {"name": "cloacina-provider-demo", "version": "0.1.0", "certified": False,
             "published": "no", "failed_step": "guard"},
            {"name": "cloacina-provider-db", "version": "0.2.0", "certified": True,
             "published": "pending"},
        )
        # "0-publish" sorts first: the order of the files does not matter.
        (d / "0-publish.json").write_text(json.dumps(
            {"name": "cloacina-provider-db", "stage": "publish", "published": "yes"}))
        v = wave.read_verdicts(d)
        self.assertEqual(v["cloacina-provider-db"]["published"], "yes")
        self.assertTrue(v["cloacina-provider-db"]["certified"])

    def test_states(self):
        self.assertIn("no verdict", wave.provider_state(None))
        self.assertEqual(wave.provider_state({"certified": True, "published": "no"}),
                         "certified (no new version)")
        self.assertIn("dry-run", wave.provider_state(
            {"certified": True, "published": "dry-run", "version": "1.0.0"}))
        self.assertIn("publish of 1.0.0 failed", wave.provider_state(
            {"certified": True, "published": "failed", "version": "1.0.0"}))
        self.assertEqual(wave.provider_state({"certified": False, "failed_step": "guard"}),
                         "left out: guard failed")
        self.assertIn("did not run", wave.provider_state(
            {"certified": True, "published": "pending", "version": "1.0.0"}))


if __name__ == "__main__":
    unittest.main(verbosity=2)
