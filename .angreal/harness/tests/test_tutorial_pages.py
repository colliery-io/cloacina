"""The projects that a docs page shows (`harness/tutorial_pages.py`)."""

import unittest

from harness.paths import REPO_ROOT
from harness.tutorial_pages import (
    PYTHON_ENDINGS,
    PYTHON_EXCERPT_PAGES,
    PYTHON_OUTPUT,
    projects_of,
    python_pages,
    python_project_of,
)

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


class PythonPages(unittest.TestCase):
    def test_the_blocks_make_one_program_in_page_order(self):
        text = "```python\nimport a\n```\n```rust\nfn x() {}\n```\n```python\na.b()\n```\n"
        files, commands = python_project_of("a-page", text)
        self.assertEqual(files, {"program.py": "import a\n\na.b()\n"})
        self.assertEqual(commands, ["python program.py"])

    def test_a_result_in_a_comment_is_an_assertion(self):
        files, _ = python_project_of("a-page", '```python\nresult = f()\n# → {"n": 1}\n```\n')
        self.assertIn('assert result == {"n": 1}, result', files["program.py"])

    def test_titled_blocks_make_a_project(self):
        text = (
            '```python title="p/a.py"\nx = 1\n```\n```toml\n[package]\n```\n'
            '```bash title="p"\npython a.py\n```\n```bash\ncp a b\n```\n'
        )
        self.assertEqual(python_project_of("a-page", text), ({"a.py": "x = 1\n"}, ["python a.py"]))
        with self.assertRaisesRegex(ValueError, "has no title"):
            python_project_of("a-page", text + "```python\ny = 2\n```\n")

    def test_the_lists_name_pages_and_files_that_exist(self):
        run = {name for name, _ in python_pages(REPO_ROOT)}
        self.assertLessEqual({*PYTHON_OUTPUT, *PYTHON_ENDINGS}, run)
        self.assertFalse(run & PYTHON_EXCERPT_PAGES.keys())
        for example in PYTHON_EXCERPT_PAGES.values():
            self.assertTrue((REPO_ROOT / example).is_file(), example)


if __name__ == "__main__":
    unittest.main()
