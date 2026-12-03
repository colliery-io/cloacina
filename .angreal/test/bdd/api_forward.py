"""The harness's way to the server API while the servers roll (CLOACINA-T-1046).

`kubectl port-forward` follows one pod, also when it forwards a Service. A
rolling upgrade replaces each server pod, and the forward then answers no
more. `PodForward` forwards to one ready server pod that it picks, watches
that pod, and starts a new forward to another ready pod when the pod goes
(deleted, not ready) or the forward ends. `call` retries an API call that
failed on the connection for a bounded time, and asks for a new forward
before each retry.

Only a failure of the connection is retried. An HTTP answer, also a 5xx, is
the server's answer and goes back to the step as it is. A call that is not
idempotent (a POST) is retried only when the connection was refused, so the
request never left the host: a run is never started twice.

The rules here run with no cluster: the self-test drives them with fakes.
"""

from __future__ import annotations

import http.client
import subprocess
import threading
import time
import urllib.error

# Methods that may be sent again after the connection dropped mid-call.
IDEMPOTENT = frozenset({"GET", "HEAD", "PUT", "DELETE", "OPTIONS"})
# How long an API call is retried while the forward finds a new pod.
RETRY_SECONDS = 180
CHECK_EVERY_SECONDS = 2


def is_connection_error(exc):
    """True when `exc` says the connection failed, not that the server
    answered. An HTTP error status is an answer."""
    if isinstance(exc, urllib.error.HTTPError):
        return False
    if isinstance(exc, urllib.error.URLError):
        return True
    return isinstance(exc, (ConnectionError, TimeoutError, http.client.HTTPException))


def nothing_sent(exc):
    """True when the request did not leave the host: the local port refused
    the connection (the forward was being started again)."""
    reason = exc.reason if isinstance(exc, urllib.error.URLError) else exc
    return isinstance(reason, ConnectionRefusedError)


def call(fn, *, method, budget_s=RETRY_SECONDS, on_retry=None, clock=None, sleep=None):
    """Run `fn()`; on a connection error, call `on_retry(exc)` and run it
    again until `budget_s` has passed. The last error is raised when the
    budget is spent, and at once for any other error or for a request that
    is not idempotent and may have reached the server."""
    clock = clock or time.time
    sleep = sleep or time.sleep
    deadline = clock() + budget_s
    attempt = 0
    while True:
        try:
            return fn()
        except Exception as exc:  # noqa: BLE001 - sorted below, the rest re-raised
            if not is_connection_error(exc):
                raise
            if method.upper() not in IDEMPOTENT and not nothing_sent(exc):
                raise
            if clock() >= deadline:
                raise
            attempt += 1
            if on_retry is not None:
                on_retry(exc)
            sleep(min(2 * attempt, 10))


class PodForward:
    """A port-forward to one ready server pod, replaced when that pod goes.

    `ready_pods()` gives the names of the ready server pods that are not
    being deleted; `spawn(pod)` starts the forward to a pod and gives a
    process (`poll`, `terminate`, `wait`, `kill`). Both are given by the
    caller, so the self-test runs this with fakes.
    """

    def __init__(self, ready_pods, spawn, *, check_every=CHECK_EVERY_SECONDS, watch=True):
        self.ready_pods = ready_pods
        self.spawn = spawn
        self.check_every = check_every
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.pod = None
        self.proc = None
        # (epoch, pod before, pod after, why) of each new forward.
        self.history = []
        self.thread = None
        if watch:
            self.thread = threading.Thread(target=self._watch, daemon=True)
            self.thread.start()

    def _watch(self):
        while not self.stop.is_set():
            try:
                self.check()
            except Exception:  # noqa: BLE001 - kubectl may fail mid-roll; try again
                pass
            self.stop.wait(self.check_every)

    def check(self):
        """Start a new forward when there is none, it ended, or its pod is
        no longer ready. Returns the pod forwarded to."""
        with self.lock:
            if self.proc is None or self.proc.poll() is not None:
                return self._replace("the forward ended" if self.proc else "first forward")
            if self.pod not in self.ready_pods():
                return self._replace(f"pod {self.pod} is not ready or is being deleted")
            return self.pod

    def restart(self, why="a call failed on the connection"):
        """A new forward now, to another ready pod when there is one."""
        with self.lock:
            return self._replace(why, avoid=self.pod)

    def _replace(self, why, avoid=None):
        before = self.pod
        self._end()
        pods = list(self.ready_pods())
        others = [p for p in pods if p != avoid]
        pick = (others or pods or [None])[0]
        self.pod = pick
        self.proc = self.spawn(pick) if pick else None
        self.history.append((time.time(), before, pick, why))
        return pick

    def _end(self):
        proc, self.proc = self.proc, None
        if proc is None or proc.poll() is not None:
            return
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()

    def close(self):
        self.stop.set()
        with self.lock:
            self._end()


def kubectl_spawn(env, namespace, local_port, remote_port=8080):
    """`spawn` for `PodForward`: `kubectl port-forward pod/<pod>`."""
    def spawn(pod):
        return subprocess.Popen(["kubectl", "port-forward", f"pod/{pod}",
                                 f"{local_port}:{remote_port}", "-n", namespace],
                                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return spawn
