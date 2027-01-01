"""Parallel branches that change, remove and drop context keys (CLOACINA-T-1723).

`last` fails when its input is wrong, so a run that completes is the proof.
"""

import cloaca


@cloaca.task(dependencies=[], retry_attempts=0)
def split(context):
    context.set("status", "new")
    context.set("draft", True)
    context.set("rate", 0.1)
    return context


@cloaca.task(dependencies=["split"], retry_attempts=0)
def change(context):
    context.set("status", "done")
    del context["draft"]
    return context


@cloaca.task(dependencies=["change"], retry_attempts=0)
def after_change(context):
    """The change is one task before the dependency of `last`."""
    return context


@cloaca.task(dependencies=["split"], retry_attempts=0)
def keep(context):
    return context


@cloaca.task(dependencies=["split"], retry_attempts=0)
def fresh(context):
    """Returns a new context with only its own key. That removes no key."""
    return cloaca.Context({"fresh": 1})


@cloaca.task(dependencies=["after_change", "fresh", "keep"], retry_attempts=0)
def last(context):
    got = {key: context.get(key) for key in ("status", "draft", "rate", "fresh")}
    expected = {"status": "done", "draft": None, "rate": 0.1, "fresh": 1}
    if got != expected or "draft" in context:
        raise ValueError(f"got {got}, expected {expected}")
    return context
