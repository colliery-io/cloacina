"""The examples of CI, divided over a number of runners."""

from __future__ import annotations

# Minutes on a CI runner (2026-12-27), only to balance the shards. A wrong
# number makes a shard slower; it does not change what runs.
WASM_DEMOS = ("fs-grant-demo", "provider-guide")
WASM_DEMOS_COST = 10.0  # the first one compiles cloacina with wasmtime, for both
EMBEDDED_COST = 3.5  # the first `cargo run` example compiles cloacina, for all
EMBEDDED_EACH = 0.2
PACKAGED_EACH = 0.4  # through the server, in the shared folder of the compiler


def shard_examples(embedded: list[str], packaged: list[str], shards: int) -> list[list[str]]:
    """Deal the examples into at most `shards` groups of about the same time.

    The embedded examples stay in one group: they compile the same cloacina,
    and in two groups they would compile it two times (CLOACINA-T-1675). The
    WASM demos stay in one group for the same reason.
    """
    units = [(PACKAGED_EACH, [name]) for name in sorted(packaged) if name not in WASM_DEMOS]
    if embedded:
        units.append((EMBEDDED_COST + EMBEDDED_EACH * len(embedded), sorted(embedded)))
    wasm = [name for name in WASM_DEMOS if name in packaged]
    if wasm:
        units.append((WASM_DEMOS_COST, wasm))
    groups: list[list[str]] = [[] for _ in range(max(1, shards))]
    minutes = [0.0] * len(groups)
    for cost, names in sorted(units, key=lambda unit: -unit[0]):
        lightest = minutes.index(min(minutes))
        groups[lightest] += names
        minutes[lightest] += cost
    return [group for group in groups if group]
