"""Render the server chart with `helm template`, and check what it holds."""

import re
import subprocess
import sys

from harness.k3s import CHART_DIR
from harness.paths import REPO_ROOT

AGENT_CHART_DIR = REPO_ROOT / "charts" / "cloacina-agent"

# CLOACINA-T-1075: the server chart renders only when the install says where
# tenant tasks run. Renders that do not test that choice use external agents.
FLEET_CHOICE = "fleet.externalAgents=true"
_FLEET_KEYS = ("fleet.actuator=", "fleet.externalAgents=", "server.singleTrust=")


def with_fleet_choice(sets):
    """`sets` (a list of `key=value`), with `FLEET_CHOICE` unless it makes one."""
    if any(s.startswith(_FLEET_KEYS) for s in sets):
        return list(sets)
    return [*sets, FLEET_CHOICE]


def template_expect(label, sets, present=(), absent=()):
    """Render the server chart and check the output for lines.

    `present`: each string must be in the output. `absent`: none may be.
    """
    cmd = ["helm", "template", "cloacina", str(CHART_DIR)]
    for item in with_fleet_choice(sets):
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


def env_entry(name, value):
    """The two lines of a plain env entry, as helm renders them."""
    return f'- name: {name}\n              value: "{value}"'


def env_from_secret(name, secret, key):
    """The lines of an env entry that reads a key of a Secret."""
    return (
        f"- name: {name}\n"
        "              valueFrom:\n"
        "                secretKeyRef:\n"
        f"                  name: {secret}\n"
        f"                  key: {key}"
    )


def render(args):
    """`helm template` of the server chart with `args`; return the manifests.

    A fleet choice is added unless `args` makes one (CLOACINA-T-1075).
    """
    sets = [args[i + 1] for i, a in enumerate(args[:-1]) if a in ("--set", "--set-string")]
    extra = [] if any(s.startswith(_FLEET_KEYS) for s in sets) else ["--set", FLEET_CHOICE]
    cmd = ["helm", "template", "cloacina", str(CHART_DIR), *args, *extra]
    print(f"$ {' '.join(cmd)}", flush=True)
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def expect(text, what, present=(), absent=()):
    """Exit 1 unless each `present` string is in `text` and no `absent` one is."""
    problems = [f"missing: {p!r}" for p in present if p not in text]
    problems += [f"not expected: {a!r}" for a in absent if a in text]
    if problems:
        print(f"error: helm template ({what}):\n  " + "\n  ".join(problems),
              file=sys.stderr)
        sys.exit(1)


def manifest(text, kind, name):
    """The rendered document of `kind` named `name`; exit 1 if none."""
    for doc in text.split("\n---\n"):
        if (re.search(rf"^kind: {kind}$", doc, re.M)
                and re.search(rf"^  name: {re.escape(name)}$", doc, re.M)):
            return doc
    print(f"error: helm template: no {kind} named {name}", file=sys.stderr)
    sys.exit(1)


def render_map(doc, path):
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


def check_server_selectors(out):
    """The objects that mean the server pods select the server pods and not
    the chart's compiler pods (CLOACINA-T-1285). `out` is a render with the
    chart's compiler, two replicas, the headless Service and the actuator's
    agent NetworkPolicy on."""
    server = render_map(manifest(out, "Deployment", "cloacina-cloacina-server"),
                  ["spec", "template", "metadata", "labels"])
    compiler = render_map(manifest(out, "Deployment", "cloacina-cloacina-server-compiler"),
                    ["spec", "template", "metadata", "labels"])
    selectors = {
        "PodDisruptionBudget": render_map(
            manifest(out, "PodDisruptionBudget", "cloacina-cloacina-server"),
            ["spec", "selector", "matchLabels"]),
        "Service (API)": render_map(manifest(out, "Service", "cloacina-cloacina-server"),
                              ["spec", "selector"]),
        "Service (headless)": render_map(
            manifest(out, "Service", "cloacina-cloacina-server-headless"),
            ["spec", "selector"]),
        "Service (metrics)": render_map(
            manifest(out, "Service", "cloacina-cloacina-server-metrics"),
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


def check_service_monitor(out, service):
    """The ServiceMonitor of the server selects one Service: `service`."""
    monitor = render_map(manifest(out, "ServiceMonitor", "cloacina-cloacina-server"),
                   ["spec", "selector", "matchLabels"])
    matched = []
    for doc in out.split("\n---\n"):
        if re.search(r"^kind: Service$", doc, re.M):
            name = re.search(r"^  name: (\S+)$", doc, re.M).group(1)
            if _selects(monitor, render_map(doc, ["metadata", "labels"]) or {}):
                matched.append(name)
    if matched != [service]:
        print(f"error: the ServiceMonitor {monitor} selects {matched}, "
              f"expected only {service}", file=sys.stderr)
        sys.exit(1)
