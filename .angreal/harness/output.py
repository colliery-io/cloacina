"""The headings that the lanes print, and their progress log."""

from __future__ import annotations

import sys


def flush_each_line() -> None:
    """Write each line of the progress log at once. Under angreal, stdout is a
    pipe in CI, and the buffer is lost when the task fails."""
    reconfigure = getattr(sys.stdout, "reconfigure", None)
    if reconfigure is not None:
        reconfigure(line_buffering=True)


def print_section_header(title: str) -> None:
    """Print the heading of a part of a lane."""
    print(f"\n{'=' * 50}\n{title}\n{'=' * 50}")


def print_final_success(message: str) -> None:
    """Print the last line of a lane that passed."""
    print_section_header(message)
