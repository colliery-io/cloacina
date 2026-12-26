"""The one root task file: it imports each package, and so registers its commands.

angreal loads each `task_*.py` at the root of `.angreal/` into one namespace. A
top-level name of one file would replace the same name of a second file, so
the commands are in packages, and this file has imports only.
"""

import aws_emulator  # noqa: F401
import build_times  # noqa: F401
import check  # noqa: F401
import ci  # noqa: F401
import demos  # noqa: F401
import helm  # noqa: F401
import lint  # noqa: F401
import performance  # noqa: F401
import purge  # noqa: F401
import release  # noqa: F401
import services  # noqa: F401
import test  # noqa: F401
import ui  # noqa: F401

import docs  # noqa: F401
import providers  # noqa: F401
