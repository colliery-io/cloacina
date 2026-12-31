"""The marker files that the tasks of the fleet fixtures write.

A task appends one line for each event, with one write call, so the lines of
two agents do not mix.
"""

from __future__ import annotations

from pathlib import Path


def marker_records(marker: Path, **fields: type) -> list[dict]:
    """The lines of a marker file as records, or none when there is no file.

    `fields` gives the name and the type of each field of a line, in order.
    A line that does not have these fields is an error that shows the line.
    """
    if not marker.exists():
        return []
    records = []
    for number, line in enumerate(marker.read_text().splitlines(), start=1):
        parts = line.split()
        try:
            if len(parts) != len(fields):
                raise ValueError(f"{len(parts)} fields")
            records.append({name: kind(part) for (name, kind), part in zip(fields.items(), parts)})
        except ValueError as exc:
            raise AssertionError(
                f"line {number} of {marker.name} is not `{' '.join(fields)}`: {line!r} ({exc})"
            ) from exc
    return records
