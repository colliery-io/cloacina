"""Tests of `harness.structure`: the tree passes, and each rule refuses a bad example."""

import tempfile
import unittest
from pathlib import Path

from harness import structure

ANGREAL_DIR = Path(__file__).resolve().parents[2]
LANE = 'import angreal\n\n@angreal.command(name="{0}")\ndef {0}():\n    pass\n'


class Structure(unittest.TestCase):
    def problems(self, **files):
        """The problems of a tree with `files`: `a__b` is `a/b.py`."""
        with tempfile.TemporaryDirectory() as folder:
            for name, text in files.items():
                path = Path(folder, *name.split("__")).with_suffix(".py")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            return structure.problems(Path(folder))

    def refused(self, part, **files):
        found = self.problems(**files)
        self.assertEqual(len(found), 1, found)
        self.assertIn(part, found[0])

    def test_the_tree_of_this_checkout_passes(self):
        self.assertEqual(structure.problems(ANGREAL_DIR), [])
        # The rules read something: the checkout has lanes.
        self.assertGreater(sum(m.is_lane() for m in structure.modules(ANGREAL_DIR)), 30)

    def test_a_lane_that_imports_a_lane_is_refused(self):
        lane = LANE.format("cli")
        for text in (
            "from .cli import helper\n",
            "from . import cli\n",
            "from test.e2e.cli import helper\n",
            "import test.e2e.cli\n",
            "def late():\n    from ..e2e import cli\n",
        ):
            with self.subTest(text):
                self.refused("imports the lane `test.e2e.cli`", test__e2e__cli=lane, test__e2e__ws=text + LANE.format("ws"))

    def test_a_helper_module_that_imports_a_lane_is_refused(self):
        self.refused("imports the lane", test__e2e__cli=LANE.format("cli"), test__e2e__helpers="from .cli import x\n")

    def test_the_library_and_the_aggregators_may_be_imported_and_import(self):
        self.assertEqual(
            self.problems(
                test__unit=LANE.format("unit") + "from harness.waits import wait_for\n",
                test__all="from .unit import unit\n",
                ci__fast="from test.unit import unit\n",
                harness__waits="",
            ),
            [],
        )

    def test_a_step_file_that_imports_a_step_file_is_refused(self):
        self.refused("imports the step file", test__bdd__a_steps="from .b_steps import wait\n", test__bdd__b_steps="")

    def test_a_removal_of_the_dev_volume_is_refused(self):
        for text in (
            "def clean():\n    remove_dev_services()\n",
            'def clean():\n    dev_compose("down", "-v")\n',
            'def clean(volumes):\n    args = ["down"]\n    dev_compose(*args)\n',
            'def clean():\n    run(["docker", "compose", "-f", ".angreal/docker-compose.yaml", "down", "--volumes"])\n',
            'def clean():\n    run("docker compose -f .angreal/docker-compose.yaml down -v", shell=True)\n',
            'def clean():\n    run(["docker", "volume", "rm", "cloacina_postgres_data"])\n',
        ):
            with self.subTest(text):
                self.refused("dev", test__integration=text)

    def test_services_purge_and_a_project_of_the_lane_may_remove_volumes(self):
        removes = "def clean():\n    remove_dev_services()\n"
        self.assertEqual(
            self.problems(
                services__dev=removes,
                purge__disk=removes,
                test__e2e__k8s='def end():\n    k3s_compose(["down", "-v"], project)\n',
                test__e2e__ui='def start():\n    dev_compose("up", "-d", "dex")\n',
            ),
            [],
        )

    def test_a_command_that_removes_the_dev_volume_says_so_to_agents(self):
        # CLOACINA-T-1657: `services down --volumes` had no description for agents.
        command = '@angreal.command(name="down"{})\ndef down(volumes=False):\n    return {}() if volumes else 0\n'
        tool = ', tool=angreal.ToolDescription("Removes the volumes.", risk_level="{}")'
        helper = "def _down():\n    return remove_dev_services()\n\n\n"
        self.refused("can remove a volume or a shared container", services__dev=command.format("", "remove_dev_services"))
        self.refused("can remove a volume or a shared container", purge__disk=helper + command.format("", "_down"))
        self.refused(
            "can remove a volume or a shared container",
            services__dev=command.format(tool.format("safe"), "remove_dev_services"),
        )
        self.assertEqual(
            self.problems(
                services__dev=command.format(tool.format("destructive"), "remove_dev_services"),
                purge__disk=helper + command.format(tool.format("destructive"), "_down"),
                services__up='@angreal.command(name="up")\ndef up():\n    start_dev_services()\n',
            ),
            [],
        )

    def test_a_command_that_removes_state_of_any_project_says_so_to_agents(self):
        # CLOACINA-T-1694: `ui down --clean` and `test ui-e2e` had no description for agents.
        command = '@angreal.command(name="demo"{})\ndef demo(clean=False):\n    {}\n'
        tool = ', tool=angreal.ToolDescription("Removes the volumes.", risk_level="destructive")'
        for body in (
            'args = ["down", *(["-v"] if clean else [])]\n    return demo_compose(*args)',
            'dev_compose("up", "-d", "--force-recreate", "dex")',
            'run(["docker", "compose", "-f", FILE, "down", "--volumes"])',
            'run(["docker", "volume", "rm", name])',
        ):
            with self.subTest(body):
                self.refused("can remove a volume or a shared container", ui__demo=command.format("", body))
                self.assertEqual(self.problems(ui__demo=command.format(tool, body)), [])
        for body in ('demo_compose("down")', 'run(["pytest", "-v"])'):
            with self.subTest(body):
                self.assertEqual(self.problems(ui__demo=command.format("", body)), [])

    def test_one_name_in_two_root_task_files_is_refused(self):
        self.refused("`docs` is a name of task_a.py too", task_a="import docs\n", task_b="from site import docs\n")

    def test_code_in_a_root_task_file_is_refused(self):
        self.refused("has imports only", task_a='"""Doc."""\nimport docs\n\n\ndef run():\n    pass\n')


if __name__ == "__main__":
    unittest.main()
