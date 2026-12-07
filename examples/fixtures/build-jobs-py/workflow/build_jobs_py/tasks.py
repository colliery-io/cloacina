"""Build Jobs e2e fixture (CLOACINA-T-1412): one task. The lane only builds it."""
from __future__ import annotations

import cloaca


@cloaca.task(dependencies=[])
def only(context):
    context.set("build_jobs_py_ran", True)
    return context
