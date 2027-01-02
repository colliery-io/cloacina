"""helm lint — `helm lint`, and the `helm template` variants of both charts."""

import os
import re
import subprocess
import sys
import tempfile

import angreal  # type: ignore
from harness.k3s import CHART_DIR
from harness.processes import require_tool, run

from .render import (
    AGENT_CHART_DIR,
    FLEET_CHOICE,
    check_server_selectors,
    check_service_monitor,
    env_entry,
    env_from_secret,
    expect,
    manifest,
    render,
    template_expect,
)

helm = angreal.command_group(name="helm", about="commands for Helm chart testing")


@helm()
@angreal.command(
    name="lint",
    about="helm lint + helm template variants (no cluster)",
)
def helm_lint():
    require_tool("helm", "sudo port install kubernetes-helm  # or brew install helm")

    run(["helm", "lint", str(CHART_DIR)])

    # Variant 1: bring-your-own Postgres via plaintext URL.
    run([
        "helm", "template", "cloacina", str(CHART_DIR),
        "--set", "database.url=postgres://u:p@h:5432/d",
        "--set", FLEET_CHOICE,
    ], quiet=True)

    # Variant 2: bring-your-own Postgres via secret ref + extras.
    run([
        "helm", "template", "cloacina", str(CHART_DIR),
        "--set", "databaseUrlSecretRef.name=cloacina-db",
        "--set", "ingress.enabled=true",
        "--set", "serviceMonitor.enabled=true",
        "--set", FLEET_CHOICE,
    ], quiet=True)

    # Variant 3: bundled Postgres subchart, with an operator's password
    # (CLOACINA-T-1069): the Secret holds it, and the URLs read it from the
    # Secret.
    out = render(["--set", "postgresql.enabled=true",
                   "--set", "postgresql.auth.password=test"])
    expect(out, "bundled Postgres", present=[
        'POSTGRES_PASSWORD: "test"',
        env_from_secret("CLOACINA_BUNDLED_DB_PASSWORD", "cloacina-postgresql",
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
    out = render(db)
    expect(out, "default values", present=[
        '- "--metrics-bind"\n            - "0.0.0.0:9090"',
        "name: cloacina-cloacina-server-metrics",
        "kind: NetworkPolicy",
    ], absent=[
        "kind: ServiceMonitor",
        "          port: 9090",  # no NetworkPolicy rule for the metrics port
    ])

    # Task logs (CLOACINA-T-1024): no flag by default; both when set.
    expect(out, "task logs, default values",
            absent=["--log-format", "--task-log-url-template"])
    log_url = "https://logs.example.com/s?run={execution_id}&task={task}"
    out = render(db + ["--set", "server.logFormat=json",
                        "--set-string", f"server.taskLogUrlTemplate={log_url}"])
    expect(out, "task logs set", present=[
        '- "--log-format"\n            - "json"',
        f'- "--task-log-url-template"\n            - "{log_url}"',
    ])

    # Metrics off: one value brings back /metrics on the API port, with no
    # metrics Service and no metrics rule; the API port policy stays.
    out = render(db + ["--set", "metrics.enabled=false",
                        "--set", "serviceMonitor.enabled=true"])
    expect(out, "metrics.enabled=false", present=[
        "kind: ServiceMonitor",
        "- port: http",
        "kind: NetworkPolicy",
    ], absent=[
        "--metrics-bind",
        "-metrics",
        "port: 9090",
    ])

    # A named Prometheus namespace, the ServiceMonitor and the compiler.
    out = render(db + ["--set", monitoring,
                        "--set", "serviceMonitor.enabled=true",
                        "--set", "compiler.enabled=true"])
    expect(out, "metrics with a scraper and the compiler", present=[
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
    out = render(db + ["--set", "metrics.networkPolicy.enabled=false"])
    expect(out, "metrics.networkPolicy.enabled=false", present=[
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
    out = render(db)
    expect(out, "server policy, default", present=[server_peer],
            absent=[agent_peer, open_api, "ingress-nginx"])

    # The Kubernetes actuator adds the agents of the tenant namespaces.
    out = render(db + ["--set", "fleet.actuator=kubernetes"])
    expect(out, "server policy, kubernetes actuator",
            present=[server_peer, agent_peer], absent=[open_api])

    # A listed peer: the ingress controller.
    out = render(db + ["--set", ingress_peer])
    expect(out, "server policy, a listed peer", present=[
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
    out = render(db + ["--set", "server.networkPolicy.enabled=false"])
    expect(out, "server.networkPolicy.enabled=false",
            present=[open_api, "kind: NetworkPolicy"], absent=[server_peer])

    # Both off: no policy for the server pods.
    out = render(db + ["--set", "server.networkPolicy.enabled=false",
                        "--set", "metrics.networkPolicy.enabled=false"])
    expect(out, "both policies off", absent=["kind: NetworkPolicy"])

    # The chart's compiler: its bind port is open to nobody by default, and
    # to compiler.networkPolicy.from when listed.
    out = render(db + ["--set", "compiler.enabled=true"])
    expect(out, "compiler policy, default", present=[
        "name: cloacina-cloacina-server-compiler\n",
        "  ingress: []",
    ], absent=["port: 9000"])
    out = render(db + [
        "--set", "compiler.enabled=true",
        "--set", "compiler.networkPolicy.from[0].namespaceSelector.matchLabels."
                 "kubernetes\\.io/metadata\\.name=ops",
    ])
    expect(out, "compiler policy, a listed peer", present=[
        "              kubernetes.io/metadata.name: ops\n"
        "      ports:\n"
        "        - protocol: TCP\n"
        "          port: 9000",
    ])
    out = render(db + ["--set", "compiler.enabled=true",
                        "--set", "server.networkPolicy.enabled=false"])
    expect(out, "compiler policy, server policy off", present=[
        "    - ports:\n        - protocol: TCP\n          port: 9000",
    ])

    # The chart's compiler writes only to its volumes (CLOACINA-T-1188): its
    # home is the home volume, and cargo builds into the target volume. The
    # root filesystem is read-only.
    out = render(db + ["--set", "compiler.enabled=true"])
    expect(out, "compiler writable paths", present=[
        env_entry("CLOACINA_HOME", "/home/cloacina/.cloacina"),
        '- "--cargo-target-dir"\n            - "/workspace/target"',
        "- name: home\n              mountPath: /home/cloacina",
        "- name: target\n              mountPath: /workspace/target",
        "readOnlyRootFilesystem: true",
    ])

    # CLOACINA-T-1781: the chart's compiler signs with the key that the server
    # keeps, from an init container. Only that container has the server key.
    def compiler_of(*sets):
        args = [a for s in ("compiler.enabled=true", *sets) for a in ("--set", s)]
        return manifest(render(db + args), "Deployment", "cloacina-cloacina-server-compiler")

    kek = (
        "- name: CLOACINA_SECRET_KEK\n"
        "              valueFrom:\n"
        "                secretKeyRef:\n"
        "                  key: kek\n"
        "                  name: server-key"
    )
    server_key = (
        "server.extraEnv[0].name=CLOACINA_SECRET_KEK",
        "server.extraEnv[0].valueFrom.secretKeyRef.name=server-key",
        "server.extraEnv[0].valueFrom.secretKeyRef.key=kek",
        "server.extraEnv[1].name=OTHER_SETTING",
        "server.extraEnv[1].value=other",
    )
    doc = compiler_of(*server_key)
    init, main = doc.split("      containers:\n")
    expect(init, "builder key, the init container", present=[
        '- "--tenant"\n            - "public"', kek, "- name: DATABASE_URL",
    ], absent=["OTHER_SETTING"])
    expect(main, "builder key, the compiler container", present=[
        env_entry("CLOACINA_BUILDER_KEY_FILE", "/var/cloacina/builder-key/key"),
        "- name: builder-key\n              mountPath: /var/cloacina/builder-key\n"
        "              readOnly: true",
        "- name: builder-key\n          emptyDir:\n            medium: Memory",
    ], absent=["CLOACINA_SECRET_KEK", "--require-signatures", "--verification-org-id"])
    for sets in (("compiler.extraArgs={--tenant-schema,acme}",),
                 ("compiler.extraArgs={--verbose,--tenant-schema=acme}",)):
        expect(compiler_of(*sets), "builder key of a tenant",
                present=['- "--tenant"\n            - "acme"'])
    expect(compiler_of(*server_key, "compiler.builderKey.existingSecret=own-key"),
            "builder key of the operator",
            present=[env_from_secret("CLOACINA_BUILDER_KEY", "own-key", "builder-key")],
            absent=["initContainers", "CLOACINA_SECRET_KEK", "/var/cloacina/builder-key"])
    expect(compiler_of("server.requireSignatures=true", "server.verificationOrgId=org"),
            "the compiler checks the author as the server does", present=[
                '- "--require-signatures"',
                '- "--verification-org-id"\n            - "org"',
            ])

    # A cargo build that fetches crates writes to HOME and CARGO_HOME: the
    # rust image's CARGO_HOME is on the read-only root. As the tenant compiler
    # the actuator makes, HOME is the home volume and CARGO_HOME its own
    # volume (CLOACINA-T-1249).
    expect(out, "compiler HOME and CARGO_HOME", present=[
        env_entry("HOME", "/home/cloacina"),
        env_entry("CARGO_HOME", "/var/cloacina/cargo"),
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
    out = render(pg)
    expect(out, "Postgres policy, default", present=[
        pg_policy,
        "          port: 5432",
    ], absent=[tenant_compilers])
    out = render(pg + ["--set", "fleet.actuator=kubernetes"])
    expect(out, "Postgres policy, tenant compilers", present=[tenant_compilers])
    out = render(pg + ["--set", "postgresql.networkPolicy.from[0].podSelector."
                                 "matchLabels.app=backup"])
    expect(out, "Postgres policy, a listed peer", present=["              app: backup\n"])
    out = render(pg + ["--set", "postgresql.networkPolicy.enabled=false"])
    expect(out, "Postgres policy off", absent=[pg_policy])

    # Bundled Postgres with no password: one is generated (helm template
    # cannot look up the Secret of an install), never the old default.
    out = render(pg)
    match = re.search(r'POSTGRES_PASSWORD: "([^"]*)"', out)
    if not match or len(match.group(1)) != 32 or match.group(1) == "cloacina":
        print("error: expected a generated 32-character Postgres password, got: "
              + (match.group(1) if match else "none"), file=sys.stderr)
        sys.exit(1)
    expect(out, "generated Postgres password", absent=[f":{match.group(1)}@"])

    # Agent drain time (CLOACINA-T-1029): not set by default; set, it reaches
    # the server as CLOACINA_AGENT_DRAIN_SECONDS, the agent's own name
    # (CLOACINA-T-1202).
    out = render(db + ["--set", "fleet.actuator=kubernetes"])
    expect(out, "agent drain, default", absent=["CLOACINA_AGENT_DRAIN_SECONDS"])
    out = render(db + ["--set", "fleet.actuator=kubernetes",
                        "--set", "fleet.agentDrainSeconds=600"])
    expect(out, "agent drain, set", present=[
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
    out = render(selector_sets)
    check_server_selectors(out)
    check_service_monitor(out, "cloacina-cloacina-server-metrics")
    out = render(selector_sets + ["--set", "metrics.enabled=false"])
    check_service_monitor(out, "cloacina-cloacina-server")

    # Retention, fleet time limits and alert webhook (CLOACINA-T-1039).
    db = "database.url=postgres://u:p@h:5432/d"

    # Defaults: the server's own values; no alert webhook env.
    template_expect(
        "defaults", [db],
        present=[
            env_entry("CLOACINA_DATABASE_WAIT_TIMEOUT_S", "60"),
            env_entry("CLOACINA_RUN_HISTORY_RETENTION_DAYS", "0"),
            env_entry("CLOACINA_OUTBOX_ACKED_RETENTION_S", "0"),
            env_entry("CLOACINA_RETENTION_INTERVAL_S", "300"),
            env_entry("CLOACINA_FLEET_TASK_TIMEOUT_S", "300"),
            env_entry("CLOACINA_FLEET_TASK_TIMEOUT_MAX_S", "86400"),
        ],
        absent=["CLOACINA_ALERT_WEBHOOK", "CLOACINA_PUBLIC_BASE_URL"],
    )

    # Wait for the database set.
    template_expect(
        "database wait",
        [db, "server.databaseWaitTimeoutSeconds=0"],
        present=[env_entry("CLOACINA_DATABASE_WAIT_TIMEOUT_S", "0")],
    )

    # Retention set.
    template_expect(
        "retention",
        [db, "retention.runHistoryDays=30", "retention.outboxAckedSeconds=600",
         "retention.intervalSeconds=60"],
        present=[
            env_entry("CLOACINA_RUN_HISTORY_RETENTION_DAYS", "30"),
            env_entry("CLOACINA_OUTBOX_ACKED_RETENTION_S", "600"),
            env_entry("CLOACINA_RETENTION_INTERVAL_S", "60"),
        ],
    )

    # Fleet time limits set. The large value must not render as 2e+06.
    template_expect(
        "fleet time limits",
        [db, "fleetTaskTimeLimits.defaultSeconds=900",
         "fleetTaskTimeLimits.maxSeconds=2000000"],
        present=[
            env_entry("CLOACINA_FLEET_TASK_TIMEOUT_S", "900"),
            env_entry("CLOACINA_FLEET_TASK_TIMEOUT_MAX_S", "2000000"),
        ],
    )

    # Alert webhook with a plain URL and the signing secret from a Secret.
    template_expect(
        "alert webhook",
        [db, "alertWebhook.url=https://alerts.example.com/hook",
         "alertWebhook.events={failed,cancelled}",
         "alertWebhook.timeoutSeconds=5", "alertWebhook.maxAttempts=3",
         "alertWebhook.publicBaseUrl=https://cloacina.example.com",
         "alertWebhook.secretRef.name=cloacina-alerts"],
        present=[
            env_entry("CLOACINA_ALERT_WEBHOOK_URL", "https://alerts.example.com/hook"),
            env_entry("CLOACINA_ALERT_WEBHOOK_EVENTS", "failed,cancelled"),
            env_entry("CLOACINA_ALERT_WEBHOOK_TIMEOUT_S", "5"),
            env_entry("CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS", "3"),
            env_entry("CLOACINA_PUBLIC_BASE_URL", "https://cloacina.example.com"),
            env_from_secret("CLOACINA_ALERT_WEBHOOK_SECRET", "cloacina-alerts", "secret"),
        ],
    )

    # Alert webhook with the URL from a Secret; no signing secret.
    template_expect(
        "alert webhook, URL from a Secret",
        [db, "alertWebhook.urlSecretRef.name=cloacina-alerts",
         "alertWebhook.urlSecretRef.key=hook-url"],
        present=[
            env_from_secret("CLOACINA_ALERT_WEBHOOK_URL", "cloacina-alerts", "hook-url"),
            env_entry("CLOACINA_ALERT_WEBHOOK_EVENTS", "failed"),
            env_entry("CLOACINA_ALERT_WEBHOOK_TIMEOUT_S", "10"),
            env_entry("CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS", "8"),
        ],
        absent=["CLOACINA_ALERT_WEBHOOK_SECRET", "CLOACINA_PUBLIC_BASE_URL"],
    )

    # A signing secret with no URL renders nothing: the webhook is off.
    template_expect(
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
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "server.singleTrust=true"])
    expect(out, "single trust", present=['- "--single-trust"'])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.externalAgents=true"])
    expect(out, "external agents", absent=["--single-trust", "CLOACINA_FLEET_ACTUATOR"])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes"])
    expect(out, "kubernetes actuator",
            present=[env_entry("CLOACINA_FLEET_ACTUATOR", "kubernetes"), "kind: ClusterRole"],
            absent=["--single-trust"])
    # CLOACINA-T-1728: the folders that a package may name by an absolute path.
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes",
                   "--set", "fleet.compiler.allowLocalPaths={/srv/providers,/srv/crates}"])
    expect(out, "allowed folders of the builds",
            present=[env_entry("CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH", "/srv/providers,/srv/crates")])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "compiler.enabled=true",
                   "--set", "compiler.allowLocalPaths={/srv/providers}"])
    expect(out, "allowed folders of the chart's compiler",
            present=['- "--allow-local-path"\n            - "/srv/providers"'],
            absent=["CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH"])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "compiler.enabled=true"])
    expect(out, "no allowed folder by default", absent=["allow-local-path"])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes"])
    # CLOACINA-T-1511: the server lists pod events to report a missing pool
    # Secret. Its only verbs on Secrets stay `create` and `patch`: no `get`.
    rbac = manifest(out, "ClusterRole", "cloacina-cloacina-server-fleet")
    expect(rbac, "fleet RBAC",
            present=['resources: ["events"]\n    verbs: ["list"]',
                     'resources: ["secrets"]\n    verbs: ["create", "patch"]'])
    # CLOACINA-T-1769: the server reads the label of a tenant namespace, and
    # the prefix of its name is a value.
    expect(rbac, "fleet RBAC, namespaces",
            present=['resources: ["namespaces"]\n    verbs: ["create", "get", "patch"]'])
    expect(out, "namespace prefix, default",
            present=[env_entry("CLOACINA_FLEET_NAMESPACE_PREFIX", "cloacina-tenant-")])
    if len(re.findall(r'resources: \["secrets"\]', rbac)) != 1:
        print("error: helm template (fleet RBAC): more than one rule on secrets",
              file=sys.stderr)
        sys.exit(1)

    # The extra CA bundle of WASM plugins (CLOACINA-T-1398): nothing by
    # default; with a ConfigMap or a Secret the server and the chart's
    # compiler mount it and name it in CLOACINA_EXTRA_CA_BUNDLE; not both.
    ca_base = ["--set", "database.url=postgres://u:p@h:5432/d", "--set", "compiler.enabled=true"]
    out = render(ca_base)
    expect(out, "no extra CA bundle", absent=["CLOACINA_EXTRA_CA_BUNDLE", "extra-ca"])
    for kind, ref in (("configMap", "name: private-ca"), ("secret", "secretName: private-ca")):
        out = render([*ca_base, "--set", f"extraCaBundle.{kind}=private-ca"])
        for deployment in ("cloacina-cloacina-server", "cloacina-cloacina-server-compiler"):
            doc = manifest(out, "Deployment", deployment)
            expect(doc, f"extra CA bundle from a {kind}, {deployment}", present=[
                env_entry("CLOACINA_EXTRA_CA_BUNDLE", "/etc/cloacina/extra-ca/ca-bundle.pem"),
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
    out = render([*sc_base, "--set", "server.singleTrust=true",
                   "--set", "fleet.compiler.cache.sccache.endpoint=https://s3.example.com"])
    expect(out, "sccache", present=[
        env_entry("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
        env_entry("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
        env_entry("CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT", "https://s3.example.com"),
        env_entry("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "cloacina"),
        env_from_secret("CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
                         "sccache-keys", "access-key-id"),
        env_from_secret("CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
                         "sccache-keys", "secret-access-key"),
    ], absent=["CLOACINA_TENANT_COMPILER_SCCACHE_REGION"])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes"])
    expect(out, "no sccache", absent=["CLOACINA_TENANT_COMPILER_SCCACHE"])
    # CLOACINA-T-1485: the caps of `[metadata.build]` reach the server only
    # when set; with none set the server takes each default as its cap.
    expect(out, "no build caps", absent=["CLOACINA_TENANT_COMPILER_MAX_CPU",
                                          "CLOACINA_TENANT_COMPILER_MAX_MEMORY",
                                          "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S"])
    out = render(["--set", "database.url=postgres://u:p@h:5432/d",
                   "--set", "fleet.actuator=kubernetes",
                   "--set-string", "fleet.compiler.buildCaps.cpuRequest=4",
                   "--set", "fleet.compiler.buildCaps.memoryRequest=12Gi",
                   "--set-string", "fleet.compiler.buildCaps.cpuLimit=8",
                   "--set", "fleet.compiler.buildCaps.memoryLimit=16Gi",
                   "--set", "fleet.compiler.buildCaps.timeoutSeconds=3600"])
    expect(out, "build caps", present=[
        env_entry("CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST", "4"),
        env_entry("CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST", "12Gi"),
        env_entry("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "8"),
        env_entry("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16Gi"),
        env_entry("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "3600"),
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
    run(["helm", "lint", str(AGENT_CHART_DIR)])

    # Agent variant 1: inline API key (renders a Secret).
    run([
        "helm", "template", "fleet", str(AGENT_CHART_DIR),
        "--set", "server.url=http://cloacina-server:8080",
        "--set", "apiKey=dev-key",
    ], quiet=True)

    # Agent variant 2: bring-your-own API-key secret.
    run([
        "helm", "template", "fleet", str(AGENT_CHART_DIR),
        "--set", "server.url=http://cloacina-server:8080",
        "--set", "apiKeySecretRef.name=cloacina-agent-key",
    ], quiet=True)

    # Agent CA file (CLOACINA-T-1069): none by default; a ConfigMap or a
    # Secret is mounted and named in CLOACINA_AGENT_CA_FILE; not both.
    agent = ["helm", "template", "fleet", str(AGENT_CHART_DIR),
             "--set", "server.url=https://cloacina.example.com",
             "--set", "apiKey=dev-key"]
    print(f"$ {' '.join(agent)}", flush=True)
    out = subprocess.run(agent, check=True, capture_output=True, text=True).stdout
    expect(out, "agent, no CA", absent=["CLOACINA_AGENT_CA_FILE", "name: ca"])
    for kind, ref in (("configMap", "name: cluster-ca"), ("secret", "secretName: cluster-ca")):
        cmd = agent + ["--set", f"server.ca.{kind}=cluster-ca"]
        print(f"$ {' '.join(cmd)}", flush=True)
        out = subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
        expect(out, f"agent, CA from a {kind}", present=[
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
    expect(out, "agent, no extra CA bundle", absent=["CLOACINA_EXTRA_CA_BUNDLE", "extra-ca"])
    for kind, ref in (("configMap", "name: private-ca"), ("secret", "secretName: private-ca")):
        cmd = agent + ["--set", f"extraCaBundle.{kind}=private-ca"]
        print(f"$ {' '.join(cmd)}", flush=True)
        out = subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
        expect(out, f"agent, extra CA bundle from a {kind}", present=[
            env_entry("CLOACINA_EXTRA_CA_BUNDLE", "/etc/cloacina/extra-ca/ca-bundle.pem"),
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
    out = render(db)
    expect(out, "no tenants file", absent=["--tenants-file", "name: tenants", "kind: Tenants"])

    with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as fh:
        fh.write(TENANTS_VALUES)
        values = fh.name
    try:
        out = render([*db, "-f", values])
        expect(out, "tenants.items", present=[
            '- "--tenants-file"\n            - "/etc/cloacina/tenants/tenants.yaml"',
            '- "--tenants-file-poll-s"\n            - "30"',
            mount,
            "configMap:\n            name: cloacina-tenants",
            "apiVersion: cloacina.io/v1\n    kind: Tenants\n    tenants:\n",
            "cpu_limit: 2\n",
        ], absent=["subPath", "checksum/", "allow_empty"])
        manifest(out, "ConfigMap", "cloacina-tenants")

        out = render([*db, "-f", values, "--set", "tenants.existingConfigMap=argo-tenants",
                       "--set", "tenants.existingConfigMapKey=prod.yaml"])
        expect(out, "tenants.existingConfigMap", present=[
            '- "/etc/cloacina/tenants/prod.yaml"',
            mount,
            "configMap:\n            name: argo-tenants",
        ], absent=["kind: Tenants", "name: cloacina-tenants", "subPath"])
    finally:
        os.unlink(values)

    out = render([*db, "--set", "tenants.allowEmpty=true", "--set", "tenants.pollSeconds=90"])
    expect(out, "tenants.allowEmpty", present=[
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
