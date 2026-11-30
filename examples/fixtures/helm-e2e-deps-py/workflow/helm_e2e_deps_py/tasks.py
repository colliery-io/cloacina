"""Helm e2e fixture (CLOACINA-T-1250).

One task that imports python-dateutil and tzdata, the dependencies the
compiler installed from requirements.lock. The task fails if either is
missing.
"""
from __future__ import annotations

import cloaca


@cloaca.task(dependencies=[])
def use_dependencies(context):
    import tzdata
    from dateutil import parser

    parsed = parser.isoparse("2026-01-02T03:04:05+00:00")
    context.set("helm_e2e_parsed_year", parsed.year)
    context.set("helm_e2e_tzdata", tzdata.IANA_VERSION)
    return context
