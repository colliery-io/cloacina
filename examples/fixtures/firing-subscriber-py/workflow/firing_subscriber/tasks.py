"""A workflow that starts on the firings of the graph runner lane's reactors
(CLOACINA-T-1727).

Each subscription reads a field of the payload in its `when`. A source that is
not JSON fails the condition, and then no run starts.
"""
from __future__ import annotations

import cloaca


@cloaca.task(id="record_firing", dependencies=[])
def record_firing(context):
    """Keep the name of the reactor that started the run."""
    context.set("started_by", context.get("reactor_name"))
    return context


cloaca.workflow(triggers=[
    # Rust and Python sources that take injected events.
    cloaca.reactor("market_maker_reactor", when="payload.maker_pricing.mid_price > 100.0"),
    cloaca.reactor("demo_py_graph_rx", when="payload.py_alpha.ask > 100.0"),
    # Python and Rust polling accumulators.
    cloaca.reactor("tenant_code_polling_rx", when="payload.tc_poll.polled"),
    cloaca.reactor("tenant_code_polling_rs_rx", when="payload.tc_rate.source == 'tc_rate'"),
    # A stream accumulator on a provider member.
    cloaca.reactor("tenant_code_stream_rx", when="payload.tc_ticks.tick >= 1"),
    # Reactors of packages with no graph, in Python and Rust.
    cloaca.reactor("reactor_only_py_rx", when="payload.ro_quote.price > 100"),
    cloaca.reactor("shared_rx", when="payload.beta.price > 100"),
])
