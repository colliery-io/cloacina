"""The shared library of the developer harness.

The lanes (`test/`, `demos/`) and the command packages import it. It imports
no lane, registers no command, and does not import `angreal` when it loads, so
its unit tests run with any Python.
"""
