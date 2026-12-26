"""Build times: the report of `cargo --timings`, and the jobs and the log of a
CI run, as tables.

Standard library only. It reads texts and returns rows; the commands are in
`build_times/`.
"""

from __future__ import annotations

import json
import re
from datetime import datetime

_UNIT_DATA = re.compile(r"^const UNIT_DATA = (\[.*?^\]);", re.MULTILINE | re.DOTALL)
_ANSI = re.compile(r"\x1b\[[0-9;]*m")
_LOG_TIME = re.compile(r"^\ufeff?(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)\.\d+Z ")
# `Checking` is a compile without machine code: clippy, and `cargo check`.
_COMPILE = re.compile(r"\b(Compiling|Checking) cloacina v\d")


def units(report: str) -> list[dict]:
    """The units of an HTML report of `cargo --timings`."""
    data = _UNIT_DATA.search(report)
    if not data:
        raise ValueError("the report has no UNIT_DATA: did the format of `cargo --timings` change?")
    return json.loads(data.group(1))


def unit_name(unit: dict) -> str:
    """The crate, and the target when it is not the library."""
    return f"{unit['name']}{unit['target'].rstrip()}"


def unit_rows(found: list[dict], crates: set[str], top: int) -> list[tuple[str, float, str]]:
    """Name, seconds and features: each unit of `crates`, slowest first, at
    most `top` of them."""
    rows = [
        (unit_name(unit), unit["duration"], ", ".join(unit["features"]))
        for unit in found
        if unit["name"] in crates
    ]
    return sorted(rows, key=lambda row: -row[1])[:top]


def crate_rows(found: list[dict], crates: set[str]) -> list[tuple[str, int, float]]:
    """Name, count of units and the sum of their seconds, for each crate of
    `crates`, slowest first. The other crates are one row."""
    totals: dict[str, tuple[int, float]] = {}
    for unit in found:
        name = unit["name"] if unit["name"] in crates else "third-party crates"
        count, seconds = totals.get(name, (0, 0.0))
        totals[name] = (count + 1, seconds + unit["duration"])
    return sorted(((name, *total) for name, total in totals.items()), key=lambda row: -row[2])


def end_of_build(found: list[dict]) -> float:
    """Seconds from the start of cargo to the end of its last unit."""
    return max((unit["start"] + unit["duration"] for unit in found), default=0.0)


def _time(text: str) -> datetime:
    return datetime.strptime(text[:19], "%Y-%m-%dT%H:%M:%S")


def minutes(item: dict) -> float:
    """The minutes of a job or a step of the GitHub API."""
    if not item.get("started_at") or not item.get("completed_at"):
        return 0.0
    return (_time(item["completed_at"]) - _time(item["started_at"])).total_seconds() / 60


def jobs_that_ran(jobs: list[dict]) -> list[dict]:
    """The jobs that a runner did, slowest first."""
    return sorted((job for job in jobs if job["conclusion"] != "skipped" and job["steps"]), key=lambda job: -minutes(job))


def wall_clock(jobs: list[dict]) -> float:
    """Minutes from the first job in the queue to the end of the last job."""
    start = min(_time(job["created_at"]) for job in jobs)
    return (max(_time(job["completed_at"]) for job in jobs) - start).total_seconds() / 60


def queued(job: dict) -> float:
    """Minutes that the job waited for a runner."""
    return max((_time(job["started_at"]) - _time(job["created_at"])).total_seconds() / 60, 0.0)


def compiles(job: dict, log: str) -> list[tuple[str, str]]:
    """The step and the kind (Compiling or Checking) of each compile of the
    crate `cloacina` in the log of the job.

    A library and its unit tests are one line of cargo, and so one row here.
    A compile inside a pod, or by a command that hides the output of cargo, is
    not in the log.
    """
    steps = [step for step in job["steps"] if step.get("started_at") and step["conclusion"] != "skipped"]
    rows = []
    for line in log.splitlines():
        at = _LOG_TIME.match(line)
        kind = _COMPILE.search(_ANSI.sub("", line))
        if not at or not kind:
            continue
        before = [step["name"] for step in steps if _time(step["started_at"]) <= _time(at.group(1))]
        rows.append((before[-1] if before else "?", kind.group(1)))
    return rows


def table(head: tuple[str, ...], rows: list[tuple]) -> str:
    """A markdown table. A float has one decimal."""
    lines = [head, tuple("---" for _ in head)]
    lines += [tuple(f"{cell:.1f}" if isinstance(cell, float) else str(cell) for cell in row) for row in rows]
    return "\n".join(f"| {' | '.join(line)} |" for line in lines)
