"""Tests of the files in `.github/workflows`."""

import re
import unittest

from harness.paths import REPO_ROOT

HEAD_OF_PULL_REQUEST = re.compile(r"^\s*ref:.*(pull_request\.head|head_ref)")


class Checkout(unittest.TestCase):
    def test_no_checkout_takes_the_head_of_a_pull_request(self):
        """CLOACINA-T-1739: `Debug Binaries` builds the merge commit of a run.

        A job that checks out the head tests those binaries with other sources.
        """
        found = [
            f"{path.name}:{number}"
            for path in sorted((REPO_ROOT / ".github" / "workflows").glob("*.yml"))
            for number, line in enumerate(path.read_text().splitlines(), 1)
            if HEAD_OF_PULL_REQUEST.match(line)
        ]
        self.assertEqual(found, [])
