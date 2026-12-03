"""Unit tests of `scripts/provider_wave.py` (CLOACINA-T-1345).

    python3 -I scripts/tests/test_provider_wave.py

Standard library only. Each test writes a small `providers/` tree into a
temporary folder and points the script at it.
"""

from __future__ import annotations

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
        self.saved = (wave.REPO, wave.PROVIDERS_DIR, wave.COMPAT)
        wave.REPO = self.repo
        wave.PROVIDERS_DIR = self.providers
        wave.COMPAT = self.providers / "COMPAT.toml"
        self.demo = self.write("cloacina-provider-demo", PATH_FORM, CERTIFY)
        self.db = self.write("cloacina-provider-db", NATIVE)
        # Not a provider: no Cargo.toml at its root, and not the prefix.
        (self.providers / "aws-emulator" / "smoke").mkdir(parents=True)
        (self.providers / "aws-emulator" / "smoke" / "Cargo.toml").write_text("[package]\n")
        (self.repo / "Cargo.toml").write_text(
            '[workspace]\n\n[workspace.package]\nversion = "0.13.2"\nedition = "2024"\n'
        )

    def tearDown(self):
        wave.REPO, wave.PROVIDERS_DIR, wave.COMPAT = self.saved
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

    def test_matrix_rows(self):
        rows = {r["dir"]: r for r in wave.matrix_rows(lambda name: "0.2.0" if name.endswith("db") else None)}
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

    def test_core_version_is_major_minor(self):
        self.assertEqual(wave.core_version(), "0.13")

    # --- ship form ----------------------------------------------------

    def test_ship_form(self):
        changes = wave.ship_form(self.demo, "0.13")
        text = (self.demo / "Cargo.toml").read_text()
        self.assertIn('cloacina-macros = "0.13"\n', text)
        self.assertIn(
            'cloacina-constructor-contract = { version = "0.13", features = ["http"] }\n', text)
        # path + version: the path goes, the version the author wrote stays.
        self.assertIn('cloacina-testing = "0.13"\n', text)
        self.assertNotIn("path =", text)
        self.assertNotIn("publish = false", text)
        self.assertIn('serde = { version = "1", features = ["derive"] }', text)
        certify = (self.demo / "certify" / "Cargo.toml").read_text()
        self.assertIn('cloacina = { version = "0.13", features = ["constructors-wasm"] }', certify)
        self.assertIn('cloacina-build = "0.13"', certify)
        self.assertIn("publish = false", certify)  # the harness is never published
        self.assertEqual(len(changes), 7)
        # The guard now passes the ship-form checks, and the pin is read.
        self.assertEqual(wave.core_pin(self.demo / "Cargo.toml"), "0.13")
        self.assertEqual(
            [f for f in wave.guard(self.demo) if "CHANGELOG" not in f], [])

    def test_ship_form_is_idempotent_and_keeps_version_deps(self):
        wave.ship_form(self.demo, "0.13")
        self.assertEqual(wave.ship_form(self.demo, "0.13"), [])
        self.assertEqual(wave.ship_form(self.db, "0.14"), [])
        self.assertIn('cloacina-constructor-contract = "0.13"', (self.db / "Cargo.toml").read_text())

    def test_ship_form_needs_major_minor(self):
        with self.assertRaises(ValueError):
            wave.ship_form(self.demo, "0.13.0")

    def test_core_pin_of_a_path_dep_is_none(self):
        self.assertIsNone(wave.core_pin(self.demo / "Cargo.toml"))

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
             "published": "no", "failed_step": "certify"},
            {"name": "cloacina-provider-db", "version": "0.2.0", "certified": True,
             "published": "yes"},
        )
        notes = wave.wave_notes("2026.12", wave.read_verdicts(d), dry_run=False)
        self.assertIn("| `cloacina-provider-demo` | 0.1.0 | wasm | left out: certify failed |", notes)
        self.assertIn("| `cloacina-provider-db` | 0.2.0 | native | published 0.2.0 |", notes)

        class Args:
            wave = "2026.12"
            certified = None
            verdicts = str(d)
        wave.cmd_compat(Args)
        rows = wave.compat_rows()
        self.assertEqual(rows["cloacina-provider-db"]["wave"], "2026.12")
        self.assertEqual(rows["cloacina-provider-db"]["certified_core"], "0.13")
        self.assertEqual(rows["cloacina-provider-demo"]["wave"], "never-certified")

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


if __name__ == "__main__":
    unittest.main(verbosity=2)
