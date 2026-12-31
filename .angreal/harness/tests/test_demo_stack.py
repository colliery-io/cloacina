"""Unit tests of `harness.demo_stack`."""

import subprocess
import unittest
from unittest import mock

from harness import demo_stack


class ManagedAgents(unittest.TestCase):
    """The agent containers of the demo stack (CLOACINA-T-1769): a different
    server on the daemon gives its containers the same label."""

    CONTAINERS = {"own": "cloacina-demo-fleet-net", "other": "other-net"}

    def docker(self, command, **_):
        self.commands.append(command)
        filters = [command[i + 1] for i, word in enumerate(command) if word == "--filter"]
        networks = [f.removeprefix("network=") for f in filters if f.startswith("network=")]
        found = [name for name, network in self.CONTAINERS.items()
                 if not networks or network in networks]
        return subprocess.CompletedProcess(command, 0, stdout="\n".join(found), stderr="")

    def setUp(self):
        self.commands = []
        run = mock.patch.object(demo_stack.subprocess, "run", side_effect=self.docker)
        run.start()
        self.addCleanup(run.stop)

    def test_the_network_is_the_one_of_the_compose_file(self):
        self.assertIn(f"name: {self.CONTAINERS['own']}\n", demo_stack.FLEET_OVERRIDE.read_text())

    def test_only_the_containers_of_the_stack_are_removed(self):
        self.assertEqual(demo_stack.remove_managed_agents(), 1)
        self.assertEqual(self.commands[-1], ["docker", "rm", "-f", "own"])
