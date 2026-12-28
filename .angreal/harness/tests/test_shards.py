"""Tests of `harness.shards`."""

import unittest

from harness.shards import WASM_DEMOS, shard_examples

EMBEDDED = ["cron", "retries", "deferred"]
PACKAGED = [f"packaged-{n}" for n in range(10)] + [*WASM_DEMOS]


class ShardExamples(unittest.TestCase):
    def test_each_example_is_in_one_shard(self):
        for shards in (1, 2, 3, 20):
            dealt = [name for group in shard_examples(EMBEDDED, PACKAGED, shards) for name in group]
            self.assertEqual(sorted(dealt), sorted(EMBEDDED + PACKAGED), shards)

    def test_the_embedded_examples_stay_together_and_apart_from_the_wasm_demos(self):
        groups = shard_examples(EMBEDDED, PACKAGED, 2)
        self.assertEqual(len(groups), 2)
        home = next(group for group in groups if "cron" in group)
        self.assertLessEqual(set(EMBEDDED), set(home))
        self.assertFalse(set(WASM_DEMOS) & set(home))

    def test_the_wasm_demos_stay_together(self):
        for shards in (2, 3, 20):
            groups = shard_examples(EMBEDDED, PACKAGED, shards)
            self.assertEqual(sum(bool(set(WASM_DEMOS) & set(group)) for group in groups), 1, shards)

    def test_the_result_does_not_depend_on_the_order_of_the_input(self):
        self.assertEqual(shard_examples(EMBEDDED, PACKAGED, 2), shard_examples(EMBEDDED[::-1], PACKAGED[::-1], 2))

    def test_no_empty_shard(self):
        self.assertEqual(shard_examples([], ["a"], 5), [["a"]])


if __name__ == "__main__":
    unittest.main()
