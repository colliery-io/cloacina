"""The behaviour suite's checker (CLOACINA-T-1108).

A program outside the system under test. It reads the server's API and its
database, judges each promise on every pass, and writes the report: a page
and a JSON file, served on localhost.

    /usr/bin/python3 -I .angreal/test/bdd/suite/check.py --config suite.json

`suite.json` (owner-only access; it holds keys):

    {
      "server": "http://127.0.0.1:18100",
      "database_url": "postgres://user:password@127.0.0.1:15442/cloacina",
      "keys": {"team_a": "...", "team_b": "...", "team_c": "..."},
      "kubeconfig": "/path/to/kubeconfig",
      "namespace": "cloacina-bdd-standing",
      "alerts_url": "http://127.0.0.1:18090/alerts",
      "metrics_url": "http://127.0.0.1:19090/metrics",
      "receiver_url": "http://127.0.0.1:18091/calls",
      "admin_keys": {"team_a": "...", "team_b": "...", "team_c": "..."},
      "agent_keys": {"team_a": "...", "team_b": "...", "team_c": "..."}
    }

`admin_keys` and `agent_keys` (each tenant's `admin` key and an `agent` key
of the tenant that no agent uses) are optional: with them the checker tries
each tenant's keys on each other tenant's routes on every pass, the tenant
wall of the chapter "tenants" (CLOACINA-T-1113, `tenant_wall.py`). Without
them the rules of the wall cannot judge.

`kubeconfig` and `namespace` are optional: with them the checker also reads
the pods' output with `kubectl logs` (the marks the tasks print, and the
server replicas' lines), and the consumer group of each tenant's reactor in
the standing Redpanda broker, with `kubectl exec` of `rpk group describe`,
and the build Jobs and compiler pods of the tenant namespaces with `kubectl
get` (CLOACINA-T-1414). `alerts_url` (the alert receiver, `alerts.py`) and
`metrics_url` (the server's metrics listener) are optional: without them the
rules that read alerts or metrics cannot judge. `receiver_url` (the receiver
of the provider tasks, `receiver.py`, CLOACINA-T-1394) is optional too:
without it the rules that read the providers' calls cannot judge.

The server URL, the keys file and the database URL can also be given one by
one: `--server`, `--keys` (a JSON file, tenant to key), and the environment
variable `CLOACINA_SUITE_DATABASE_URL` or `--database-url`. Prefer the file or
the variable for the database URL: a command line is visible to other users.

It runs until stopped. `--once` makes one pass; its exit code is 1 when a
promise with no owner task does not hold. `--replay FILE...` judges
snapshots that `--record` kept, with no server. `--list` prints the rules and
the promises that have no rule yet.

What it needs: one key for each tenant with the `read` role, and a database
user that can read the schema of each tenant and `cloacina_global`. It never
writes a key or the database password to the report or to a snapshot.

What it keeps in `--out`: the state of each rule in `state.json`, so a
restart of the checker does not reset "held since"; the pods' output lines
in `logs/`, so the lines of a pod that a disturbance deleted stay in later
passes: the agents' marks for six hours, the failure rules' lookback, the
server's lines for three (`sources.LOG_KEEP_BY_SOURCE`; a rule that needs an
older line says its count is not known); the snapshots of `--record` in `snapshots/`, the newest
`--keep-snapshots` of them (default 200; no rule reads an old one). It reads
`deployed.json` there, which the bring-up writes (the commit and the image
digests it deployed), and the report names them.

A source that is not available does not stop the checker: the rules that
need it answer "cannot judge" on that pass, and the next pass tries again.

With a kubeconfig, each pass also asks the cluster's API if it answers
(`sources.ClusterProbe`; a missing kubeconfig is no answer). When it does
not answer for one pass window (`--interval`) or more, the cluster is
unreachable: the report is red, it names the error in `errors` and `cluster`,
and each pass writes a line `ERROR: the cluster is unreachable` to stderr
(CLOACINA-T-1580).

Standard library only. The database is read with the `psql` program; without
`--psql`, it looks for `psql`, `psql17`, `psql16` and `psql15` on the path.
"""

from __future__ import annotations

import argparse
import json
import os
import stat
import sys
import time

if __package__ in (None, ""):
    # Run as a script: make the `suite` package importable, whatever the
    # current folder and whatever isolation flag Python was started with.
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    from suite import engine, promises, report, rollout, rules, sources, tenant_wall, workload
else:
    from . import engine, promises, report, rollout, rules, sources, tenant_wall, workload

DEFAULT_OUT = "bdd-standing-report"
DEFAULT_PORT = 8377
# CLOACINA-T-1316: snapshots kept by `--record`. No rule reads an old
# snapshot (time across passes is in state.json, the disturbance record and
# logs/); they serve `--replay`. 200 passes of 60 s is 3 h 20 min, more than
# the three hours of most rules' queries.
DEFAULT_KEEP_SNAPSHOTS = 200


def parse_args(argv):
    parser = argparse.ArgumentParser(
        prog="check.py", description="Judge the promises of a Cloacina deployment, all the time.")
    parser.add_argument("--config", help="JSON file with server, database_url and keys")
    parser.add_argument("--server", help="the server's URL, for example http://127.0.0.1:18100")
    parser.add_argument("--keys", help="JSON file: tenant name to API key")
    parser.add_argument("--database-url",
                        help="postgres://… (or set CLOACINA_SUITE_DATABASE_URL)")
    parser.add_argument("--psql", help="path of the psql program")
    parser.add_argument("--kubeconfig",
                        help="kubeconfig of the cluster, to read the pods' output with kubectl "
                             "(or `kubeconfig` in the config file)")
    parser.add_argument("--namespace",
                        help="namespace of the server replicas (or `namespace` in the config file)")
    parser.add_argument("--alerts-url",
                        help="the alert receiver's list, for example http://127.0.0.1:18090/alerts")
    parser.add_argument("--metrics-url",
                        help="the server's metrics, for example http://127.0.0.1:19090/metrics")
    parser.add_argument("--receiver-url",
                        help="the list of the provider receiver, for example "
                             "http://127.0.0.1:18091/calls")
    parser.add_argument("--out", default=DEFAULT_OUT,
                        help=f"folder for the report, the state and the record (default {DEFAULT_OUT})")
    parser.add_argument("--disturbances",
                        help="the disturbance record (default <out>/disturbances.jsonl)")
    parser.add_argument("--interval", type=int, default=60, help="seconds between passes (default 60)")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT,
                        help=f"serve the report on 127.0.0.1:PORT (default {DEFAULT_PORT}; 0 = do not serve)")
    parser.add_argument("--once", action="store_true", help="make one pass and stop")
    parser.add_argument("--record", action="store_true",
                        help="keep each snapshot in <out>/snapshots")
    parser.add_argument("--keep-snapshots", type=int, default=DEFAULT_KEEP_SNAPSHOTS,
                        help="with --record, keep the newest N snapshots and delete older ones "
                             f"(default {DEFAULT_KEEP_SNAPSHOTS})")
    parser.add_argument("--replay", nargs="+", metavar="FILE",
                        help="judge these snapshot files, oldest first, with no server")
    parser.add_argument("--list", action="store_true",
                        help="print the rules and the promises with no rule, then stop")
    return parser.parse_args(argv)


def _read_json(path, what):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            value = json.load(handle)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"cannot read {what} {path}: {exc}")
    if not isinstance(value, dict):
        raise SystemExit(f"{what} {path} is not a JSON object")
    return value


def _warn_if_open(path):
    """Keys belong in a file only its owner can read."""
    try:
        mode = os.stat(path).st_mode
    except OSError:
        return
    if mode & (stat.S_IRWXG | stat.S_IRWXO):
        print(f"warning: {path} holds keys and others can read it; run: chmod 600 {path}",
              file=sys.stderr)


def settings(args):
    """The server, the keys and the database URL, from the config file and
    the flags. A flag wins over the file."""
    config = {}
    if args.config:
        config = _read_json(args.config, "the config file")
        _warn_if_open(args.config)
    keys = config.get("keys") or {}
    if args.keys:
        keys = _read_json(args.keys, "the keys file")
        _warn_if_open(args.keys)
    server = args.server or config.get("server")
    database_url = (args.database_url or os.environ.get("CLOACINA_SUITE_DATABASE_URL")
                    or config.get("database_url"))
    if not server:
        raise SystemExit("no server URL: give --server, or `server` in the config file")
    if not keys or not all(isinstance(v, str) and v for v in keys.values()):
        raise SystemExit("no keys: give --keys, or `keys` in the config file (tenant to key)")
    return server, keys, database_url


def channels(args):
    """The alert receiver's URL and the metrics URL (CLOACINA-T-1115), and
    the URL of the provider receiver (CLOACINA-T-1394), from the flags or the
    config file. Each can be absent: the rules that need it then cannot
    judge."""
    config = _read_json(args.config, "the config file") if args.config else {}
    return (args.alerts_url or config.get("alerts_url"),
            args.metrics_url or config.get("metrics_url"),
            args.receiver_url or config.get("receiver_url"))


def wall_keys(args):
    """Each tenant's admin key and agent key for the tenant wall, from the
    config file. Empty when the file has none."""
    config = _read_json(args.config, "the config file") if args.config else {}
    admin_keys = config.get("admin_keys") or {}
    agent_keys = config.get("agent_keys") or {}
    for name, keys in (("admin_keys", admin_keys), ("agent_keys", agent_keys)):
        if not isinstance(keys, dict) or not all(isinstance(v, str) and v for v in keys.values()):
            raise SystemExit(f"`{name}` in the config file must map a tenant to a key")
    return admin_keys, agent_keys


def list_rules(registry):
    lines = []
    judged = set()
    for rule in registry.rules:
        judged.add(rule.promise)
        gap = f"  [gap {rule.gap}]" if rule.gap else ""
        lines.append(f"{rule.id}  ({rule.chapter})  judges {rule.promise}{gap}\n    {rule.about}")
    lines.append("")
    lines.append("Promises with no rule yet:")
    for promise_id, (row, sentence) in promises.PROMISES.items():
        if promise_id not in judged:
            lines.append(f"  {row}: {sentence}  (chapter task {promises.CHAPTER_TASK.get(row)})")
    return "\n".join(lines)


class ClusterWatch:
    """How long the cluster's API has not answered (CLOACINA-T-1580). No
    answer for `window_s` or more is "unreachable"; less is "not
    answering"."""

    def __init__(self, window_s):
        self.window_s = window_s
        self.since = None

    def observe(self, entry, at):
        """The state of the cluster at `at`, from the snapshot entry of
        `sources.ClusterProbe`. None when the snapshot has no entry."""
        if not entry:
            return None
        if entry.get("reachable"):
            self.since = None
            return {"state": report.CLUSTER_REACHABLE}
        if self.since is None or at < self.since:
            self.since = at
        down = at - self.since
        state = report.CLUSTER_UNREACHABLE if down >= self.window_s else report.CLUSTER_NOT_ANSWERING
        return {"state": state, "since": engine.format_time(self.since),
                "for_seconds": int(down), "error": entry.get("error") or ""}


def one_pass(registry, ledger, snapshot_data, out, interval, watch=None):
    snapshot = engine.Snapshot(snapshot_data)
    results = engine.judge_all(registry, ledger, snapshot)
    ledger.save()
    if watch is None:
        watch = ClusterWatch(interval)
    cluster = watch.observe(snapshot_data.get("cluster"), snapshot.now)
    made = report.build(registry, ledger, results, snapshot, interval_s=interval, cluster=cluster)
    report.write(os.path.join(out, "report"), made)
    return made


def summary_line(made):
    counts = made["summary"]
    parts = [f"{report.LABEL[status]} {count}" for status, count in counts.items() if count]
    cluster = made.get("cluster")
    if cluster and cluster["state"] != report.CLUSTER_REACHABLE:
        parts.append(f"cluster {cluster['state']}")
    return f"{made['generated_at']}  " + ", ".join(parts)


def print_errors(made):
    """Write each error of the report to stderr, as a line of its own."""
    for error in made.get("errors") or []:
        print(f"ERROR: {error}", file=sys.stderr, flush=True)


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    registry = rules.load()
    faults = registry.problems() + promises.problems() + workload.problems()
    if faults:
        for fault in faults:
            print(f"fault: {fault}", file=sys.stderr)
        return 2
    if args.list:
        print(list_rules(registry))
        return 0

    if args.keep_snapshots < 1:
        print("--keep-snapshots must be at least 1", file=sys.stderr)
        return 2

    out = args.out
    ledger = engine.Ledger(os.path.join(out, "state.json"), max_gap_s=max(900, 5 * args.interval))

    watch = ClusterWatch(args.interval)
    if args.replay:
        made = None
        for path in args.replay:
            made = one_pass(registry, ledger, sources.read_snapshot(path), out, args.interval,
                            watch)
            print(summary_line(made))
            print_errors(made)
        return 1 if made and made["red"] else 0

    server, keys, database_url = settings(args)
    alerts_url, metrics_url, receiver_url = channels(args)
    api = sources.Api(server)
    database = sources.Psql(database_url, binary=args.psql) if database_url else None
    if database is None:
        print("warning: no database URL; the rules that read the database cannot judge",
              file=sys.stderr)
    elif not database.binary:
        print("warning: no psql program found; give its path with --psql", file=sys.stderr)
    disturbances = args.disturbances or os.path.join(out, "disturbances.jsonl")
    logs = None
    config = _read_json(args.config, "the config file") if args.config else {}
    kubeconfig = args.kubeconfig or config.get("kubeconfig")
    replica_metrics = None
    kafka = None
    builds_reader = None
    cluster_probe = None
    if kubeconfig:
        # CLOACINA-T-1580: an unreachable cluster is an error of the report.
        cluster_probe = sources.ClusterProbe(kubeconfig)
        logs = sources.Logs(kubeconfig, args.namespace or config.get("namespace") or "default",
                            os.path.join(out, "logs"))
        # CLOACINA-T-1165: each server replica's counters, not one replica's.
        replica_metrics = sources.ReplicaMetrics(
            kubeconfig, args.namespace or config.get("namespace") or "default")
        # CLOACINA-T-1393: the consumer group of each tenant's reactor.
        kafka = sources.Kafka(kubeconfig, args.namespace or config.get("namespace") or "default")
        # CLOACINA-T-1414: the build Jobs and what is left of the compilers.
        builds_reader = sources.Builds(kubeconfig)
    elif registry.log_needs:
        print("warning: no kubeconfig; the rules that read the pods' output cannot judge",
              file=sys.stderr)
    admin_keys, agent_keys = wall_keys(args)
    wall = None
    if admin_keys or agent_keys:
        wall = tenant_wall.Wall(server, keys, admin_keys, agent_keys, out)
    else:
        print("warning: no admin_keys and agent_keys; the rules of the tenant wall cannot judge",
              file=sys.stderr)

    served = None
    if args.port and not args.once:
        os.makedirs(os.path.join(out, "report"), exist_ok=True)
        served = report.serve(os.path.join(out, "report"), args.port)
        print(f"report: http://127.0.0.1:{args.port}/  (JSON: /report.json)")

    made = None
    try:
        while True:
            started = time.time()
            data = sources.collect(registry, api, database, keys, disturbances_path=disturbances,
                                   logs=logs, alerts_url=alerts_url, metrics_url=metrics_url,
                                   wall=wall, replica_metrics=replica_metrics, kafka=kafka,
                                   builds_reader=builds_reader,
                                   receiver_url=receiver_url, cluster_probe=cluster_probe)
            # CLOACINA-T-1293: the commit and images the last bring-up
            # deployed, so the report names what it judges.
            data["deployed"] = rollout.read_deployed(os.path.join(out, "deployed.json"))
            if args.record:
                folder = os.path.join(out, "snapshots")
                sources.write_snapshot(folder, data)
                sources.prune_snapshots(folder, args.keep_snapshots)
            made = one_pass(registry, ledger, data, out, args.interval, watch)
            print(summary_line(made), flush=True)
            print_errors(made)
            if args.once:
                break
            time.sleep(max(1.0, args.interval - (time.time() - started)))
    except KeyboardInterrupt:
        print("stopped")
    finally:
        if served is not None:
            served.shutdown()
    return 1 if args.once and made and made["red"] else 0


if __name__ == "__main__":
    sys.exit(main())
