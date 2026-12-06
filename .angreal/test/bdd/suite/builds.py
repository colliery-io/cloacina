"""What a step says about a build that failed (CLOACINA-T-1394).

The compiler keeps the output of the failed command in `build_error`. The
cause is in its last lines. A message that cuts the text by characters starts
in the middle of a line, and a reader who sees only the first line of the
message sees a fragment. So the message starts with the line that names the
error, and then gives the last whole lines.
"""

from __future__ import annotations

# The last lines of a build error that a message shows.
TAIL_LINES = 40
# No line of the message is longer than this: the start of a long line stays.
LINE_LIMIT = 400
# cargo's closing lines: they say that there was an error, not which one.
_CLOSING = ("error: could not compile", "error: aborting due to", "error: build failed")


def _is_error(line):
    return line.startswith("error") and not line.startswith(_CLOSING)


def error_text(build_error, lines=TAIL_LINES):
    """The text of a `build_error` for a failure message: first the last line
    that names an error, then the last `lines` whole lines of the text."""
    if build_error is None or not str(build_error).strip():
        return "the build record has no build_error"
    kept = [line.rstrip()[:LINE_LIMIT] for line in str(build_error).splitlines() if line.strip()]
    stripped = [line.lstrip() for line in kept]
    named = [line for line in stripped if _is_error(line)]
    summary = named[-1] if named else stripped[-1]
    tail = kept[-lines:]
    if len(tail) == 1 and tail[0].lstrip() == summary:
        return summary
    left_out = len(kept) - len(tail)
    head = f"{summary}\nthe last {len(tail)} lines of the build error"
    if left_out:
        head += f" ({left_out} more lines before them are in the build record)"
    return head + ":\n" + "\n".join(tail)
