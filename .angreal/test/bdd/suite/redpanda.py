"""The Kafka broker of the standing deployment (CLOACINA-T-1393).

One Redpanda pod in the deployment's namespace, in dev mode with a small
memory, and its Service: the Kafka API (9092), the HTTP proxy (8082, which
the self-driving workflow produces through) and the admin API (9644, its
readiness). Its data is in an `emptyDir`: a new pod starts with no topic.

The bring-up applies `manifests()`, waits for the pod, makes a topic for each
tenant (`create_topic_args`), and in each tenant's namespace applies the
Secret the tenant's agents get their environment from (`tenant_env_secret`)
and a NetworkPolicy that lets the agents reach the broker
(`agent_egress_policy`). The checker reads each tenant's consumer group with
`rpk group describe` in the pod (`describe_group_args`, `parse_group`).

Nothing here talks to a cluster.
"""

from __future__ import annotations

from . import workload

IMAGE = "docker.io/redpandadata/redpanda:v24.2.27"
LABELS = {"app.kubernetes.io/name": workload.REDPANDA}
# rpk inside the pod talks to the broker on its own address.
LOCAL_BROKER = f"localhost:{workload.REDPANDA_KAFKA_PORT}"
# The Kafka error rpk prints for a topic that is there.
TOPIC_EXISTS = "TOPIC_ALREADY_EXISTS"


def manifests(namespace, image=IMAGE):
    """The broker's Deployment and Service."""
    host = workload.redpanda_host(namespace)
    kafka, proxy, admin = (workload.REDPANDA_KAFKA_PORT, workload.REDPANDA_PROXY_PORT,
                           workload.REDPANDA_ADMIN_PORT)
    return [
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": workload.REDPANDA, "namespace": namespace, "labels": dict(LABELS)},
         "spec": {
             "replicas": 1,
             # One broker: never two pods on the same data.
             "strategy": {"type": "Recreate"},
             "selector": {"matchLabels": dict(LABELS)},
             "template": {
                 "metadata": {"labels": dict(LABELS)},
                 "spec": {
                     "securityContext": {"seccompProfile": {"type": "RuntimeDefault"}},
                     "containers": [{
                         "name": "redpanda",
                         "image": image,
                         "imagePullPolicy": "IfNotPresent",
                         "args": [
                             "redpanda", "start", "--mode", "dev-container", "--smp", "1",
                             "--memory", "512M", "--reserve-memory", "0M",
                             "--default-log-level=warn",
                             "--kafka-addr", f"internal://0.0.0.0:{kafka}",
                             "--advertise-kafka-addr", f"internal://{host}:{kafka}",
                             "--pandaproxy-addr", f"internal://0.0.0.0:{proxy}",
                             "--advertise-pandaproxy-addr", f"internal://{host}:{proxy}",
                         ],
                         "ports": [{"containerPort": kafka, "name": "kafka"},
                                   {"containerPort": proxy, "name": "proxy"},
                                   {"containerPort": admin, "name": "admin"}],
                         "readinessProbe": {"httpGet": {"path": "/v1/status/ready", "port": admin},
                                            "periodSeconds": 5},
                         "securityContext": {"allowPrivilegeEscalation": False,
                                             "capabilities": {"drop": ["ALL"]}},
                         "resources": {"requests": {"cpu": "100m", "memory": "640Mi"},
                                       "limits": {"cpu": "1", "memory": "1Gi"}},
                         "volumeMounts": [{"name": "data", "mountPath": "/var/lib/redpanda/data"}],
                     }],
                     "volumes": [{"name": "data", "emptyDir": {"sizeLimit": "2Gi"}}],
                 }}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": workload.REDPANDA, "namespace": namespace, "labels": dict(LABELS)},
         "spec": {"selector": dict(LABELS),
                  "ports": [{"port": kafka, "targetPort": kafka, "name": "kafka"},
                            {"port": proxy, "targetPort": proxy, "name": "proxy"},
                            {"port": admin, "targetPort": admin, "name": "admin"}]}},
    ]


def create_topic_args(namespace, tenant):
    """`kubectl` arguments that make a tenant's topic in the broker's pod."""
    return ["exec", "-n", namespace, f"deploy/{workload.REDPANDA}", "--",
            "rpk", "topic", "create", workload.reactor_topic(tenant),
            "-p", str(workload.REACTOR_PARTITIONS), "-r", "1", "-X", f"brokers={LOCAL_BROKER}"]


def describe_group_args(namespace, tenant):
    """`kubectl` arguments that print a tenant's consumer group."""
    return ["exec", "-n", namespace, f"deploy/{workload.REDPANDA}", "--",
            "rpk", "group", "describe", workload.reactor_group(tenant),
            "-X", f"brokers={LOCAL_BROKER}"]


def tenant_namespace_manifest(tenant):
    """The tenant's namespace, with the label the actuator gives it, so the
    Secret and the policy below have a place before the first agent."""
    return {"apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": workload.agent_namespace(tenant),
                         "labels": {"cloacina.managed": "true"}}}


def tenant_env_secret(tenant, namespace, more=None):
    """The Secret every agent of the tenant gets as environment variables
    (the actuator's `cloacina-tenant-env`; the driver's own agent Deployment
    names it too). The reactor's variables are names and addresses only.
    `more` adds the variables of the provider tasks, which hold their test
    credentials (`provider_services.tenant_env`, CLOACINA-T-1394)."""
    data = workload.tenant_env(tenant, namespace)
    data.update(more or {})
    return {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": {"name": workload.TENANT_ENV_SECRET,
                         "namespace": workload.agent_namespace(tenant),
                         "labels": {"cloacina.managed": "true"}},
            "stringData": data}


def agent_egress_policy(tenant, namespace):
    """A NetworkPolicy of the tenant's namespace that lets its agents reach
    the broker's Kafka API and HTTP proxy. Policies add up: the agents keep
    the egress of their own policy (DNS and the server)."""
    return {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": f"{workload.REDPANDA}-egress",
                         "namespace": workload.agent_namespace(tenant),
                         "labels": {"cloacina.managed": "true"}},
            "spec": {
                "podSelector": {"matchLabels": {"app.kubernetes.io/name": "cloacina-agent"}},
                "policyTypes": ["Egress"],
                "egress": [{
                    "to": [{"namespaceSelector": {"matchLabels": {
                                "kubernetes.io/metadata.name": namespace}},
                            "podSelector": {"matchLabels": dict(LABELS)}}],
                    "ports": [{"protocol": "TCP", "port": workload.REDPANDA_KAFKA_PORT},
                              {"protocol": "TCP", "port": workload.REDPANDA_PROXY_PORT}]}]}}


def topic_made(code, output):
    """True when `rpk topic create` made the topic or it was there."""
    return code == 0 or TOPIC_EXISTS in (output or "")


def _offset(text):
    text = (text or "").strip()
    return int(text) if text.isdigit() else None


def parse_group(text):
    """The partitions of `rpk group describe`: `[{topic, partition,
    committed, log_end}]`. `committed` is None for a partition with no
    commit. The table starts at the line whose first column is TOPIC; a
    column that is empty at the end of a line (no member) is absent."""
    rows = []
    header = None
    for line in (text or "").splitlines():
        cols = line.split()
        if not cols:
            continue
        if cols[0] == "TOPIC" and "PARTITION" in cols:
            header = cols
            continue
        if header is None or len(cols) < 3:
            continue
        values = dict(zip(header, cols))
        partition = _offset(values.get("PARTITION"))
        if partition is None:
            continue
        rows.append({"topic": values.get("TOPIC"), "partition": partition,
                     "committed": _offset(values.get("CURRENT-OFFSET")),
                     "log_end": _offset(values.get("LOG-END-OFFSET"))})
    return rows
