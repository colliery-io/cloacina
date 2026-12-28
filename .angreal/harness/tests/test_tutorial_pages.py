"""The projects that a docs page shows (`harness/tutorial_pages.py`)."""

import unittest
from pathlib import Path

from harness.tutorial_pages import local_manifest, projects_of

PAGE = """\
```rust title="orders/src/lib.rs"
fn first() {}
```
text
```rust title="orders/src/lib.rs"
fn second() {}
```
```bash title="orders"
cargo test
```
"""


class ProjectsOf(unittest.TestCase):
    def test_blocks_with_one_title_make_one_file(self):
        project = projects_of(PAGE)["orders"]
        self.assertEqual(project.files, {"src/lib.rs": "fn first() {}\n\nfn second() {}\n"})
        self.assertEqual(project.commands, ["cargo test"])

    def test_a_block_with_no_title_is_refused(self):
        with self.assertRaisesRegex(ValueError, "no title"):
            projects_of(PAGE + "```rust\nfn unchecked() {}\n```\n")

    def test_a_project_with_no_command_is_refused(self):
        with self.assertRaisesRegex(ValueError, "'other'"):
            projects_of(PAGE + '```python title="other/a.py"\npass\n```\n')


class LocalManifest(unittest.TestCase):
    def test_each_cloacina_crate_comes_from_the_checkout(self):
        manifest = (
            'cloacina = "0.15"\n'
            'cloacina-workflow = { version = "0.15", features = ["packaged"] }\n'
            'serde = { version = "1", features = ["derive"] }\n'
        )
        self.assertEqual(
            local_manifest(Path("/repo"), manifest),
            'cloacina = { path = "/repo/crates/cloacina" }\n'
            'cloacina-workflow = { path = "/repo/crates/cloacina-workflow", features = ["packaged"] }\n'
            'serde = { version = "1", features = ["derive"] }\n'
            "\n[workspace]\n",
        )


if __name__ == "__main__":
    unittest.main()
