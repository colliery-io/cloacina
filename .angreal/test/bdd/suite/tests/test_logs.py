"""The log source of the checker reads the rotated log files of each pod
through the node proxy, and records a gap when it cannot (CLOACINA-T-1588).
A fake `kubectl` gives the pods, the `kubectl logs` output and the files of
the node proxy. No cluster."""

from __future__ import annotations

import gzip
import json
import os
import tempfile
import unittest
from unittest import mock

from suite import engine, rules, sources, tenant_wall, workload
from suite.tests import test_reactors, test_tenants

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
NODE = "node-1"
CONTAINER = "cloacina-agent"
STARTED = "2026-11-27T06:00:00Z"
A1, A2 = "cloacina-agent-7d4b9-a1", "cloacina-agent-7d4b9-a2"
NAMESPACE = workload.agent_namespace("team_a")


def folder(pod, namespace=NAMESPACE):
    """The node proxy path of the log folder of a pod's container."""
    return f"/api/v1/nodes/{NODE}/proxy/logs/pods/{namespace}_{pod}_uid-{pod}/{CONTAINER}/"


def listing(names):
    """A folder listing as the kubelet serves it."""
    return "<pre>\n" + "".join(f'<a href="{n}">{n}</a>\n' for n in names) + "</pre>\n"


def cri(stamp, text, stream="stdout", tag="F"):
    """One line of a CRI log file."""
    return f"{stamp} {stream} {tag} {text}\n"


def prefixed(pod, stamp, text):
    """One line of `kubectl logs --prefix --timestamps` output."""
    return f"[pod/{pod}/{CONTAINER}] {stamp} {text}\n"


class FakeKubectl:
    """Answers the calls of `sources.Logs` by their arguments: the pods, the
    `kubectl logs` output, and the folders and files of the node proxy. A
    path in `fail` answers an error."""

    def __init__(self, pods=(A1, A2)):
        self.pods = list(pods)
        self.logs = ""
        self.files = {}
        self.fail = set()
        self.calls = []
        self.started = {}  # pod -> its start, when it is not STARTED

    def _pod(self, name):
        return {"metadata": {"name": name, "uid": f"uid-{name}"},
                "spec": {"nodeName": NODE, "containers": [{"name": CONTAINER}]},
                "status": {"startTime": self.started.get(name, STARTED), "containerStatuses": [{"ready": True}]}}

    def _answer(self, args):
        if args[:2] == ["get", "pods"]:
            return json.dumps({"items": [self._pod(name) for name in self.pods]})
        if args[0] == "logs":
            return self.logs
        path = args[2]
        if path.endswith("/"):
            return listing(sorted(name for name in self.files.get(path, {})))
        base, _, name = path.rpartition("/")
        return self.files[base + "/"][name]

    def __call__(self, argv, **kwargs):
        args = argv[1:]
        self.calls.append(args)
        if args[:2] == ["get", "--raw"] and args[2] in self.fail:
            error = "Error from server (NotFound): the server could not find the requested resource"
            return mock.Mock(returncode=1, stdout=b"" if not kwargs.get("text") else "",
                             stderr=error if kwargs.get("text") else error.encode())
        out = self._answer(args)
        if not kwargs.get("text") and isinstance(out, str):
            out = out.encode()
        return mock.Mock(returncode=0, stdout=out, stderr="" if kwargs.get("text") else b"")


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data, rule_id):
    registry = rules.load()
    snapshot = engine.Snapshot(data)
    return next(rule.judge(snapshot) for rule in registry.rules if rule.id == rule_id)


def marks_of(data):
    return data["tenants"]["team_a"]["logs"]["marks"]["rows"]


def archive_mark(data):
    return next(row for row in marks_of(data) if "standing_archive" in row["text"])


class Reader:
    """Two reads of the team_a marks through one fake: at 11:59:50, before
    the rotation, and at 12:20:00, the time of the recorded snapshot."""

    def __init__(self, test):
        self.fake = FakeKubectl()
        self.folder = tempfile.TemporaryDirectory()
        test.addCleanup(self.folder.cleanup)
        self.logs = sources.Logs("/nowhere/kubeconfig", "ns", self.folder.name)

    def read(self, at):
        with mock.patch.object(sources.subprocess, "run", side_effect=self.fake):
            return self.logs.read("agents", "team_a", "marks", workload.MARK.strip(),
                                  now=engine.parse_time(at))


class RotatedLogTest(unittest.TestCase):
    """The mark of the archive task of the recorded snapshot (12:00:02.611 on
    a1) went to a rotated file: the kubelet rotated a1's log at 12:00:05,
    after the pass of 11:59:50 and before the pass of 12:20."""

    ROTATED = "0.log.20261127-120005"

    def setUp(self):
        self.data = healthy()
        self.mark = archive_mark(self.data)
        self.after = [row for row in marks_of(self.data) if row is not self.mark]
        self.reader = Reader(self)
        self.reader.fake.logs = "".join(prefixed(row["pod"], row["at"], row["text"])
                                        for row in self.after if row["at"] < "2026-11-27T11:59")
        self.reader.read("2026-11-27T11:59:50Z")
        # After the rotation, `kubectl logs` gives a1's new file only.
        self.reader.fake.logs = "".join(prefixed(row["pod"], row["at"], row["text"])
                                        for row in self.after)
        self.rotated = (cri("2026-11-27T11:40:00.000Z", "INFO waiting for work")
                        + cri(self.mark["at"], "task_output: " + self.mark["text"])
                        + cri("2026-11-27T12:00:05.100Z", "INFO done"))

    def judge_with(self, entry):
        self.data["tenants"]["team_a"]["logs"]["marks"] = entry
        return judge(self.data, "run_once.long_task")

    def test_a_mark_in_a_rotated_file_is_counted(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated}
        entry = self.reader.read("2026-11-27T12:20:00Z")
        self.assertIn([A1, "2026-11-27T12:00:02.611Z"],
                      [[row["pod"], row["at"]] for row in entry["rows"]])
        self.assertIn(["get", "--raw", folder(A1) + self.ROTATED], self.reader.fake.calls)
        self.assertEqual(entry["gaps"], [])
        verdict = self.judge_with(entry)
        self.assertEqual(verdict.state, engine.HOLDS, f"{verdict.evidence} {verdict.details}")
        self.assertIn("1 long tasks each ran one time", verdict.evidence)

    def test_a_compressed_rotated_file_is_read(self):
        self.reader.fake.files[folder(A1)] = {
            "0.log": "", self.ROTATED + ".gz": gzip.compress(self.rotated.encode())}
        entry = self.reader.read("2026-11-27T12:20:00Z")
        self.assertEqual(self.judge_with(entry).state, engine.HOLDS)

    def test_a_rotated_file_older_than_the_read_is_not_read_again(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", "0.log.20261127-090000": "",
                                              self.ROTATED: self.rotated}
        self.reader.read("2026-11-27T12:20:00Z")
        self.assertNotIn(["get", "--raw", folder(A1) + "0.log.20261127-090000"],
                         self.reader.fake.calls)

    def test_a_line_in_the_rotated_file_and_the_current_output_is_kept_once(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated}
        self.reader.fake.logs += prefixed(A1, self.mark["at"], "task_output: " + self.mark["text"])
        entry = self.reader.read("2026-11-27T12:20:00Z")
        # The next pass reads the same rotated file again: still one line.
        entry = self.reader.read("2026-11-27T12:21:00Z")
        found = [row for row in entry["rows"] if row["at"] == self.mark["at"]]
        self.assertEqual(len(found), 1, found)
        self.assertEqual(self.judge_with(entry).state, engine.HOLDS)

    def test_a_time_that_ends_in_zeros_is_the_same_line_in_the_two_sources(self):
        # `kubectl logs` drops the zeros at the end of the fraction, and the
        # rotated file keeps them (CLOACINA-T-1768).
        text = "task_output: " + self.mark["text"]
        self.reader.fake.logs += prefixed(A1, "2026-11-27T12:00:02.61167Z", text)
        self.reader.read("2026-11-27T12:00:04Z")
        self.reader.fake.logs = "".join(prefixed(row["pod"], row["at"], row["text"])
                                        for row in self.after)
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated.replace(
            self.mark["at"], "2026-11-27T12:00:02.611670000Z")}
        entry = self.reader.read("2026-11-27T12:20:00Z")
        found = [row["at"] for row in entry["rows"] if "standing_archive" in row["text"]]
        self.assertEqual(found, ["2026-11-27T12:00:02.61167Z"])
        self.assertEqual(self.judge_with(entry).state, engine.HOLDS)

    def test_two_starts_with_near_times_are_two_lines(self):
        text = "task_output: " + self.mark["text"]
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated.replace(
            self.mark["at"], "2026-11-27T12:00:02.611670000Z")}
        self.reader.fake.logs += prefixed(A1, "2026-11-27T12:00:02.611670001Z", text)
        verdict = self.judge_with(self.reader.read("2026-11-27T12:20:00Z"))
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("its body started 2 times", verdict.details[0])

    def test_a_folder_that_cannot_be_read_is_a_gap_and_cannot_judge(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated}
        self.reader.fake.fail.add(folder(A1))
        entry = self.reader.read("2026-11-27T12:20:00Z")
        (gap,) = entry["gaps"]
        self.assertEqual((gap["pod"], gap["kind"]), (A1, "unread"))
        self.assertLessEqual(gap["from"], engine.parse_time("2026-11-27T11:59:50Z"))
        # The gap ends at a1's first line in the current output.
        self.assertEqual(gap["until"], engine.parse_time("2026-11-27T12:15:01.400Z"))
        self.assertIn("NotFound", gap["why"])
        verdict = self.judge_with(entry)
        self.assertEqual(verdict.state, engine.UNKNOWN, verdict.evidence)
        self.assertIn("1 in a time of unread agent log not judged", verdict.evidence)
        self.assertIn("cannot judge, the log of cloacina-agent-7d4b9-a1", verdict.details[0])

    def test_a_rotated_file_gone_before_its_read_is_a_gap(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated}
        self.reader.fake.fail.add(folder(A1) + self.ROTATED)
        entry = self.reader.read("2026-11-27T12:20:00Z")
        self.assertIn(f"the log file {self.ROTATED} cannot be read", entry["gaps"][0]["why"])
        self.assertEqual(self.judge_with(entry).state, engine.UNKNOWN)

    def test_the_next_read_fills_a_gap_and_closes_it(self):
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: self.rotated}
        self.reader.fake.fail.add(folder(A1))
        self.assertEqual(len(self.reader.read("2026-11-27T12:20:00Z")["gaps"]), 1)
        # 30 minutes later the rotated file is older than the read: the read
        # starts at the gap.
        self.reader.fake.fail.clear()
        entry = self.reader.read("2026-11-27T12:50:00Z")
        self.assertEqual(entry["gaps"], [])
        self.assertIn(self.mark["at"], [row["at"] for row in entry["rows"]])

    def test_a_removed_file_before_the_oldest_rotated_file_is_a_gap(self):
        late = cri("2026-11-27T12:00:01.000Z", "INFO later") + cri("2026-11-27T12:00:05.000Z", "x")
        self.reader.fake.files[folder(A1)] = {"0.log": "", self.ROTATED: late}
        entry = self.reader.read("2026-11-27T12:20:00Z")
        (gap,) = entry["gaps"]
        self.assertEqual(gap["kind"], "removed")
        self.assertEqual(gap["until"], engine.parse_time("2026-11-27T12:00:01Z"))
        self.assertIn("before 0.log.20261127-120005 is removed", gap["why"])

    def test_a_gap_outside_a_task_does_not_spare_it(self):
        entry = self.reader.read("2026-11-27T12:20:00Z")
        entry["gaps"] = [{"pod": A1, "container": CONTAINER, "kind": "unread",
                          "from": engine.parse_time("2026-11-27T12:10:00Z"),
                          "until": engine.parse_time("2026-11-27T12:12:00Z"), "why": "test"}]
        verdict = self.judge_with(entry)
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("never ran (no mark)", verdict.details[0])

    def test_without_the_rotated_file_the_mark_is_missing(self):
        # The pass of the old reader: `kubectl logs` alone.
        entry = self.reader.read("2026-11-27T12:20:00Z")
        self.assertNotIn(self.mark["at"], [row["at"] for row in entry["rows"]])
        self.assertEqual(self.judge_with(entry).state, engine.BROKEN)


class NewStoreTest(unittest.TestCase):
    """A checker with an empty store that starts after the agent pods were
    replaced (CLOACINA-T-1768): the marks of the earlier pods are gone. The
    archive task of the recorded snapshot started at 12:00:02 and ended at
    12:05:03."""

    def setUp(self):
        self.data = healthy()
        self.reader = Reader(self)

    def started(self, first, second):
        self.reader.fake.started = {A1: first, A2: second}

    def judge_at_1220(self):
        # One mark of a different task is there, so the marks are read.
        self.reader.fake.logs = prefixed(A2, "2026-11-27T12:19:00.5Z", 'STANDING_MARK {"task": "x"}')
        entry = self.reader.read("2026-11-27T12:20:00Z")
        self.data["tenants"]["team_a"]["logs"]["marks"] = entry
        return entry, judge(self.data, "run_once.long_task")

    def test_a_run_that_ended_before_the_oldest_pod_cannot_be_judged(self):
        self.started("2026-11-27T12:15:00Z", "2026-11-27T12:10:00Z")
        entry, verdict = self.judge_at_1220()
        self.assertEqual(entry["kept_from"], engine.parse_time("2026-11-27T12:10:00Z"))
        self.assertEqual(verdict.state, engine.UNKNOWN, verdict.evidence)
        self.assertIn("cannot judge, the marks kept start at 2026-11-27T12:10:00Z",
                      verdict.details[0])

    def test_a_run_with_no_mark_that_ended_after_the_oldest_pod_is_a_fault(self):
        self.started("2026-11-27T12:15:00Z", "2026-11-27T11:59:00Z")
        _entry, verdict = self.judge_at_1220()
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("never ran (no mark)", verdict.details[0])

    def test_two_starts_before_the_oldest_pod_are_still_a_fault(self):
        self.started("2026-11-27T12:15:00Z", "2026-11-27T12:10:00Z")
        entry, _verdict = self.judge_at_1220()
        mark = archive_mark(healthy())
        entry["rows"] += [mark, dict(mark, at="2026-11-27T12:01:00.000Z")]
        self.assertEqual(judge(self.data, "run_once.long_task").state, engine.BROKEN)

    def test_the_store_keeps_the_limit_when_the_pods_are_replaced_later(self):
        self.reader.read("2026-11-27T12:10:00Z")
        self.started("2026-11-27T12:18:00Z", "2026-11-27T12:18:00Z")
        entry, verdict = self.judge_at_1220()
        # The first pods started at 06:00, before the keep of 6 h.
        self.assertEqual(entry["kept_from"], engine.parse_time("2026-11-27T06:20:00Z"))
        self.assertEqual(verdict.state, engine.BROKEN, verdict.evidence)

    def test_a_store_not_read_for_longer_than_its_keep_starts_again(self):
        self.reader.read("2026-11-27T06:10:00Z")
        self.started("2026-11-27T12:10:00Z", "2026-11-27T12:10:00Z")
        entry, _verdict = self.judge_at_1220()
        self.assertEqual(entry["kept_from"], engine.parse_time("2026-11-27T12:10:00Z"))


class RotatedServerLogTest(unittest.TestCase):
    """`tenants.ack_refused` reads the server's refusal lines with the same
    reader (CLOACINA-T-1524). The kubelet rotated server a's log at 12:15:05,
    after its refusal of row 88120 at 12:15:00.640: the line is only in the
    rotated file."""

    SERVER_A, SERVER_B = "bdd-standing-cloacina-server-5f7c9-a", "bdd-standing-cloacina-server-5f7c9-b"
    ROTATED = "0.log.20261127-121505"

    def setUp(self):
        self.data = test_tenants.healthy()
        rows = self.data["admin"]["logs"]["tenant_wall_acks"]["rows"]
        self.refusal, self.later = rows
        self.fake = FakeKubectl(pods=(self.SERVER_A, self.SERVER_B))
        # After the rotation, `kubectl logs` gives server a's new file only.
        self.fake.logs = (prefixed(self.SERVER_A, "2026-11-27T12:15:05.200Z", "INFO new file")
                          + prefixed(self.SERVER_B, self.later["at"], self.later["text"]))
        self.rotated = (cri("2026-11-27T06:00:01.000Z", "INFO server started")
                        + cri(self.refusal["at"], self.refusal["text"])
                        + cri("2026-11-27T12:15:05.000Z", "DEBUG last line"))
        store = tempfile.TemporaryDirectory()
        self.addCleanup(store.cleanup)
        self.logs = sources.Logs("/nowhere/kubeconfig", "ns", store.name)

    def judge_with_read(self):
        with mock.patch.object(sources.subprocess, "run", side_effect=self.fake):
            entry = self.logs.read("server", None, "tenant_wall_acks",
                                   tenant_wall.ACK_REFUSED_MARK,
                                   now=engine.parse_time("2026-11-27T12:20:00Z"))
        self.data["admin"]["logs"]["tenant_wall_acks"] = entry
        return entry, test_tenants.judge(self.data)["tenants.ack_refused"]

    def test_a_refusal_line_in_a_rotated_server_file_counts(self):
        self.fake.files[folder(self.SERVER_A, "ns")] = {"0.log": "", self.ROTATED: self.rotated}
        entry, verdict = self.judge_with_read()
        self.assertEqual(entry["gaps"], [])
        self.assertEqual(verdict.state, engine.HOLDS, f"{verdict.evidence} {verdict.details}")
        self.assertIn("2 acks of another tenant's row refused", verdict.evidence)

    def test_without_the_rotated_server_file_the_ack_is_broken(self):
        # The pass of the old reader: `kubectl logs` alone.
        _entry, verdict = self.judge_with_read()
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("row 88120 of team_b", verdict.details[0])


class CriLineTest(unittest.TestCase):
    def test_partial_lines_join_with_the_time_of_their_first_part(self):
        text = (cri("2026-11-27T12:00:00.100Z", "task_output: STANDING", tag="P")
                + cri("2026-11-27T12:00:00.150Z", "WARN other stream", stream="stderr")
                + cri("2026-11-27T12:00:00.200Z", '_MARK {"task": "load"', tag="P")
                + cri("2026-11-27T12:00:00.300Z", "}")
                + "not a CRI line\n")
        rows, first = sources.parse_cri_lines(text, "STANDING_MARK", A1)
        self.assertEqual(rows, [{"pod": A1, "at": "2026-11-27T12:00:00.100Z",
                                 "text": 'task_output: STANDING_MARK {"task": "load"}'}])
        self.assertEqual(first, engine.parse_time("2026-11-27T12:00:00.100Z"))

    def test_the_rotated_files_of_a_listing_by_time(self):
        found = sources.rotated_files(listing(["0.log", "0.log.20261221-175508",
                                               "0.log.20261221-165508.gz", "1.log"]))
        self.assertEqual([name for _stamp, name in found],
                         ["0.log.20261221-165508.gz", "0.log.20261221-175508"])
        self.assertEqual(engine.format_time(found[1][0]), "2026-12-21T17:55:08Z")


class GapRuleTest(unittest.TestCase):
    """The other rules that read marks or server lines: a missing line in a
    gap cannot be judged."""

    def test_an_event_with_no_mark_in_a_gap_cannot_be_judged(self):
        data = test_reactors.healthy()
        test_reactors.drop_mark(data, "team_c", "rx.team_c.i.1795773600.0")
        test_reactors.tenant(data, "team_c")["logs"]["reactor_marks"]["gaps"] = [
            {"pod": "agent-c", "container": CONTAINER, "kind": "unread",
             "from": 1795773000.0, "until": 1795774200.0, "why": "test"}]
        verdict = test_reactors.judge(data)["reactors.every_event"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        self.assertIn("1 events in a time of unread agent log not judged", verdict.evidence)

    def test_an_ack_with_no_refusal_line_in_a_gap_cannot_be_judged(self):
        data = test_tenants.healthy()
        entry = data["admin"]["logs"]["tenant_wall_acks"]
        entry["rows"].pop(0)
        entry["gaps"] = [{"pod": "server-a", "container": "server", "kind": "unread",
                          "from": 0.0, "until": 4102444800.0, "why": "test"}]
        verdict = test_tenants.judge(data)["tenants.ack_refused"]
        self.assertNotEqual(verdict.state, engine.BROKEN, verdict.details)
        self.assertIn("in a time of unread server log not judged", verdict.evidence)

    def test_a_run_in_a_gap_has_no_known_start_count(self):
        from suite.rules import failure

        starts = failure.BodyStarts({}, gaps=[{"pod": A1, "from": 100.0, "until": 200.0,
                                               "why": "test"}])
        run = {"schedule_id": "s", "scheduled_time": "t", "workflow_name": "w",
               "start_epoch": 150.0, "end_epoch": 300.0}
        count, why = starts.of(run)
        self.assertIsNone(count)
        self.assertIn("is not read: test", why)
        self.assertEqual(starts.of(dict(run, start_epoch=250.0)), (0, None))


if __name__ == "__main__":
    unittest.main()
