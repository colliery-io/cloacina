"""The projects that a docs page shows (`harness/tutorial_pages.py`)."""

import unittest

from harness.tutorial_pages import projects_of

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
        files, commands = projects_of(PAGE)["orders"]
        self.assertEqual(files, {"src/lib.rs": "fn first() {}\n\nfn second() {}\n"})
        self.assertEqual(commands, ["cargo test"])

    def test_a_block_with_no_title_is_refused(self):
        with self.assertRaisesRegex(ValueError, "no title"):
            projects_of(PAGE + "```rust\nfn unchecked() {}\n```\n")

    def test_a_project_with_no_command_is_refused(self):
        with self.assertRaisesRegex(ValueError, "'other'"):
            projects_of(PAGE + '```python title="other/a.py"\npass\n```\n')


if __name__ == "__main__":
    unittest.main()
