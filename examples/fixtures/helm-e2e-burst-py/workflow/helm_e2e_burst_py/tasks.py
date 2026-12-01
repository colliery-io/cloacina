"""Helm e2e fixture (CLOACINA-T-1147): pool autoscaling.

`first` runs alone on the pool `burst` at zero agents: the pool starts one.
Then the ten `burst_N` tasks wait for room: three fit on an agent of 1Gi, so
the pool goes to its max of 3. Each task holds for `hold_seconds` and prints
one line with its host (the agent's pod) and its start and end times, which
the lane reads to check that no agent with work in flight was removed.
"""
from __future__ import annotations

import socket
import time

import cloaca

POOL = "burst"
CPU = "50m"
MEMORY = "256Mi"


def hold(context, name, kind, default_seconds):
    seconds = context.get(f"{kind}_seconds", None)
    seconds = float(default_seconds if seconds is None else seconds)
    started = time.time()
    while time.time() - started < seconds:
        time.sleep(min(1.0, max(0.0, seconds - (time.time() - started))))
    ended = time.time()
    print(f"helm-e2e-burst task={name} host={socket.gethostname()} "
          f"start={started:.3f} end={ended:.3f}", flush=True)
    context.set(f"helm_e2e_burst_{name}", True)
    return context


@cloaca.task(dependencies=[], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def first(context):
    return hold(context, "first", "first", 5)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_0(context):
    return hold(context, "burst_0", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_1(context):
    return hold(context, "burst_1", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_2(context):
    return hold(context, "burst_2", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_3(context):
    return hold(context, "burst_3", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_4(context):
    return hold(context, "burst_4", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_5(context):
    return hold(context, "burst_5", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_6(context):
    return hold(context, "burst_6", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_7(context):
    return hold(context, "burst_7", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_8(context):
    return hold(context, "burst_8", "burst", 20)


@cloaca.task(dependencies=["first"], retry_attempts=0, timeout_seconds=600,
             pool=POOL, cpu=CPU, memory=MEMORY)
def burst_9(context):
    return hold(context, "burst_9", "burst", 20)
