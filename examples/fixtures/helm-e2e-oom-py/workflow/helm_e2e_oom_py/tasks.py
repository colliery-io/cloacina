"""Helm e2e fixture (CLOACINA-T-1127): a pod at its memory limit.

`work` prints one line with its host (the agent's pod). With `grow` true in
the context it then fills 1 GiB in one step. Its pod has 512Mi, so the pod
reaches its limit in well under the 250 ms between two memory reads of the
agent, and the kernel acts first: it kills the worker, which has the highest
OOM score. With `grow` false the task completes.
"""
from __future__ import annotations

import socket

import cloaca


@cloaca.task(dependencies=[], retry_attempts=0, timeout_seconds=300,
             pool="oom", cpu="50m", memory="384Mi")
def work(context):
    grow = bool(context.get("grow", False))
    print(f"helm-e2e-oom host={socket.gethostname()} grow={grow}", flush=True)
    if grow:
        block = bytearray(b"\x01") * (1 << 30)
        print(f"helm-e2e-oom not killed after {len(block)} bytes", flush=True)
    context.set("helm_e2e_oom_done", True)
    return context
