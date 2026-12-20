"""Demo Python computation graph (COLLIERY-I-0116 / CLOACINA-T-0664).

A reactor + passthrough accumulator + a small market-maker computation graph,
defined with the cloaca decorators. The reconciler imports this module at load
time; the decorators register the reactor/accumulator/graph. Content mirrors the
proven soak-server Python CG (.angreal/test/soak/server.py).
"""
import cloaca


# CLOACINA-T-0770: declare py_alpha's boundary shape → typed inject/fire form
# (Python parity of deriving schemars::JsonSchema on a Rust boundary type).
@cloaca.boundary_schema(bid=float, ask=float)
@cloaca.passthrough_accumulator
def py_alpha(event):
    """what: the latest bid and ask.

    why: the decision node trades only on a narrow spread.
    """
    return event


@cloaca.reactor(name="demo_py_graph_rx", accumulators=["py_alpha"], mode="when_any")
class _DemoReactor:
    """Fires the graph on each quote."""


with cloaca.ComputationGraphBuilder(
    "demo_py_graph",
    reactor=_DemoReactor,
    graph={
        "decision": {
            "inputs": ["py_alpha"],
            "routes": {
                "Trade": "signal_handler",
                "NoAction": "audit_logger",
            },
        },
        "signal_handler": {},
        "audit_logger": {},
    },
) as builder:

    @cloaca.node
    def decision(py_alpha):
        if py_alpha is None:
            return ("NoAction", {"reason": "no data"})
        bid = py_alpha.get("bid", 0.0)
        ask = py_alpha.get("ask", 0.0)
        spread = ask - bid
        if spread < 1.0:
            mid = (bid + ask) / 2.0
            return ("Trade", {"direction": "BUY", "price": mid})
        return ("NoAction", {"reason": f"spread too wide: {spread:.2f}"})

    @cloaca.node
    def signal_handler(signal):
        return {
            "executed": True,
            "direction": signal.get("direction", "?"),
            "price": signal.get("price", 0.0),
        }

    @cloaca.node
    def audit_logger(reason):
        return {"logged": True, "reason": reason.get("reason", "unknown")}
