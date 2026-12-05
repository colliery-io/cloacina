"""A graph fed by a Python stream accumulator (CLOACINA-T-1382).

The source of `tc_ticks` is the member `ticks` of the native provider
`native-reactive-provider-fixture`, which the package bundles. The manifest
gives the member its config. On a server without single trust the source runs
in the worker of the reactor, on an agent of the tenant (CLOACINA-A-0024).
"""
from __future__ import annotations

import cloaca


@cloaca.stream_accumulator(
    type="fixture",
    topic="ticks",
    provider="native-reactive-provider-fixture",
    constructor="ticks",
)
def tc_ticks(event):
    return event


@cloaca.reactor(name="tenant_code_stream_rx", accumulators=["tc_ticks"], mode="when_any")
class _Reactor:
    pass


with cloaca.ComputationGraphBuilder(
    "tenant_code_stream",
    reactor=_Reactor,
    graph={"consume": {"inputs": ["tc_ticks"]}},
) as builder:

    @cloaca.node
    def consume(tc_ticks):
        return {"tick": (tc_ticks or {}).get("tick")}
