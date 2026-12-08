"""
Market maker computation graph — packaged Python example.

This module defines a computation graph using the cloaca decorator pattern.
When imported by the reconciler, the decorators fire and register the graph
in the global Python executor registry.
"""

import cloaca


# Define accumulators. `@cloaca.boundary_schema(...)` declares the accumulator's
# typed boundary (the Python parity of deriving `schemars::JsonSchema` on a Rust
# boundary type): the compiler parses it into a typed input slot, so the server
# validates injected/fired events against it — a non-conforming event is
# rejected before it reaches the graph (CLOACINA-T-0759 / CLOACINA-T-0770).
@cloaca.boundary_schema(best_bid=float, best_ask=float)
@cloaca.passthrough_accumulator
def orderbook(event):
    """Pass through order book events."""
    return event


@cloaca.passthrough_accumulator
def pricing(event):
    """Pass through pricing events."""
    return event


# Declare the reactor that triggers the graph (COLLIERY-I-0100 split).
@cloaca.reactor(
    name="market_maker",
    accumulators=["orderbook", "pricing"],
    mode="when_any",
)
class MarketMakerReactor:
    pass


# Define the computation graph. Named distinctly from the Rust `packaged-graph`
# example's `market_maker` graph so both parallel examples can be deployed in
# the same tenant without a graph-name collision (COLLIERY-I-0123 / WS-11).
with cloaca.ComputationGraphBuilder(
    "market_maker_py",
    reactor=MarketMakerReactor,
    graph={
        "decision": {
            "inputs": ["orderbook", "pricing"],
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
    def decision(orderbook, pricing):
        """Decision engine: evaluate market data."""
        if orderbook is None:
            return ("NoAction", {"reason": "no order book data"})

        bid = orderbook.get("best_bid", 0)
        ask = orderbook.get("best_ask", 0)
        spread = ask - bid
        mid = (ask + bid) / 2.0
        pricing_mid = pricing.get("mid_price", mid) if pricing else mid

        price_diff = abs(mid - pricing_mid)

        if spread < 0.20 and price_diff < 0.50:
            direction = "BUY" if pricing_mid > mid else "SELL"
            return ("Trade", {
                "direction": direction,
                "price": mid,
                "confidence": 1.0 - (price_diff / mid) if mid > 0 else 0,
            })
        else:
            reason = f"spread too wide: {spread:.2f}" if spread >= 0.20 else f"price divergence: {price_diff:.2f}"
            return ("NoAction", {"reason": reason})

    @cloaca.node
    def signal_handler(signal):
        """Execute the trade."""
        return {
            "executed": True,
            "message": f"{signal['direction']} @ {signal['price']:.2f} (confidence: {signal['confidence']:.4f})",
        }

    @cloaca.node
    def audit_logger(reason):
        """Log why no action was taken."""
        return {
            "logged": True,
            "reason": reason["reason"],
        }
