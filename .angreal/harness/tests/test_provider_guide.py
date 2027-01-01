"""Tests of `harness.provider_guide`."""

import unittest
from pathlib import Path

from harness import provider_guide
from harness.paths import REPO_ROOT

PAGE = '''Text.

```toml title="Cargo.toml"
cloacina-macros = "0.15"
```

```rust title="src/lib.rs"
struct A;
```

```rust
struct NotAFile;
```

```rust title="src/lib.rs"
struct B;
```
'''


class ProviderGuide(unittest.TestCase):
    def test_blocks_with_one_title_are_one_file(self):
        self.assertEqual(
            provider_guide.files_of(PAGE),
            {"Cargo.toml": 'cloacina-macros = "0.15"\n', "src/lib.rs": "struct A;\n\nstruct B;\n"},
        )

    def test_a_manifest_gets_each_crate_of_the_checkout(self):
        manifest = provider_guide.with_local_crates('cloacina-macros = "0.15"\n', REPO_ROOT)
        _, patches = manifest.split("[patch.crates-io]\n")
        for crate in provider_guide.LOCAL_CRATES:
            self.assertIn(f'{crate} = {{ path = "{REPO_ROOT.as_posix()}/crates/{crate}" }}\n', patches)

    def test_a_crate_from_crates_io_is_found(self):
        lock = (
            '[[package]]\nname = "cloacina-macros"\nversion = "0.15.0"\n\n'
            '[[package]]\nname = "cloacina"\nversion = "0.14.0"\nsource = "registry+https://x"\n'
        )
        self.assertEqual(provider_guide.crates_from_registry(lock), ["cloacina"])

    def test_the_page_shows_each_crate(self):
        files = provider_guide.files_of((REPO_ROOT / provider_guide.PAGE).read_text())
        for crate in provider_guide.CRATES:
            self.assertIn((Path(crate) / "Cargo.toml").as_posix(), files)


if __name__ == "__main__":
    unittest.main()
