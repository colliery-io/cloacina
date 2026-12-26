"""Unit tests of `harness.processes`."""

import contextlib
import io
import signal
import socket
import sys
import tempfile
import unittest
from pathlib import Path

from harness import processes


class Processes(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.log = Path(folder.name) / "p.log"

    def test_the_log_has_both_outputs(self):
        proc = processes.spawn(
            [sys.executable, "-c", "import sys; print('out'); print('\\x1b[31merr\\x1b[0m', file=sys.stderr)"], self.log
        )
        proc.wait(timeout=30)
        self.assertEqual(sorted(processes.log_text(self.log).split()), ["err", "out"])

    def test_a_process_that_ignores_the_signal_is_killed(self):
        proc = processes.spawn(
            [sys.executable, "-u", "-c",
             "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('up'); time.sleep(60)"],
            self.log,
        )
        while "up" not in self.log.read_text():
            self.assertIsNone(proc.poll())
        processes.stop_process(proc, timeout_s=0.2)
        self.assertEqual(proc.returncode, -signal.SIGKILL)

    def test_nothing_to_stop(self):
        processes.stop_process(None)
        proc = processes.spawn([sys.executable, "-c", ""], self.log)
        proc.wait(timeout=30)
        processes.stop_process(proc)

    def test_a_port_in_use_stops_the_lane(self):
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            port = listener.getsockname()[1]
            with self.assertRaisesRegex(RuntimeError, f"port {port} is already in use"):
                processes.require_free_ports(port)
        processes.require_free_ports(port)

    def test_a_missing_tool_is_exit_code_2(self):
        with self.assertRaises(SystemExit) as stop, contextlib.redirect_stderr(io.StringIO()):
            processes.require_tool("no-such-tool-here", "install it")
        self.assertEqual(stop.exception.code, 2)

    def test_the_end_of_a_log(self):
        self.log.write_text("\n".join(str(n) for n in range(100)))
        with contextlib.redirect_stdout(io.StringIO()) as shown:
            processes.print_log_tails(self.log, self.log.parent / "none.log", lines=2)
        self.assertEqual(shown.getvalue().split("----")[2].split(), ["98", "99"])
