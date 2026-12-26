"""Unit tests of `harness.k3s`."""

import json
import unittest
from pathlib import Path
from unittest import mock

from harness import k3s


class Values(unittest.TestCase):
    def test_the_server_runs_no_agent_by_itself(self):
        values = k3s.server_values("t1", "registry:5000/agent:t1", "my-secret")
        for line in (
            "  tag: t1\n", "  name: my-secret\n", "  actuator: kubernetes\n",
            "  agentImage: registry:5000/agent:t1\n",
            '{name: CLOACINA_AUTOSCALE, value: "false"}', '{name: CLOACINA_INITIAL_AGENTS, value: "0"}',
        ):
            self.assertIn(line, values)


class KubectlJson(unittest.TestCase):
    def ask(self, code, out):
        with mock.patch.object(k3s, "run", return_value=mock.Mock(returncode=code, stdout=out)) as run:
            answer = k3s.kubectl_json(["get", "ns"], Path("/k"))
        self.assertEqual(run.call_args[0][0], ["kubectl", "get", "ns", "-o", "json"])
        self.assertEqual(run.call_args[1]["env"]["KUBECONFIG"], "/k")
        return answer

    def test_json(self):
        self.assertEqual(self.ask(0, json.dumps({"items": []})), {"items": []})

    def test_a_failed_call_or_other_text_is_none(self):
        self.assertIsNone(self.ask(1, ""))
        self.assertIsNone(self.ask(0, "warning"))
