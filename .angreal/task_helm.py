"""
Helm chart testing for charts/cloacina-server.

COLLIERY-I-0110 / CLOACINA-T-0605.

Two surfaces:
  - `angreal helm lint`       — fast: helm lint + helm template variants.
                                The "Repository Checks" job of
                                .github/workflows/ci.yml runs this task.
  - `angreal helm docs`       — writes each chart's README.md with helm-docs;
                                `--check` fails when one differs (CI).
  - `angreal helm test`       — slow: builds the cloacina-server image,
                                spins up a kind cluster, loads the image,
                                helm-installs the chart with bundled
                                Postgres, port-forwards, curls /health,
                                tears the cluster down. End-to-end.

Prerequisites for `helm test`:
  - docker (running)
  - kind (`port install kind` or `brew install kind`)
  - helm (`port install kubernetes-helm` or `brew install helm`)
  - kubectl (already on the dev box)
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

import angreal  # type: ignore

PROJECT_ROOT = Path(angreal.get_root()).parent
CHART_DIR = PROJECT_ROOT / "charts" / "cloacina-server"
AGENT_CHART_DIR = PROJECT_ROOT / "charts" / "cloacina-agent"
IMAGE_TAG = "cloacina-server:helm-e2e"
RELEASE_NAME = "cloacina-e2e"
NAMESPACE = "cloacina-e2e"

helm = angreal.command_group(name="helm", about="commands for Helm chart testing")


# ---------------------------------------------------------------------------
# Tool checks
# ---------------------------------------------------------------------------

def _check_tool(tool: str, install_hint: str) -> None:
    if shutil.which(tool) is None:
        print(f"error: required tool '{tool}' not found on $PATH", file=sys.stderr)
        print(f"hint: {install_hint}", file=sys.stderr)
        sys.exit(2)


def _run(cmd, **kwargs):
    """Run a command, stream output, raise on non-zero unless check=False."""
    check = kwargs.pop("check", True)
    print(f"$ {' '.join(str(c) for c in cmd)}", flush=True)
    return subprocess.run(cmd, check=check, **kwargs)


# CLOACINA-T-1075: the server chart renders only when the install says where
# tenant tasks run. Renders that do not test that choice use external agents.
FLEET_CHOICE = "fleet.externalAgents=true"
_FLEET_KEYS = ("fleet.actuator=", "fleet.externalAgents=", "server.singleTrust=")


def _with_fleet_choice(sets):
    """`sets` (a list of `key=value`), with `FLEET_CHOICE` unless it makes one."""
    if any(s.startswith(_FLEET_KEYS) for s in sets):
        return list(sets)
    return [*sets, FLEET_CHOICE]


def _template_expect(label, sets, present=(), absent=()):
    """Render the server chart and check the output for lines.

    `present`: each string must be in the output. `absent`: none may be.
    """
    cmd = ["helm", "template", "cloacina", str(CHART_DIR)]
    for item in _with_fleet_choice(sets):
        cmd += ["--set", item]
    print(f"$ {' '.join(cmd)}", flush=True)
    out = subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
    for text in present:
        if text not in out:
            print(f"error: {label}: expected in the rendered chart: {text!r}",
                  file=sys.stderr)
            sys.exit(1)
    for text in absent:
        if text in out:
            print(f"error: {label}: not expected in the rendered chart: {text!r}",
                  file=sys.stderr)
            sys.exit(1)


def _env(name, value):
    """The two lines of a plain env entry, as helm renders them."""
    return f'- name: {name}\n              value: "{value}"'


def _env_from_secret(name, secret, key):
    """The lines of an env entry that reads a key of a Secret."""
    return (
        f"- name: {name}\n"
        "              valueFrom:\n"
        "                secretKeyRef:\n"
        f"                  name: {secret}\n"
        f"                  key: {key}"
    )


def _render(args):
    """`helm template` of the server chart with `args`; return the manifests.

    A fleet choice is added unless `args` makes one (CLOACINA-T-1075).
    """
    sets = [args[i + 1] for i, a in enumerate(args[:-1]) if a in ("--set", "--set-string")]
    extra = [] if any(s.startswith(_FLEET_KEYS) for s in sets) else ["--set", FLEET_CHOICE]
    cmd = ["helm", "template", "cloacina", str(CHART_DIR), *args, *extra]
    print(f"$ {' '.join(cmd)}", flush=True)
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def _expect(text, what, present=(), absent=()):
    """Exit 1 unless each `present` string is in `text` and no `absent` one is."""
    problems = [f"missing: {p!r}" for p in present if p not in text]
    problems += [f"not expected: {a!r}" for a in absent if a in text]
    if problems:
        print(f"error: helm template ({what}):\n  " + "\n  ".join(problems),
              file=sys.stderr)
        sys.exit(1)


def _doc(text, kind, name):
    """The rendered document of `kind` named `name`; exit 1 if none."""
    for doc in text.split("\n---\n"):
        if (re.search(rf"^kind: {kind}$", doc, re.M)
                and re.search(rf"^  name: {re.escape(name)}$", doc, re.M)):
            return doc
    print(f"error: helm template: no {kind} named {name}", file=sys.stderr)
    sys.exit(1)


def _map(doc, path):
    """The scalar `key: value` pairs of the map at `path` in one rendered
    document (block YAML with two-space indents, as helm renders the chart).
    None when the path is not there."""
    lines = doc.splitlines()
    start = 0
    for depth, key in enumerate(path):
        want = " " * (2 * depth) + f"{key}:"
        for i in range(start, len(lines)):
            if lines[i] == want:
                start = i + 1
                break
        else:
            return None
    pad = 2 * len(path)
    out = {}
    for line in lines[start:]:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent < pad:
            break
        if indent == pad:
            key, _, value = line.strip().partition(":")
            out[key] = value.strip().strip('"')
    return out


def _selects(selector, labels):
    """Whether a matchLabels `selector` matches an object with `labels`."""
    return bool(selector) and all(labels.get(k) == v for k, v in selector.items())


def _check_server_selectors(out):
    """The objects that mean the server pods select the server pods and not
    the chart's compiler pods (CLOACINA-T-1285). `out` is a render with the
    chart's compiler, two replicas, the headless Service and the actuator's
    agent NetworkPolicy on."""
    server = _map(_doc(out, "Deployment", "cloacina-cloacina-server"),
                  ["spec", "template", "metadata", "labels"])
    compiler = _map(_doc(out, "Deployment", "cloacina-cloacina-server-compiler"),
                    ["spec", "template", "metadata", "labels"])
    selectors = {
        "PodDisruptionBudget": _map(
            _doc(out, "PodDisruptionBudget", "cloacina-cloacina-server"),
            ["spec", "selector", "matchLabels"]),
        "Service (API)": _map(_doc(out, "Service", "cloacina-cloacina-server"),
                              ["spec", "selector"]),
        "Service (headless)": _map(
            _doc(out, "Service", "cloacina-cloacina-server-headless"),
            ["spec", "selector"]),
        "Service (metrics)": _map(
            _doc(out, "Service", "cloacina-cloacina-server-metrics"),
            ["spec", "selector"]),
    }
    # CLOACINA_SERVER_POD_SELECTOR, the agents' egress rule to the server.
    csv = re.search(r'- name: CLOACINA_SERVER_POD_SELECTOR\n\s+value: "([^"]*)"', out)
    if not csv:
        print("error: CLOACINA_SERVER_POD_SELECTOR is not rendered", file=sys.stderr)
        sys.exit(1)
    selectors["CLOACINA_SERVER_POD_SELECTOR"] = dict(
        pair.split("=", 1) for pair in csv.group(1).split(","))
    problems = []
    for what, selector in selectors.items():
        if not _selects(selector, server):
            problems.append(f"{what} {selector} does not select the server pods {server}")
        if _selects(selector, compiler):
            problems.append(f"{what} {selector} also selects the compiler pods {compiler}")
    if problems:
        print("error: helm template (server selectors):\n  " + "\n  ".join(problems),
              file=sys.stderr)
        sys.exit(1)


def _check_service_monitor(out, service):
    """The ServiceMonitor of the server selects one Service: `service`."""
    monitor = _map(_doc(out, "ServiceMonitor", "cloacina-cloacina-server"),
                   ["spec", "selector", "matchLabels"])
    matched = []
    for doc in out.split("\n---\n"):
        if re.search(r"^kind: Service$", doc, re.M):
            name = re.search(r"^  name: (\S+)$", doc, re.M).group(1)
            if _selects(monitor, _map(doc, ["metadata", "labels"]) or {}):
                matched.append(name)
    if matched != [service]:
        print(f"error: the ServiceMonitor {monitor} selects {matched}, "
              f"expected only {service}", file=sys.stderr)
        sys.exit(1)


# ---------------------------------------------------------------------------
# helm lint  (fast)
# ---------------------------------------------------------------------------

@helm()
@angreal.command(
    name="lint",
    about="helm lint + helm template variants (no cluster)",
)
def helm_lint():
    _check_tool("helm", "sudo port install kubernetes-helm  # or brew install helm")

    _run(["helm", "lint", str(CHART_DIR)])

    # Variant 1: bring-your-own Postgres via plaintext URL.
    _run([
        "helm", "template", "cloacina", str(CHART_DIR),
        "--set", "database.url=postgres://u:p@h:5432/d",
        "--set", FLEET_CHOICE,
    ], stdout=subprocess.DEVNULL)

    # Variant 2: bring-your-own Postgres via secret ref + extras.
    _run([
        "helm", "template", "cloacina", str(CHART_DIR),
        "--set", "databaseUrlSecretRef.name=cloacina-db",
        "--set", "ingress.enabled=true",
        "--set", "serviceMonitor.enabled=true",
        "--set", FLEET_CHOICE,
    ], stdout=subprocess.DEVNULL)

    # Variant 3: bundled Postgres subchart, with an operator's password
    # (CLOACINA-T-1069): the Secret holds it, and the URLs read it from the
    # Secret.
    out = _render(["--set", "postgresql.enabled=true",
                   "--set", "postgresql.auth.password=test"])
    _expect(out, "bundled Postgres", present=[
        'POSTGRES_PASSWORD: "test"',
        _env_from_secret("CLOACINA_BUNDLED_DB_PASSWORD", "cloacina-postgresql",
                         "POSTGRES_PASSWORD"),
        "postgres://cloacina:$(CLOACINA_BUNDLED_DB_PASSWORD)@cloacina-postgresql:5432",
    ], absent=["cloacina:test@"])

    # Metrics variants (CLOACINA-T-1025, CLOACINA-T-1032). Each one is
    # rendered and its text is checked.
    db = ["--set", "database.url=postgres://u:p@h:5432/d"]
    monitoring = (
        "metrics.networkPolicy.from[0].namespaceSelector.matchLabels."
        "kubernetes\\.io/metadata\\.name=monitoring"
    )

    # Default values: the metrics listener is on, /metrics is off the API
    # port, and the NetworkPolicy opens the metrics port to nobody.
    out = _render(db)
    _expect(out, "default values", present=[
        '- "--metrics-bind"\n            - "0.0.0.0:9090"',
        "name: cloacina-cloacina-server-metrics",
        "kind: NetworkPolicy",
    ], absent=[
        "kind: ServiceMonitor",
        "          port: 9090",  # no NetworkPolicy rule for the metrics port
    ])

    # Task logs (CLOACINA-T-1024): no flag by default; both when set.
    _expect(out, "task logs, default values",
            absent=["--log-format", "--task-log-url-template"])
    log_url = "https://logs.example.com/s?run={execution_id}&task={task}"
    out = _render(db + ["--set", "server.logFormat=json",
                        "--set-string", f"server.taskLogUrlTemplate={log_url}"])
    _expect(out, "task logs set", present=[
        '- "--log-format"\n            - "json"',
        f'- "--task-log-url-template"\n            - "{log_url}"',
    ])

    # Metrics off: one value brings back /metrics on the API port, with no
    # metrics Service and no metrics rule; the API port policy stays.
    out = _render(db + ["--set", "metrics.enabled=false",
                        "--set", "serviceMonitor.enabled=true"])
    _expect(out, "metrics.enabled=false", present=[
        "kind: ServiceMonitor",
        "- port: http",
        "kind: NetworkPolicy",
    ], absent=[
        "--metrics-bind",
        "-metrics",
        "port: 9090",
    ])

    # A named Prometheus namespace, the ServiceMonitor and the compiler.
    out = _render(db + ["--set", monitoring,
                        "--set", "serviceMonitor.enabled=true",
                        "--set", "compiler.enabled=true"])
    _expect(out, "metrics with a scraper and the compiler", present=[
        "kubernetes.io/metadata.name: monitoring",
        "          port: 9090",
        "- port: metrics",
        "- port: cmp-metrics",
        "name: cloacina-cloacina-server-compiler-metrics",
        "name: cmp-metrics\n              containerPort: 9090",
        "app.kubernetes.io/component: compiler-metrics",
    ], absent=[
        "- port: http\n      path: /metrics",
    ])
    if out.count("kind: NetworkPolicy") != 2 or out.count('- "--metrics-bind"') != 2:
        print("error: expected a NetworkPolicy and --metrics-bind for both the "
              "server and the compiler", file=sys.stderr)
        sys.exit(1)
    if out.count("kind: ServiceMonitor") != 2:
        print("error: expected a ServiceMonitor for both the server and the "
              "compiler", file=sys.stderr)
        sys.exit(1)

    # The metrics rule off: the listener and its Service stay, and the
    # metrics port is open to every source.
    open_metrics = "    - ports:\n        - protocol: TCP\n          port: 9090"
    out = _render(db + ["--set", "metrics.networkPolicy.enabled=false"])
    _expect(out, "metrics.networkPolicy.enabled=false", present=[
        '- "--metrics-bind"',
        "name: cloacina-cloacina-server-metrics",
        "kind: NetworkPolicy",
        open_metrics,
    ])

    # ── Network policies (CLOACINA-T-1069) ─────────────────────────────
    server_peer = (
        "    - from:\n"
        "        - podSelector:\n"
        "            matchLabels:\n"
        "              app.kubernetes.io/name: cloacina-server\n"
        "              app.kubernetes.io/instance: cloacina\n"
        "            matchExpressions:\n"
        "              - key: app.kubernetes.io/component\n"
        "                operator: NotIn\n"
        "                values:\n"
        "                  - compiler\n"
    )
    agent_peer = (
        "        - namespaceSelector:\n"
        "            matchLabels:\n"
        '              cloacina.managed: "true"\n'
        "          podSelector:\n"
        "            matchLabels:\n"
        '              cloacina.managed: "true"\n'
    )
    open_api = "    - ports:\n        - protocol: TCP\n          port: 8080"
    ingress_peer = (
        "server.networkPolicy.from[0].namespaceSelector.matchLabels."
        "kubernetes\\.io/metadata\\.name=ingress-nginx"
    )

    # Default: the API port is open to the server pods only; no agent rule
    # without the Kubernetes actuator; no open API rule.
    out = _render(db)
    _expect(out, "server policy, default", present=[server_peer],
            absent=[agent_peer, open_api, "ingress-nginx"])

    # The Kubernetes actuator adds the agents of the tenant namespaces.
    out = _render(db + ["--set", "fleet.actuator=kubernetes"])
    _expect(out, "server policy, kubernetes actuator",
            present=[server_peer, agent_peer], absent=[open_api])

    # A listed peer: the ingress controller.
    out = _render(db + ["--set", ingress_peer])
    _expect(out, "server policy, a listed peer", present=[
        server_peer
        + "        - namespaceSelector:\n"
        "            matchLabels:\n"
        "              kubernetes.io/metadata.name: ingress-nginx\n"
        "      ports:\n"
        "        - protocol: TCP\n"
        "          port: 8080",
    ])

    # Server policy off: the API port is open to every source; the metrics
    # rule stays.
    out = _render(db + ["--set", "server.networkPolicy.enabled=false"])
    _expect(out, "server.networkPolicy.enabled=false",
            present=[open_api, "kind: NetworkPolicy"], absent=[server_peer])

    # Both off: no policy for the server pods.
    out = _render(db + ["--set", "server.networkPolicy.enabled=false",
                        "--set", "metrics.networkPolicy.enabled=false"])
    _expect(out, "both policies off", absent=["kind: NetworkPolicy"])

    # The chart's compiler: its bind port is open to nobody by default, and
    # to compiler.networkPolicy.from when listed.
    out = _render(db + ["--set", "compiler.enabled=true"])
    _expect(out, "compiler policy, default", present=[
        "name: cloacina-cloacina-server-compiler\n",
        "  ingress: []",
    ], absent=["port: 9000"])
    out = _render(db + [
        "--set", "compiler.enabled=true",
        "--set", "compiler.networkPolicy.from[0].namespaceSelector.matchLabels."
                 "kubernetes\\.io/metadata\\.name=ops",
    ])
    _expect(out, "compiler policy, a listed peer", present=[
        "              kubernetes.io/metadata.name: ops\n"
        "      ports:\n"
        "        - protocol: TCP\n"
        "          port: 9000",
    ])
    out = _render(db + ["--set", "compiler.enabled=true",
                        "--set", "server.networkPolicy.enabled=false"])
    _expect(out, "compiler policy, server policy off", present=[
        "    - ports:\n        - protocol: TCP\n          port: 9000",
    ])

    # The chart's compiler writes only to its volumes (CLOACINA-T-1188): its
    # home is the home volume, and cargo builds into the target volume. The
    # root filesystem is read-only.
    out = _render(db + ["--set", "compiler.enabled=true"])
    _expect(out, "compiler writable paths", present=[
        _env("CLOACINA_HOME", "/home/cloacina/.cloacina"),
        '- "--cargo-target-dir"\n            - "/workspace/target"',
        "- name: home\n              mountPath: /home/cloacina",
        "- name: target\n              mountPath: /workspace/target",
        "readOnlyRootFilesystem: true",
    ])

    # A cargo build that fetches crates writes to HOME and CARGO_HOME: the
    # rust image's CARGO_HOME is on the read-only root. As the tenant compiler
    # the actuator makes, HOME is the home volume and CARGO_HOME its own
    # volume (CLOACINA-T-1249).
    _expect(out, "compiler HOME and CARGO_HOME", present=[
        _env("HOME", "/home/cloacina"),
        _env("CARGO_HOME", "/var/cloacina/cargo"),
        "- name: cargo-home\n              mountPath: /var/cloacina/cargo",
        "- name: cargo-home\n          emptyDir:\n            sizeLimit: 8Gi",
    ])

    # Bundled Postgres: open to the chart's pods; the tenant compilers with
    # the Kubernetes actuator; a listed peer; off with its value.
    pg = ["--set", "postgresql.enabled=true"]
    pg_policy = "name: cloacina-postgresql\n  labels:\n    helm.sh/chart: cloacina-server"
    tenant_compilers = (
        "          podSelector:\n"
        "            matchLabels:\n"
        "              app.kubernetes.io/name: cloacina-compiler\n"
    )
    out = _render(pg)
    _expect(out, "Postgres policy, default", present=[
        pg_policy,
        "          port: 5432",
    ], absent=[tenant_compilers])
    out = _render(pg + ["--set", "fleet.actuator=kubernetes"])
    _expect(out, "Postgres policy, tenant compilers", present=[tenant_compilers])
    out = _render(pg + ["--set", "postgresql.networkPolicy.from[0].podSelector."
                                 "matchLabels.app=backup"])
    _expect(out, "Postgres policy, a listed peer", present=["              app: backup\n"])
    out = _render(pg + ["--set", "postgresql.networkPolicy.enabled=false"])
    _expect(out, "Postgres policy off", absent=[pg_policy])

    # Bundled Postgres with no password: one is generated (helm template
    # cannot look up the Secret of an install), never the old default.
    out = _render(pg)
    match = re.search(r'POSTGRES_PASSWORD: "([^"]*)"', out)
    if not match or len(match.group(1)) != 32 or match.group(1) == "cloacina":
        print("error: expected a generated 32-character Postgres password, got: "
              + (match.group(1) if match else "none"), file=sys.stderr)
        sys.exit(1)
    _expect(out, "generated Postgres password", absent=[f":{match.group(1)}@"])

    # Agent drain time (CLOACINA-T-1029): not set by default; set, it reaches
    # the server as CLOACINA_AGENT_DRAIN_SECONDS, the agent's own name
    # (CLOACINA-T-1202).
    out = _render(db + ["--set", "fleet.actuator=kubernetes"])
    _expect(out, "agent drain, default", absent=["CLOACINA_AGENT_DRAIN_SECONDS"])
    out = _render(db + ["--set", "fleet.actuator=kubernetes",
                        "--set", "fleet.agentDrainSeconds=600"])
    _expect(out, "agent drain, set", present=[
        '- name: CLOACINA_AGENT_DRAIN_SECONDS\n              value: "600"',
    ])

    # The server's PodDisruptionBudget, Services, ServiceMonitor and the pod
    # selector of the actuator select the server pods only, not the chart's
    # compiler (CLOACINA-T-1285).
    selector_sets = db + [
        "--set", "compiler.enabled=true",
        "--set", "replicaCount=2",
        "--set", "reactorAffinity.enabled=true",
        "--set", "fleet.actuator=kubernetes",
        "--set", "fleet.compiler.enabled=false",
        "--set", "serviceMonitor.enabled=true",
    ]
    out = _render(selector_sets)
    _check_server_selectors(out)
    _check_service_monitor(out, "cloacina-cloacina-server-metrics")
    out = _render(selector_sets + ["--set", "metrics.enabled=false"])
    _check_service_monitor(out, "cloacina-cloacina-server")

    # Retention, fleet time limits and alert webhook (CLOACINA-T-1039).
    db = "database.url=postgres://u:p@h:5432/d"

    # Defaults: the server's own values; no alert webhook env.
    _template_expect(
        "defaults", [db],
        present=[
            _env("CLOACINA_DATABASE_WAIT_TIMEOUT_S", "60"),
            _env("CLOACINA_RUN_HISTORY_RETENTION_DAYS", "0"),
            _env("CLOACINA_OUTBOX_ACKED_RETENTION_S", "0"),
            _env("CLOACINA_RETENTION_INTERVAL_S", "300"),
            _env("CLOACINA_FLEET_TASK_TIMEOUT_S", "300"),
            _env("CLOACINA_FLEET_TASK_TIMEOUT_MAX_S", "86400"),
        ],
        absent=["CLOACINA_ALERT_WEBHOOK", "CLOACINA_PUBLIC_BASE_URL"],
    )

    # Wait for the database set.
    _template_expect(
        "database wait",
        [db, "server.databaseWaitTimeoutSeconds=0"],
        present=[_env("CLOACINA_DATABASE_WAIT_TIMEOUT_S", "0")],
    )

    # Retention set.
    _template_expect(
        "retention",
        [db, "retention.runHistoryDays=30", "retention.outboxAckedSeconds=600",
         "retention.intervalSeconds=60"],
        present=[
            _env("CLOACINA_RUN_HISTORY_RETENTION_DAYS", "30"),
            _env("CLOACINA_OUTBOX_ACKED_RETENTION_S", "600"),
            _env("CLOACINA_RETENTION_INTERVAL_S", "60"),
        ],
    )

    # Fleet time limits set. The large value must not render as 2e+06.
    _template_expect(
        "fleet time limits",
        [db, "fleetTaskTimeLimits.defaultSeconds=900",
         "fleetTaskTimeLimits.maxSeconds=2000000"],
        present=[
            _env("CLOACINA_FLEET_TASK_TIMEOUT_S", "900"),
            _env("CLOACINA_FLEET_TASK_TIMEOUT_MAX_S", "2000000"),
        ],
    )

    # Alert webhook with a plain URL and the signing secret from a Secret.
    _template_expect(
        "alert webhook",
        [db, "alertWebhook.url=https://alerts.example.com/hook",
         "alertWebhook.events={failed,cancelled}",
         "alertWebhook.timeoutSeconds=5", "alertWebhook.maxAttempts=3",
         "alertWebhook.publicBaseUrl=https://cloacina.example.com",
         "alertWebhook.secretRef.name=cloacina-alerts"],
        present=[
            _env("CLOACINA_ALERT_WEBHOOK_URL", "https://alerts.example.com/hook"),
            _env("CLOACINA_ALERT_WEBHOOK_EVENTS", "failed,cancelled"),
            _env("CLOACINA_ALERT_WEBHOOK_TIMEOUT_S", "5"),
            _env("CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS", "3"),
            _env("CLOACINA_PUBLIC_BASE_URL", "https://cloacina.example.com"),
            _env_from_secret("CLOACINA_ALERT_WEBHOOK_SECRET", "cloacina-alerts", "secret"),
        ],
    )

    # Alert webhook with the URL from a Secret; no signing secret.
    _template_expect(
        "alert webhook, URL from a Secret",
        [db, "alertWebhook.urlSecretRef.name=cloacina-alerts",
         "alertWebhook.urlSecretRef.key=hook-url"],
        present=[
            _env_from_secret("CLOACINA_ALERT_WEBHOOK_URL", "cloacina-alerts", "hook-url"),
            _env("CLOACINA_ALERT_WEBHOOK_EVENTS", "failed"),
            _env("CLOACINA_ALERT_WEBHOOK_TIMEOUT_S", "10"),
            _env("CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS", "8"),
        ],
        absent=["CLOACINA_ALERT_WEBHOOK_SECRET", "CLOACINA_PUBLIC_BASE_URL"],
    )

    # A signing secret with no URL renders nothing: the webhook is off.
    _template_expect(
        "alert webhook off",
        [db, "alertWebhook.secretRef.name=cloacina-alerts"],
        absent=["CLOACINA_ALERT_WEBHOOK"],
    )

    # Variant 4: validateDatabase fail-fast — must error.
    rc = subprocess.run(
        ["helm", "template", "cloacina", str(CHART_DIR)],
        capture_output=True, text=True,
        check=False,
    )
    if rc.returncode == 0:
        print(
            "error: helm template should have failed when no database is configured",
            file=sys.stderr,
        )
        sys.exit(1)
    if "configure exactly one of" not in rc.stderr:
        print(
            "error: expected validateDatabase fail message in stderr, got:\n"
            + rc.stderr,
            file=sys.stderr,
        )
        sys.exit(1)

    # Variant 5 (CLOACINA-T-1075): a database and no fleet choice must error,
    # with a message that names the three values.
    rc = subprocess.run(
        ["helm", "template", "cloacina", str(CHART_DIR),
         "--set", "database.url=postgres://u:p@h:5432/d"],
        capture_output=True, text=True,
        check=False,
    )
    if rc.returncode == 0:
        print(
            "error: helm template should have failed with no fleet choice",
            file=sys.stderr,
        )
        sys.exit(1)
    for value in ("fleet.actuator=kubernetes", "fleet.externalAgents=true",
                  "server.singleTrust=true"):
        if value not in rc.stderr:
            print(
                f"error: expected validateFleet to name `{value}`, got:\n" + rc.stderr,
                file=sys.stderr,
            )
            sys.exit(1)

    # Each fleet choice renders. Single trust is a server flag; the others
    # are not.
    out = _render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "server.singleTrust=true"])
    _expect(out, "single trust", present=['- "--single-trust"'])
    out = _render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.externalAgents=true"])
    _expect(out, "external agents", absent=["--single-trust", "CLOACINA_FLEET_ACTUATOR"])
    out = _render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes"])
    _expect(out, "kubernetes actuator",
            present=[_env("CLOACINA_FLEET_ACTUATOR", "kubernetes"), "kind: ClusterRole"],
            absent=["--single-trust"])
    # CLOACINA-T-1511: the server lists pod events to report a missing pool
    # Secret. Its only verbs on Secrets stay `create` and `patch`: no `get`.
    rbac = _doc(out, "ClusterRole", "cloacina-cloacina-server-fleet")
    _expect(rbac, "fleet RBAC",
            present=['resources: ["events"]\n    verbs: ["list"]',
                     'resources: ["secrets"]\n    verbs: ["create", "patch"]'])
    if len(re.findall(r'resources: \["secrets"\]', rbac)) != 1:
        print("error: helm template (fleet RBAC): more than one rule on secrets",
              file=sys.stderr)
        sys.exit(1)

    # The extra CA bundle of WASM plugins (CLOACINA-T-1398): nothing by
    # default; with a ConfigMap or a Secret the server and the chart's
    # compiler mount it and name it in CLOACINA_EXTRA_CA_BUNDLE; not both.
    ca_base = ["--set", "database.url=postgres://u:p@h:5432/d", "--set", "compiler.enabled=true"]
    out = _render(ca_base)
    _expect(out, "no extra CA bundle", absent=["CLOACINA_EXTRA_CA_BUNDLE", "extra-ca"])
    for kind, ref in (("configMap", "name: private-ca"), ("secret", "secretName: private-ca")):
        out = _render([*ca_base, "--set", f"extraCaBundle.{kind}=private-ca"])
        for deployment in ("cloacina-cloacina-server", "cloacina-cloacina-server-compiler"):
            doc = _doc(out, "Deployment", deployment)
            _expect(doc, f"extra CA bundle from a {kind}, {deployment}", present=[
                _env("CLOACINA_EXTRA_CA_BUNDLE", "/etc/cloacina/extra-ca/ca-bundle.pem"),
                "- name: extra-ca\n              mountPath: /etc/cloacina/extra-ca\n"
                "              readOnly: true",
                ref,
            ])
    rc = subprocess.run(
        ["helm", "template", "cloacina", str(CHART_DIR), *ca_base, "--set", FLEET_CHOICE,
         "--set", "extraCaBundle.configMap=a", "--set", "extraCaBundle.secret=b"],
        capture_output=True, text=True, check=False,
    )
    if rc.returncode == 0 or "not both" not in rc.stderr:
        print("error: server helm template should fail with both extraCaBundle values:\n"
              + rc.stderr, file=sys.stderr)
        sys.exit(1)

    # The build cache sccache (CLOACINA-T-1411): the bucket and the keys of
    # the operator's Secret reach the server; only with single trust, a
    # bucket and a Secret.
    sc_base = ["--set", "database.url=postgres://u:p@h:5432/d",
               "--set", "fleet.actuator=kubernetes",
               "--set", "fleet.compiler.cache.kind=sccache",
               "--set", "fleet.compiler.cache.sccache.bucket=build-cache",
               "--set", "fleet.compiler.cache.sccache.existingSecret=sccache-keys"]
    out = _render([*sc_base, "--set", "server.singleTrust=true",
                   "--set", "fleet.compiler.cache.sccache.endpoint=https://s3.example.com"])
    _expect(out, "sccache", present=[
        _env("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
        _env("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
        _env("CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT", "https://s3.example.com"),
        _env("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "cloacina"),
        _env_from_secret("CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
                         "sccache-keys", "access-key-id"),
        _env_from_secret("CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
                         "sccache-keys", "secret-access-key"),
    ], absent=["CLOACINA_TENANT_COMPILER_SCCACHE_REGION"])
    out = _render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes"])
    _expect(out, "no sccache", absent=["CLOACINA_TENANT_COMPILER_SCCACHE"])
    # CLOACINA-T-1485: the caps of `[metadata.build]` reach the server only
    # when set; with none set the server takes each default as its cap.
    _expect(out, "no build caps", absent=["CLOACINA_TENANT_COMPILER_MAX_CPU",
                                          "CLOACINA_TENANT_COMPILER_MAX_MEMORY",
                                          "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S"])
    out = _render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes",
                   "--set-string", "fleet.compiler.buildCaps.cpuRequest=4",
                   "--set", "fleet.compiler.buildCaps.memoryRequest=12Gi",
                   "--set-string", "fleet.compiler.buildCaps.cpuLimit=8",
                   "--set", "fleet.compiler.buildCaps.memoryLimit=16Gi",
                   "--set", "fleet.compiler.buildCaps.timeoutSeconds=3600"])
    _expect(out, "build caps", present=[
        _env("CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST", "4"),
        _env("CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST", "12Gi"),
        _env("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "8"),
        _env("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16Gi"),
        _env("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "3600"),
    ])
    for label, extra, message in (
        ("no single trust", [], "needs `server.singleTrust=true`"),
        ("no bucket", ["--set", "server.singleTrust=true",
                       "--set", "fleet.compiler.cache.sccache.bucket="],
         "needs `fleet.compiler.cache.sccache.bucket`"),
        ("no Secret", ["--set", "server.singleTrust=true",
                       "--set", "fleet.compiler.cache.sccache.existingSecret="],
         "needs `fleet.compiler.cache.sccache.existingSecret`"),
    ):
        rc = subprocess.run(
            ["helm", "template", "cloacina", str(CHART_DIR), *sc_base, *extra],
            capture_output=True, text=True, check=False,
        )
        if rc.returncode == 0 or message not in rc.stderr:
            print(f"error: server helm template should fail with sccache and {label}:\n"
                  + rc.stderr, file=sys.stderr)
            sys.exit(1)

    # ── cloacina-agent chart (CLOACINA-T-0635) ───────────────────────────
    _run(["helm", "lint", str(AGENT_CHART_DIR)])

    # Agent variant 1: inline API key (renders a Secret).
    _run([
        "helm", "template", "fleet", str(AGENT_CHART_DIR),
        "--set", "server.url=http://cloacina-server:8080",
        "--set", "apiKey=dev-key",
    ], stdout=subprocess.DEVNULL)

    # Agent variant 2: bring-your-own API-key secret.
    _run([
        "helm", "template", "fleet", str(AGENT_CHART_DIR),
        "--set", "server.url=http://cloacina-server:8080",
        "--set", "apiKeySecretRef.name=cloacina-agent-key",
    ], stdout=subprocess.DEVNULL)

    # Agent CA file (CLOACINA-T-1069): none by default; a ConfigMap or a
    # Secret is mounted and named in CLOACINA_AGENT_CA_FILE; not both.
    agent = ["helm", "template", "fleet", str(AGENT_CHART_DIR),
             "--set", "server.url=https://cloacina.example.com",
             "--set", "apiKey=dev-key"]
    print(f"$ {' '.join(agent)}", flush=True)
    out = subprocess.run(agent, check=True, capture_output=True, text=True).stdout
    _expect(out, "agent, no CA", absent=["CLOACINA_AGENT_CA_FILE", "name: ca"])
    for kind, ref in (("configMap", "name: cluster-ca"), ("secret", "secretName: cluster-ca")):
        cmd = agent + ["--set", f"server.ca.{kind}=cluster-ca"]
        print(f"$ {' '.join(cmd)}", flush=True)
        out = subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
        _expect(out, f"agent, CA from a {kind}", present=[
            '- name: CLOACINA_AGENT_CA_FILE\n              value: "/etc/cloacina/ca/ca.crt"',
            "- name: ca\n              mountPath: /etc/cloacina/ca\n              readOnly: true",
            ref,
        ])
    rc = subprocess.run(
        agent + ["--set", "server.ca.configMap=a", "--set", "server.ca.secret=b"],
        capture_output=True, text=True, check=False,
    )
    if rc.returncode == 0 or "not both" not in rc.stderr:
        print("error: agent helm template should fail with both server.ca values:\n"
              + rc.stderr, file=sys.stderr)
        sys.exit(1)

    # The extra CA bundle of WASM plugins (CLOACINA-T-1398): none by default;
    # a ConfigMap or a Secret is mounted and named in CLOACINA_EXTRA_CA_BUNDLE;
    # not both.
    print(f"$ {' '.join(agent)}", flush=True)
    out = subprocess.run(agent, check=True, capture_output=True, text=True).stdout
    _expect(out, "agent, no extra CA bundle", absent=["CLOACINA_EXTRA_CA_BUNDLE", "extra-ca"])
    for kind, ref in (("configMap", "name: private-ca"), ("secret", "secretName: private-ca")):
        cmd = agent + ["--set", f"extraCaBundle.{kind}=private-ca"]
        print(f"$ {' '.join(cmd)}", flush=True)
        out = subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
        _expect(out, f"agent, extra CA bundle from a {kind}", present=[
            _env("CLOACINA_EXTRA_CA_BUNDLE", "/etc/cloacina/extra-ca/ca-bundle.pem"),
            "- name: extra-ca\n              mountPath: /etc/cloacina/extra-ca\n"
            "              readOnly: true",
            ref,
        ])
    rc = subprocess.run(
        agent + ["--set", "extraCaBundle.configMap=a", "--set", "extraCaBundle.secret=b"],
        capture_output=True, text=True, check=False,
    )
    if rc.returncode == 0 or "not both" not in rc.stderr:
        print("error: agent helm template should fail with both extraCaBundle values:\n"
              + rc.stderr, file=sys.stderr)
        sys.exit(1)

    # Agent variant 3: validate fail-fast — must error when unconfigured.
    rc = subprocess.run(
        ["helm", "template", "fleet", str(AGENT_CHART_DIR)],
        capture_output=True, text=True,
        check=False,
    )
    if rc.returncode == 0:
        print(
            "error: agent helm template should have failed with no server.url/api key",
            file=sys.stderr,
        )
        sys.exit(1)
    if "cloacina-agent:" not in rc.stderr:
        print(
            "error: expected cloacina-agent validate message in stderr, got:\n"
            + rc.stderr,
            file=sys.stderr,
        )
        sys.exit(1)

    _check_tenants_file()

    print("\n✓ helm lint + template variants pass (server + agent)")


# The tenants file of the chart (CLOACINA-T-1517): two tenants, pools with
# Secrets, members, a workflow secret and a CPU limit as a YAML number.
TENANTS_VALUES = """\
tenants:
  items:
    - name: payments
      max_agents: 6
      pools:
        default:
          cpu_request: 500m
          secret_env: [payments-shared]
        etl:
          cpu_limit: 2
          secret_files:
            - secret: etl-tls
      members:
        - email: robin@example.com
          role: admin
      workflow_secrets:
        - name: orders-db
          secret: orders-db-credentials
          packages: [orders-etl]
    - name: analytics
"""


def _check_tenants_file():
    """The tenants file of the chart (CLOACINA-T-1517)."""
    mount = ("- name: tenants\n              mountPath: /etc/cloacina/tenants\n"
             "              readOnly: true")
    db = ["--set", "database.url=postgres://u:p@h:5432/d"]
    out = _render(db)
    _expect(out, "no tenants file", absent=["--tenants-file", "name: tenants", "kind: Tenants"])

    with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
        fh.write(TENANTS_VALUES)
        values = fh.name
    try:
        out = _render([*db, "-f", values])
        _expect(out, "tenants.items", present=[
            '- "--tenants-file"\n            - "/etc/cloacina/tenants/tenants.yaml"',
            '- "--tenants-file-poll-s"\n            - "30"',
            mount,
            "configMap:\n            name: cloacina-tenants",
            "apiVersion: cloacina.io/v1\n    kind: Tenants\n    tenants:\n",
            "cpu_limit: 2\n",
        ], absent=["subPath", "checksum/", "allow_empty"])
        _doc(out, "ConfigMap", "cloacina-tenants")

        out = _render([*db, "-f", values, "--set", "tenants.existingConfigMap=argo-tenants",
                       "--set", "tenants.existingConfigMapKey=prod.yaml"])
        _expect(out, "tenants.existingConfigMap", present=[
            '- "/etc/cloacina/tenants/prod.yaml"',
            mount,
            "configMap:\n            name: argo-tenants",
        ], absent=["kind: Tenants", "name: cloacina-tenants", "subPath"])
    finally:
        os.unlink(values)

    out = _render([*db, "--set", "tenants.allowEmpty=true", "--set", "tenants.pollSeconds=90"])
    _expect(out, "tenants.allowEmpty", present=[
        "kind: Tenants\n    allow_empty: true\n    tenants:\n      []",
        '- "--tenants-file-poll-s"\n            - "90"',
    ])

    # values.schema.json refuses an unknown field inside `tenants`.
    for bad in ("tenants.bogus=1", "tenants.items[0].name=a,tenants.items[0].nmae=b",
                "tenants.items[0].name=a,tenants.items[0].members[0].email=x@y.z,"
                "tenants.items[0].members[0].role=owner"):
        cmd = ["helm", "template", "cloacina", str(CHART_DIR), "--set", FLEET_CHOICE,
               "--set", "database.url=postgres://u:p@h:5432/d", "--set", bad]
        rc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if rc.returncode == 0 or "schema" not in rc.stderr:
            print(f"error: the values schema should refuse {bad}:\n{rc.stderr}",
                  file=sys.stderr)
            sys.exit(1)


# ---------------------------------------------------------------------------
# helm docs  (CLOACINA-T-1273)
# ---------------------------------------------------------------------------

# The helm-docs release the READMEs are written with. CI installs the same
# release (the "Repository Checks" job of .github/workflows/ci.yml); another
# release can write a different table.
HELM_DOCS_VERSION = "1.14.2"
DOC_CHARTS = (CHART_DIR, AGENT_CHART_DIR)


def _helm_docs(search_root: Path, charts) -> None:
    """Run helm-docs on `charts`, each a chart folder under `search_root`."""
    _run([
        "helm-docs",
        "--chart-search-root", str(search_root),
        "--chart-to-generate", ",".join(str(c) for c in charts),
        "--sort-values-order", "file",
        "--skip-version-footer",
        "--log-level", "warning",
    ])


@helm()
@angreal.command(
    name="docs",
    about="write each chart's README.md from its README.md.gotmpl and values.yaml (helm-docs)",
    when_to_use=["after changing a values.yaml comment or a README.md.gotmpl", "CI (with --check)"],
    when_not_to_use=["editing README.md by hand: edit README.md.gotmpl or values.yaml"],
)
@angreal.argument(name="check", long="check", is_flag=True, takes_value=False,
                  help="write nothing; fail when a README.md differs from what helm-docs writes")
def helm_docs(check=False):
    """Write charts/cloacina-server/README.md and charts/cloacina-agent/README.md.

    helm-docs fills the values table from the `# --` comments of values.yaml
    into README.md.gotmpl. With --check the charts are copied to a temporary
    folder, helm-docs runs there, and the task fails when a README.md of the
    repository differs.
    """
    _check_tool(
        "helm-docs",
        f"install helm-docs {HELM_DOCS_VERSION} from "
        "https://github.com/norwoodj/helm-docs/releases",
    )
    found = subprocess.run(["helm-docs", "--version"], check=True,
                           capture_output=True, text=True).stdout.strip()
    if not found.endswith(f" {HELM_DOCS_VERSION}"):
        print(f"error: helm-docs {HELM_DOCS_VERSION} is needed; found: {found}",
              file=sys.stderr)
        sys.exit(2)

    if not check:
        _helm_docs(PROJECT_ROOT / "charts", DOC_CHARTS)
        print("\n✓ chart READMEs written")
        return

    stale = []
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        copies = []
        for chart in DOC_CHARTS:
            copy = root / chart.name
            shutil.copytree(chart, copy)
            copies.append(copy)
        _helm_docs(root, copies)
        for chart, copy in zip(DOC_CHARTS, copies):
            want = (copy / "README.md").read_text()
            have = (chart / "README.md").read_text()
            if want != have:
                stale.append(chart / "README.md")
    if stale:
        for path in stale:
            print(f"error: {path.relative_to(PROJECT_ROOT)} differs from what "
                  "helm-docs writes", file=sys.stderr)
        print("hint: run `angreal helm docs` and commit the READMEs", file=sys.stderr)
        sys.exit(1)
    print("\n✓ chart READMEs match values.yaml and README.md.gotmpl")


# ---------------------------------------------------------------------------
# helm test  (slow, end-to-end via kind)
# ---------------------------------------------------------------------------

def _kind_cluster_name() -> str:
    # Short suffix keeps repeated invocations from colliding.
    return f"cloacina-helm-{uuid.uuid4().hex[:6]}"


def _wait_rollout(deploy_name: str, namespace: str, timeout: str = "5m") -> None:
    _run([
        "kubectl", "rollout", "status",
        f"deployment/{deploy_name}",
        "-n", namespace,
        f"--timeout={timeout}",
    ])


def _kubectl_get_health(namespace: str, service: str) -> bool:
    """Run a curl pod against the service and check /health → 200."""
    cmd = [
        "kubectl", "run", f"healthcheck-{uuid.uuid4().hex[:4]}",
        "-n", namespace,
        # CLOACINA-T-1069: the release lists this label in
        # server.networkPolicy.from.
        "--labels=cloacina-e2e-client=true",
        "--rm", "--restart=Never", "-i",
        "--image=curlimages/curl:8.10.1",
        "--",
        "curl", "-fsSL", "-o", "/dev/null", "-w", "%{http_code}",
        f"http://{service}:8080/health",
    ]
    print(f"$ {' '.join(cmd)}", flush=True)
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    print(proc.stdout)
    print(proc.stderr, file=sys.stderr)
    if proc.returncode != 0:
        return False
    # The HTTP code is on the last line of stdout; curlimages sometimes
    # interleaves with pod-cleanup chatter, so search for "200".
    return "200" in proc.stdout


@helm()
@angreal.command(
    name="test",
    about="end-to-end helm chart install on a kind cluster + /health curl",
)
def helm_test():
    _check_tool("docker", "install Docker Desktop or colima")
    _check_tool("kind", "sudo port install kind  # or brew install kind")
    _check_tool("kubectl", "sudo port install kubectl")
    _check_tool("helm", "sudo port install kubernetes-helm")

    cluster = _kind_cluster_name()
    kubeconfig = Path(os.environ.get("KUBECONFIG", str(Path.home() / ".kube" / "config")))
    print(f"\n=== cloacina-server helm e2e ({cluster}) ===\n")

    try:
        # Step 1: build the image.
        print("\n--- 1. Build cloacina-server image (this may take a while) ---\n")
        _run([
            "docker", "build",
            "-t", IMAGE_TAG,
            "-f", str(PROJECT_ROOT / "Dockerfile"),
            str(PROJECT_ROOT),
        ])

        # Step 2: kind cluster.
        print("\n--- 2. Create kind cluster ---\n")
        _run(["kind", "create", "cluster", "--name", cluster, "--wait", "120s"])

        # Step 3: load image.
        print("\n--- 3. Load image into kind ---\n")
        _run(["kind", "load", "docker-image", IMAGE_TAG, "--name", cluster])

        # Step 4: helm dependency update (vendor Bitnami postgres).
        print("\n--- 4. helm dependency update ---\n")
        _run(["helm", "dependency", "update", str(CHART_DIR)])

        # Step 5: install the chart.
        print("\n--- 5. helm install (bundled postgres) ---\n")
        password = uuid.uuid4().hex
        _run([
            "helm", "install", RELEASE_NAME, str(CHART_DIR),
            "--namespace", NAMESPACE, "--create-namespace",
            "--set", f"image.repository={IMAGE_TAG.split(':')[0]}",
            "--set", f"image.tag={IMAGE_TAG.split(':')[1]}",
            "--set", "image.pullPolicy=Never",  # use loaded image, never pull
            # CLOACINA-T-1069: the /health check pod reaches the API port.
            "--set-string",
            "server.networkPolicy.from[0].podSelector.matchLabels.cloacina-e2e-client=true",
            "--set", "postgresql.enabled=true",
            "--set", f"postgresql.auth.password={password}",
            # CLOACINA-T-1075: the install must say where tasks run; this
            # test checks /health only and runs no agent.
            "--set", FLEET_CHOICE,
            "--wait", "--timeout=8m",
        ])

        # Step 6: rollout + health probe.
        print("\n--- 6. Verify pod ready + /health ---\n")
        _wait_rollout(f"{RELEASE_NAME}-cloacina-server", NAMESPACE, timeout="5m")
        # Settle a beat so probes pass at least once.
        time.sleep(3)
        ok = _kubectl_get_health(NAMESPACE, f"{RELEASE_NAME}-cloacina-server")
        if not ok:
            # Dump diagnostics before failing.
            _run(["kubectl", "get", "pods", "-n", NAMESPACE], check=False)
            _run([
                "kubectl", "logs",
                "-l", f"app.kubernetes.io/instance={RELEASE_NAME}",
                "-n", NAMESPACE, "--tail=200",
            ], check=False)
            print("\n✗ /health did not return 200", file=sys.stderr)
            sys.exit(1)

        print("\n✓ chart installed, pod ready, /health = 200")

    finally:
        # Always tear the cluster down — leftovers eat host resources fast.
        print(f"\n--- cleanup: kind delete cluster {cluster} ---\n")
        _run(["kind", "delete", "cluster", "--name", cluster], check=False)
        _ = kubeconfig  # keep linter quiet


# ---------------------------------------------------------------------------
# helm fleet  (slow, end-to-end containerized fleet via kind) — CLOACINA-T-0637
# ---------------------------------------------------------------------------

FLEET_RELEASE = "fleet-e2e"
FLEET_NS = "cloacina-fleet-e2e"
FLEET_BOOTSTRAP_KEY = "fleet-e2e-bootstrap-key"
FLEET_AGENT_REPLICAS = 2
FLEET_FWD_PORT = 18090

SERVER_IMG = "cloacina-server:fleet-e2e"
AGENT_IMG = "cloacina-agent:fleet-e2e"
COMPILER_IMG = "cloacina-compiler:fleet-e2e"

# In-container path where the compiler image bakes the cloacina workspace; the
# uploaded package's `__WORKSPACE__` path-deps are rewritten to this so they
# resolve against the baked source. Must match docker/Dockerfile.compiler.
COMPILER_WORKSPACE = "/workspace"


def _compiler_manifest() -> str:
    db = f"postgres://cloacina:cloacina@{FLEET_RELEASE}-postgresql:5432/cloacina"
    return f"""
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cloacina-compiler
  namespace: {FLEET_NS}
  labels:
    app: cloacina-compiler
spec:
  replicas: 1
  selector:
    matchLabels:
      app: cloacina-compiler
  template:
    metadata:
      labels:
        app: cloacina-compiler
    spec:
      containers:
        - name: compiler
          image: {COMPILER_IMG}
          imagePullPolicy: Never
          args:
            - "--bind"
            - "0.0.0.0:9000"
            - "--poll-interval-ms"
            - "500"
            - "--verbose"
            # Tell the compiler the shared target dir explicitly. The image
            # bakes ENV CARGO_TARGET_DIR=/workspace/target so the warm cache
            # (cloacina + ~100 deps from the image build) is reused — BUT the
            # compiler only knows where cargo *writes* the cdylib if it owns
            # the dir via this flag. Without it, config.cargo_target_dir is
            # None and post-build discovery looks in the package-local
            # `target/release` while cargo (inheriting the env) wrote to
            # /workspace/target/release → "expected lib...so in .../target/
            # release" (build.rs:411-418, 531-536). Flag == env keeps both
            # sides pointed at the same dir.
            - "--cargo-target-dir"
            - "/workspace/target"
            # `--cargo-flags-replace=<v>` (equals form) — clap won't take a
            # hyphen-led value in the two-token form, so the `=` assigns
            # verbatim. This is the explicit FULL OVERRIDE of the default
            # `build --release --lib --frozen --offline` list (T-0918),
            # dropping the offline posture for the in-cluster online build
            # (kind pods have egress). Plain `--cargo-flag` appends instead.
            - "--cargo-flags-replace=build"
            - "--cargo-flags-replace=--release"
            - "--cargo-flags-replace=--lib"
          env:
            - name: DATABASE_URL
              value: "{db}"
          ports:
            - containerPort: 9000
          readinessProbe:
            httpGet:
              path: /health
              port: 9000
            initialDelaySeconds: 3
            periodSeconds: 3
"""


def _agent_manifest() -> str:
    server_url = f"http://{FLEET_RELEASE}-cloacina-server:8080"
    return f"""
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cloacina-agent
  namespace: {FLEET_NS}
  labels:
    app: cloacina-agent
spec:
  replicas: {FLEET_AGENT_REPLICAS}
  selector:
    matchLabels:
      app: cloacina-agent
  template:
    metadata:
      labels:
        app: cloacina-agent
    spec:
      containers:
        - name: agent
          image: {AGENT_IMG}
          imagePullPolicy: Never
          args:
            - "--max-concurrency"
            - "2"
          env:
            - name: CLOACINA_SERVER
              value: "{server_url}"
            - name: CLOACINA_API_KEY
              valueFrom:
                secretKeyRef:
                  name: fleet-bootstrap
                  key: key
"""


def _kubectl_apply_stdin(manifest: str) -> None:
    print("$ kubectl apply -f - <<manifest", flush=True)
    subprocess.run(
        ["kubectl", "apply", "-f", "-"],
        input=manifest, text=True, check=True,
    )


def _ctl(home: Path, *args, check=True):
    """cloacinactl against the port-forwarded server."""
    cmd = ["target/debug/cloacinactl", "--home", str(home), *args]
    proc = subprocess.run(cmd, cwd=PROJECT_ROOT, capture_output=True, text=True, check=False)
    if check and proc.returncode != 0:
        raise AssertionError(
            f"{' '.join(cmd)} exited {proc.returncode}\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc.returncode, proc.stdout, proc.stderr


def _stage_fleet_fixture(dest: Path, fixture: str = "compiler-happy-rust") -> Path:
    """Copy examples/fixtures/<fixture> and rewrite __WORKSPACE__ to the compiler
    image's baked workspace path so the in-cluster compiler resolves the cloacina
    path-deps."""
    import shutil as _sh
    src = PROJECT_ROOT / "examples" / "fixtures" / fixture
    out = dest / fixture
    if out.exists():
        _sh.rmtree(out)
    (out / "src").mkdir(parents=True)
    for rel in ("package.toml", "Cargo.toml", "build.rs", "src/lib.rs"):
        text = (src / rel).read_text().replace("__WORKSPACE__", COMPILER_WORKSPACE)
        (out / rel).write_text(text)
    return out


def _upload_and_compile(home: Path, fixture: str, timeout_s: float = 900.0) -> str:
    """Stage → pack → upload → poll build_status=success for a fixture. Returns
    the package id. Dumps build_error + compiler logs before raising on failure."""
    import json as _json
    staged = _stage_fleet_fixture(home, fixture)
    archive = home / f"{fixture}.cloacina"
    _ctl(home, "package", "pack", str(staged), "--out", str(archive))
    _, out, _ = _ctl(home, "package", "upload", str(archive))
    pkg_id = out.strip().splitlines()[-1].strip()
    assert len(pkg_id) >= 32, f"no package id from upload of {fixture}: {out!r}"
    deadline = time.time() + timeout_s
    last_body = {}
    while time.time() < deadline:
        _, out, _ = _ctl(home, "-o", "json", "package", "inspect", pkg_id, check=False)
        try:
            last_body = _json.loads(out)
            status = last_body.get("build_status")
        except Exception:
            status = None
        if status == "success":
            return pkg_id
        if status == "failed":
            print(f"\n===== BUILD FAILED ({fixture}) — package inspect =====", flush=True)
            print(_json.dumps(last_body, indent=2), flush=True)
            _dump_diag("cloacina-compiler", "app=cloacina-compiler")
            raise AssertionError(
                f"compiler build failed for {fixture} ({pkg_id}): "
                f"{last_body.get('build_error') or '(no build_error field)'}"
            )
        time.sleep(5)
    raise AssertionError(f"build of {fixture} never succeeded within {timeout_s}s")


def _agent_pods() -> list:
    """Names of LIVE cloacina-agent pods — Running and not Terminating. A
    scaled-down pod stays in the list (phase=Running + deletionTimestamp) for
    its grace period, so filter those out to avoid counting a dying pod."""
    import json as _json
    out = subprocess.run(
        ["kubectl", "get", "pods", "-l", "app=cloacina-agent", "-n", FLEET_NS, "-o", "json"],
        capture_output=True, text=True, check=True,
    ).stdout
    try:
        items = _json.loads(out).get("items", [])
    except Exception:
        return []
    live = []
    for p in items:
        meta, st = p.get("metadata", {}), p.get("status", {})
        if meta.get("deletionTimestamp"):
            continue  # terminating
        if st.get("phase") == "Running":
            live.append(meta.get("name"))
    return live


def _wait_agent_pods(n: int, timeout_s: float = 90.0) -> list:
    """Poll until exactly n live agent pods are present; returns their names."""
    deadline = time.time() + timeout_s
    pods = []
    while time.time() < deadline:
        pods = _agent_pods()
        if len(pods) == n:
            return pods
        time.sleep(3)
    raise AssertionError(f"expected {n} live agent pods within {timeout_s}s; last: {pods}")


def _server_logs() -> str:
    proc = subprocess.run(
        ["kubectl", "logs", f"deploy/{FLEET_RELEASE}-cloacina-server",
         "-n", FLEET_NS, "--tail=400"],
        capture_output=True, text=True,
        check=False,
    )
    return proc.stdout + proc.stderr


def _pod_logs(pod: str, tail: int = 200) -> str:
    proc = subprocess.run(
        ["kubectl", "logs", pod, "-n", FLEET_NS, f"--tail={tail}"],
        capture_output=True, text=True,
        check=False,
    )
    return proc.stdout + proc.stderr


def _dump_diag(deploy: str, label: str) -> None:
    """Dump deployment + pod state and logs for a failing component. Called
    before the finally-block teardown so a rollout timeout isn't a black box
    (the cluster is deleted on exit, taking the pod logs with it)."""
    print(f"\n===== DIAGNOSTICS: {deploy} (-l {label}) =====", flush=True)
    subprocess.run(["kubectl", "get", "pods", "-l", label, "-n", FLEET_NS, "-o", "wide"], check=False)
    subprocess.run(["kubectl", "describe", "deploy", deploy, "-n", FLEET_NS], check=False)
    subprocess.run(["kubectl", "describe", "pods", "-l", label, "-n", FLEET_NS], check=False)
    print("----- current logs -----", flush=True)
    subprocess.run(["kubectl", "logs", "-l", label, "-n", FLEET_NS,
                    "--tail=200", "--all-containers=true"], check=False)
    print("----- previous logs (if the container restarted) -----", flush=True)
    subprocess.run(["kubectl", "logs", "-l", label, "-n", FLEET_NS,
                    "--tail=200", "--all-containers=true", "--previous"], check=False)
    print(f"===== END DIAGNOSTICS: {deploy} =====\n", flush=True)


def _wait_rollout_or_dump(deploy: str, label: str, timeout: str = "5m") -> None:
    """_wait_rollout, but on timeout dump pod diagnostics before re-raising."""
    try:
        _wait_rollout(deploy, FLEET_NS, timeout=timeout)
    except subprocess.CalledProcessError:
        _dump_diag(deploy, label)
        raise


def _run_workflow(home: Path, workflow: str, timeout_s: float = 120.0,
                  context: str | None = None) -> str:
    """Trigger `workflow run` via cloacinactl, retrying until the reconciler
    has loaded the workflow into the registry. Returns the execution id.
    `context`, if given, is a path to a JSON context file (`--context`).

    The package builds and then loads, so the first runs may fail with 404
    `workflow_not_found` / `workflow_not_loaded` until that lands.

    `workflow run` prints the BARE execution_id via `println!` (workflow/
    mod.rs:102) — a plain UUID line, NOT a JSON object, even under `-o json`.
    So parse JSON first (in case that ever changes), then fall back to the
    last non-empty output line. Mirrors the host e2e `_poll_run_workflow`."""
    import json as _json
    extra = ("--context", context) if context else ()
    deadline = time.time() + timeout_s
    last = ""
    while time.time() < deadline:
        code, out, err = _ctl(home, "-o", "json", "workflow", "run", workflow, *extra, check=False)
        if code == 0:
            exec_id = None
            try:
                exec_id = _json.loads(out).get("execution_id")
            except Exception:
                exec_id = None
            if not exec_id and out.strip():
                tail = out.strip().splitlines()[-1].strip()
                if len(tail) >= 32:
                    exec_id = tail
            if exec_id and len(exec_id) >= 32:
                return exec_id
        last = (err.strip() or out.strip())
        time.sleep(2)
    raise AssertionError(f"workflow run {workflow} never succeeded in {timeout_s}s; last: {last}")


def _exec_status(home: Path, exec_id: str):
    """One-shot `execution status` → the status string (or None if unparsable)."""
    import json as _json
    _, out, _ = _ctl(home, "-o", "json", "execution", "status", exec_id, check=False)
    try:
        return _json.loads(out).get("status")
    except Exception:
        return None


def _wait_exec(home: Path, exec_id: str, timeout_s: float = 120.0):
    """Poll `execution status` until terminal; returns the last status seen."""
    deadline = time.time() + timeout_s
    status = None
    while time.time() < deadline:
        status = _exec_status(home, exec_id)
        if status in ("Completed", "Failed", "Cancelled"):
            return status
        time.sleep(2)
    return status


@helm()
@angreal.command(
    name="fleet",
    about="end-to-end containerized fleet on kind (server + compiler + N agents, in-flight reclaim)",
    when_to_use=[
        "validating the execution-agent fleet in a real k8s topology",
        "confirming compiler->agent->reconcile closes in-cluster",
        "proving dead-agent in-flight reclaim (kill the executing agent)",
    ],
    when_not_to_use=["unit testing", "running without docker/kind"],
)
def helm_fleet():
    _check_tool("docker", "install Docker Desktop or colima")
    _check_tool("kind", "sudo port install kind  # or brew install kind")
    _check_tool("kubectl", "sudo port install kubectl")
    _check_tool("helm", "sudo port install kubernetes-helm")

    cluster = _kind_cluster_name()
    print(f"\n=== cloacina fleet e2e ({cluster}) ===\n")

    fwd = None
    home = Path(tempfile.mkdtemp(prefix="fleet-k8s-"))
    try:
        # 1. Build cloacinactl (host driver) + the three images.
        print("\n--- 1. Build cloacinactl + server/agent/compiler images ---\n")
        _run(["cargo", "build", "-p", "cloacinactl"], cwd=PROJECT_ROOT)
        _run(["docker", "build", "-t", SERVER_IMG, "-f", str(PROJECT_ROOT / "Dockerfile"), str(PROJECT_ROOT)])
        _run(["docker", "build", "-t", AGENT_IMG, "-f", str(PROJECT_ROOT / "docker" / "Dockerfile.agent"), str(PROJECT_ROOT)])
        _run(["docker", "build", "-t", COMPILER_IMG, "-f", str(PROJECT_ROOT / "docker" / "Dockerfile.compiler"), str(PROJECT_ROOT)])

        # 2. Cluster + load all three images.
        print("\n--- 2. kind cluster + load images ---\n")
        _run(["kind", "create", "cluster", "--name", cluster, "--wait", "120s"])
        for img in (SERVER_IMG, AGENT_IMG, COMPILER_IMG):
            _run(["kind", "load", "docker-image", img, "--name", cluster])

        # 3. Namespace + bootstrap-key secret (shared by server + agents + ctl).
        print("\n--- 3. namespace + bootstrap secret ---\n")
        _run(["kubectl", "create", "namespace", FLEET_NS])
        _run([
            "kubectl", "create", "secret", "generic", "fleet-bootstrap",
            "-n", FLEET_NS, f"--from-literal=key={FLEET_BOOTSTRAP_KEY}",
        ])

        # 4. Install the server chart: bundled postgres, fleet executor, known key.
        print("\n--- 4. helm install server (default executor = fleet) ---\n")
        _run(["helm", "dependency", "update", str(CHART_DIR)])
        values = home / "server-values.yaml"
        values.write_text(
            "image:\n"
            f"  repository: {SERVER_IMG.split(':')[0]}\n"
            f"  tag: {SERVER_IMG.split(':')[1]}\n"
            "  pullPolicy: Never\n"
            "postgresql:\n"
            "  enabled: true\n"
            "  auth:\n"
            "    username: cloacina\n"
            "    password: cloacina\n"
            "    database: cloacina\n"
            # CLOACINA-T-1069: bundled Postgres is closed to other pods; the
            # compiler of this test is one of them.
            "  networkPolicy:\n"
            "    from:\n"
            "      - podSelector:\n"
            "          matchLabels:\n"
            "            app: cloacina-compiler\n"
            "apiKeySecretRef:\n"
            "  name: fleet-bootstrap\n"
            "  key: key\n"
            # CLOACINA-T-1075: this test deploys its own agents.
            "fleet:\n"
            "  externalAgents: true\n"
            "server:\n"
            "  extraEnv:\n"
            "    - name: CLOACINA_DEFAULT_EXECUTOR\n"
            '      value: "fleet"\n'
            # Aggressive liveness (CLOACINA-T-0639) so the reclaim step doesn't
            # wait the default 45-60s: dead-after = 5s x 2 = 10s. Also exercises
            # the new --agent-heartbeat-interval-s / --agent-liveness-misses
            # config end-to-end.
            "    - name: CLOACINA_AGENT_HEARTBEAT_INTERVAL_S\n"
            '      value: "5"\n'
            "    - name: CLOACINA_AGENT_LIVENESS_MISSES\n"
            '      value: "2"\n'
            # CLOACINA-T-1069: the API port is closed to other pods; the
            # agents of this test are one of them.
            "  networkPolicy:\n"
            "    from:\n"
            "      - podSelector:\n"
            "          matchLabels:\n"
            "            app: cloacina-agent\n"
        )
        _run([
            "helm", "install", FLEET_RELEASE, str(CHART_DIR),
            "--namespace", FLEET_NS,
            "-f", str(values),
            "--wait", "--timeout=8m",
        ])
        _wait_rollout(f"{FLEET_RELEASE}-cloacina-server", FLEET_NS, timeout="5m")

        # 5. Compiler + agents (after server migrated the DB + is ready).
        print("\n--- 5. deploy compiler + agents ---\n")
        _kubectl_apply_stdin(_compiler_manifest())
        _wait_rollout_or_dump("cloacina-compiler", "app=cloacina-compiler", timeout="5m")
        _kubectl_apply_stdin(_agent_manifest())
        _wait_rollout_or_dump("cloacina-agent", "app=cloacina-agent", timeout="3m")

        # 6. Port-forward the server so host cloacinactl can drive it.
        print("\n--- 6. port-forward + configure cloacinactl ---\n")
        fwd = subprocess.Popen(
            ["kubectl", "port-forward", f"svc/{FLEET_RELEASE}-cloacina-server",
             f"{FLEET_FWD_PORT}:8080", "-n", FLEET_NS],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        time.sleep(4)
        base = f"http://127.0.0.1:{FLEET_FWD_PORT}"
        _ctl(home, "config", "profile", "set", "local", base,
             "--api-key", FLEET_BOOTSTRAP_KEY, "--default")

        # 7. Upload + compile both fixtures (rewritten to the compiler's baked
        # workspace path). The cold build pulls ~100 deps; warm cache → ~15s.
        print("\n--- 7. upload + compile workflows (cold build can take minutes) ---\n")
        _upload_and_compile(home, "compiler-happy-rust")
        print("  ok: compiler-happy-rust compiled in-cluster")
        _upload_and_compile(home, "fleet-slow-rust")
        print("  ok: fleet-slow-rust compiled in-cluster")

        # 8. Happy path — workflow runs on an agent and reconciles (multi-agent:
        # FLEET_AGENT_REPLICAS agents are up).
        print("\n--- 8. run workflow on the fleet (happy path) ---\n")
        exec_id = _run_workflow(home, "compiler_happy_workflow")
        print(f"  triggered execution: {exec_id}")
        status = _wait_exec(home, exec_id)
        if status != "Completed":
            print(_server_logs())
            raise AssertionError(f"fleet execution ended {status!r}, expected Completed")
        if "agent reported result" not in _server_logs():
            print(_server_logs())
            raise AssertionError("no 'agent reported result' in server log — task did not run on the fleet")
        print("  ok: workflow executed on an agent + reconciled (Completed)")

        # 9. True in-flight reclaim (CLOACINA-T-0638). Run a long task on the fleet,
        # find which agent ACTUALLY executes it, kill that pod, and assert the
        # server reclaims the orphaned in-flight work onto a surviving agent
        # where it completes.
        #
        # Both agents stay live (no scale-down): scaling down races the server's
        # agent registry, which lags k8s pod termination by the heartbeat
        # timeout, so the fleet executor can still dispatch to the dying pod. We
        # identify the executor instead — the agent logs the slow package's
        # cdylib registration when it dlopens it to run — and the OTHER agent is
        # a genuinely-live survivor for the reclaim to land on.
        print("\n--- 9. in-flight reclaim: kill the executing agent ---\n")
        # With the aggressive liveness config above (dead-after ~10s), detection
        # is fast, so the re-run dominates; 45s leaves comfortable margin between
        # the kill (~10-15s in) and the agent finishing on its own.
        SLEEP_SECONDS = 45
        agents = _wait_agent_pods(FLEET_AGENT_REPLICAS)
        assert len(agents) >= 2, f"need >=2 live agents for reclaim, got {agents}"
        print(f"  live agents: {agents}")

        # Pass the sleep duration via --context (a JSON file; inline isn't supported).
        ctx_file = home / "slow-context.json"
        ctx_file.write_text(f'{{"sleep_seconds": {SLEEP_SECONDS}}}')
        exec_id = _run_workflow(home, "fleet_slow_workflow", context=str(ctx_file))
        print(f"  triggered slow execution: {exec_id}")

        # Identify the executor: the pod whose log shows it loaded fleet-slow-rust
        # (only the agent that claimed the work receives + dlopens the cdylib).
        # A fleet workflow execution stays "Pending" while running, so the pod log
        # is the reliable "this agent is executing it" signal.
        deadline = time.time() + 90
        executor = None
        while time.time() < deadline and not executor:
            st = _exec_status(home, exec_id)
            if st in ("Completed", "Failed", "Cancelled"):
                _, body, _ = _ctl(home, "-o", "json", "execution", "status", exec_id, check=False)
                print(f"\n===== SLOW TASK {st} BEFORE KILL — execution status =====", flush=True)
                print(body, flush=True)
                _dump_diag("cloacina-agent", "app=cloacina-agent")
                print(_server_logs(), flush=True)
                raise AssertionError(
                    f"slow task reached {st} before the executing agent could be killed "
                    "(expected it to still be running) — see diagnostics above"
                )
            for pod in _agent_pods():
                if "fleet-slow-rust" in _pod_logs(pod):
                    executor = pod
                    break
            if not executor:
                time.sleep(2)
        if not executor:
            _dump_diag("cloacina-agent", "app=cloacina-agent")
            print(_server_logs(), flush=True)
            raise AssertionError(
                "no agent picked up the slow task within 90s (no 'fleet-slow-rust' in any "
                "agent log) — dispatch may be stuck; see diagnostics above"
            )
        survivors = [p for p in _agent_pods() if p != executor]
        assert survivors, f"no surviving agent to reclaim onto (agents={_agent_pods()})"
        print(f"  slow task is executing on {executor}; survivor(s): {survivors}")

        # Regression guard for the observability fix: the fleet executor marks the
        # workflow execution Running on dispatch (it used to read Pending the whole
        # run). It's executing now, so status must be Running.
        deadline = time.time() + 10
        while time.time() < deadline and _exec_status(home, exec_id) != "Running":
            time.sleep(1)
        st = _exec_status(home, exec_id)
        assert st == "Running", (
            f"expected execution status Running while the agent runs it, got {st!r} "
            "— fleet 'mark execution Running on dispatch' may have regressed"
        )
        print("  execution status is Running while in flight (observability fix OK)")

        # Kill the executing agent. k8s will spin up a replacement, but the
        # already-live survivor is what the reclaim targets.
        kill_t = time.time()
        _run(["kubectl", "delete", "pod", executor, "-n", FLEET_NS, "--wait=false"])
        print(f"  killed executing agent {executor}; waiting for reclaim "
              f"(~detect 10-20s + {SLEEP_SECONDS}s re-run)")

        # Reclaim: the agent sweeper marks the killed agent dead (~10-20s with
        # the aggressive 5s×2 liveness config + the pod's SIGTERM grace), then
        # reassigns its
        # in-flight outbox row to a live agent which re-runs the slow task from
        # scratch and reports → the original rendezvous wakes → Completed.
        status = _wait_exec(home, exec_id, timeout_s=300.0)
        reclaim_secs = time.time() - kill_t
        logs = _server_logs()
        if status != "Completed":
            print(logs)
            raise AssertionError(f"post-reclaim execution ended {status!r}, expected Completed")
        if "reclaimed dead agent's in-flight work" not in logs:
            print(logs)
            raise AssertionError(
                "execution completed but server never logged the reclaim — the task may "
                "have completed on the executor before the kill (timing), not via reclaim"
            )
        # The slow path is the fleet rendezvous timing out at 300s then retrying.
        # We completed under 300s (or _wait_exec would have failed), but surface
        # it explicitly so a regression toward the timeout fallback is visible.
        if "agent result wait exceeded server-side timeout" in logs:
            print("  WARNING: a fleet rendezvous hit the 300s timeout fallback — "
                  "reclaim re-push may not be reaching the rendezvous promptly; investigate")
        print(f"  ok: in-flight work reclaimed onto a survivor — execution Completed "
              f"in {reclaim_secs:.0f}s after kill "
              f"(~detect + {SLEEP_SECONDS}s re-run; well under the 300s rendezvous ceiling)")

        print("\n✓ containerized fleet e2e passed (kind): happy path + in-flight reclaim")

    finally:
        if fwd is not None and fwd.poll() is None:
            fwd.terminate()
        print(f"\n--- cleanup: kind delete cluster {cluster} ---\n")
        _run(["kind", "delete", "cluster", "--name", cluster], check=False)
