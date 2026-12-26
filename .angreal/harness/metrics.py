"""Read the Prometheus text of `/metrics`."""

from __future__ import annotations

from .api import get_text


def scrape(url: str) -> str:
    """The text of `/metrics`, or an empty text when the server does not answer."""
    try:
        return get_text(url)
    except Exception:
        return ""


def _values(text: str, name: str, contains: str) -> list[float]:
    values = []
    for line in text.splitlines():
        if line.startswith((f"{name} ", f"{name}{{")) and contains in line:
            try:
                values.append(float(line.rsplit(None, 1)[-1]))
            except ValueError:
                continue
    return values


def metric(text: str, name: str) -> float:
    """The value of the first series of `name`, or 0."""
    return next(iter(_values(text, name, "")), 0.0)


def metric_sum(text: str, name: str, contains: str = "") -> float:
    """The sum of the series of `name` whose line has the text `contains`."""
    return sum(_values(text, name, contains))
