"""A long lane as a list of named steps with one set up and one tear down.

    @contextmanager
    def _stack():
        server = start_server(...)
        try:
            yield Lane(server)
        finally:
            stop_process(server)

    def upload(lane): ...
    def run_it(lane): ...

    run_steps(_stack(), [upload, run_it])

The lane stops at the first step that fails, and the last line it prints names
that step. The tear down runs after a failed step too.
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from contextlib import AbstractContextManager
from typing import TypeVar

from harness.output import print_section_header

Lane = TypeVar("Lane")


def step_name(step: Callable) -> str:
    """The name of a step: the name of its function, in words."""
    return step.__name__.strip("_").replace("_", " ")


def run_steps(set_up: AbstractContextManager[Lane], steps: Sequence[Callable[[Lane], None]]) -> None:
    """Run each step of `steps`, in order, with the value that `set_up` gives.

    An error of a step goes to the exit of `set_up`, which is the tear down, and
    then to the caller. A set up that swallows the error does not hide it.
    """
    where = "the set up"
    failed: BaseException | None = None
    try:
        with set_up as lane:
            for number, step in enumerate(steps, 1):
                where = f"step {number} of {len(steps)}, '{step_name(step)}'"
                print_section_header(f"Step {number} of {len(steps)}: {step_name(step)}")
                try:
                    step(lane)
                except BaseException as error:
                    failed = error
                    raise
            where = "the tear down"
        if failed is not None:
            raise failed
    except BaseException as error:
        print(f"\nFAILED in {where}: {type(error).__name__}", flush=True)
        raise
