"""A reactor with no graph (CLOACINA-T-1736).

The import fails on an agent whose environment has
`CLOACINA_VAR_REACTOR_ONLY_PY_BROKEN`:
the lane checks what the API then shows.
"""
import os

import cloaca

if os.environ.get("CLOACINA_VAR_REACTOR_ONLY_PY_BROKEN"):
    raise RuntimeError("REACTOR_ONLY_PY_BROKEN is set")


@cloaca.passthrough_accumulator
def ro_quote(event):
    """The latest quote."""
    return event


@cloaca.reactor(name="reactor_only_py_rx", accumulators=["ro_quote"], mode="when_any")
class _QuoteReactor:
    """Fires on each quote."""
