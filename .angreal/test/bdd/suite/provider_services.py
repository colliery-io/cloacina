"""The services of the provider tasks of the standing workload
(CLOACINA-T-1394), apart from the receiver (`receiver.py`).

One small Postgres pod in the deployment's namespace, `standing-providers-pg`,
for the tasks of `cloacina-provider-postgres`. It is not the deployment's own
Postgres: the agents of a tenant cannot reach that one, and the Tenants row
judges that they cannot (`tenants.probe_reach`). Each tenant has a role and a
database of its own in the pod, with one table, `provider_marks`.

The pod's data is in an `emptyDir`. A new pod makes the roles, the databases
and the tables itself: the SQL of `setup_sql` is in a Secret that the image
runs when it makes a new data folder. The bring-up also runs that SQL in a
pod that is there, so a new password or a new tenant reaches it.

The credentials are test values made at the first bring-up
(`new_credentials`) and kept in the Secret `cloacina-tenant-env` of each
tenant's namespace, where the tenant's agents get them as environment
variables: the Postgres password, and the token, bot token and routing key
that the receiver's callers send. A later bring-up keeps the values that are
there, so the agents do not restart.

Nothing here talks to a cluster.
"""

from __future__ import annotations

import re
import secrets

from . import aws_emulator, receiver, workload

PG = "standing-providers-pg"
PG_PORT = 5432
# The image of the chart's own Postgres, so the cluster has it.
PG_IMAGE = "postgres:17"
PG_LABELS = {"app.kubernetes.io/name": PG}
PG_INIT_SECRET = f"{PG}-init"
PG_INIT_FILE = "10-tenants.sql"
PG_TABLE = "provider_marks"

# The variables that hold a credential. The other variables of `tenant_env`
# are names and addresses.
CREDENTIALS = ("POSTGRES_STANDING_PASSWORD", "HTTP_STANDING_TOKEN", "SLACK_STANDING_TOKEN",
               "PAGERDUTY_STANDING_ROUTING_KEY")
# CLOACINA-T-1396: the secret access key of the tenant's AWS tasks.
CREDENTIALS += aws_emulator.CREDENTIALS
CREDENTIAL = re.compile(r"^[0-9a-f]{32}$")


def pg_host(namespace):
    return f"{PG}.{namespace}.svc.cluster.local"


def pg_name(tenant):
    """The role and the database of a tenant: one name for both."""
    if not re.match(r"^[a-z][a-z0-9_]*$", tenant or ""):
        raise ValueError(f"{tenant!r} is not a tenant name")
    return f"sp_{tenant}"


def credential(have=None):
    """`have` when it has the form of a credential of the suite, else a new
    one."""
    return have if CREDENTIAL.match(have or "") else secrets.token_hex(16)


def new_credentials(have=None):
    """The credentials of a tenant: each value `have` holds in the right
    form is kept, each other one is made new."""
    return {name: credential((have or {}).get(name)) for name in CREDENTIALS}


def tenant_env(tenant, namespace, credentials):
    """The variables the provider tasks of a tenant read, for the Secret
    `cloacina-tenant-env`. `connection = "standing"` in the package selects
    them (`POSTGRES_STANDING_HOST`, `SLACK_STANDING_TOKEN`, ...)."""
    env = {
        "POSTGRES_STANDING_HOST": pg_host(namespace),
        "POSTGRES_STANDING_PORT": str(PG_PORT),
        "POSTGRES_STANDING_USER": pg_name(tenant),
        "POSTGRES_STANDING_DATABASE": pg_name(tenant),
        # A pod of the suite with no certificate.
        "POSTGRES_STANDING_SSLMODE": "disable",
    }
    for name in CREDENTIALS:
        env[name] = credentials[name]
    # CLOACINA-T-1396: what the AWS SDK of the s3, glue, athena and iceberg
    # members reads.
    env.update(aws_emulator.tenant_env(tenant, namespace, credentials))
    return env


def setup_sql(passwords):
    """The psql script that makes the role, the database and the table of
    each tenant (`passwords`: tenant -> password). It can run again: it
    makes what is absent and sets each password."""
    # No role but the admin opens the databases the image makes.
    lines = [r"\connect postgres",
             "REVOKE CONNECT ON DATABASE postgres FROM PUBLIC;",
             "REVOKE CONNECT ON DATABASE template1 FROM PUBLIC;"]
    for tenant in sorted(passwords):
        name, password = pg_name(tenant), passwords[tenant]
        if not CREDENTIAL.match(password or ""):
            raise ValueError(f"the password of {tenant} is not in the form of `new_credentials`")
        lines += [
            r"\connect postgres",
            f"SELECT 'CREATE ROLE {name} LOGIN' WHERE NOT EXISTS "
            f"(SELECT 1 FROM pg_roles WHERE rolname = '{name}') \\gexec",
            f"ALTER ROLE {name} PASSWORD '{password}';",
            f"SELECT 'CREATE DATABASE {name} OWNER {name}' WHERE NOT EXISTS "
            f"(SELECT 1 FROM pg_database WHERE datname = '{name}') \\gexec",
            # A tenant's role opens its own database only.
            f"REVOKE CONNECT ON DATABASE {name} FROM PUBLIC;",
            f"\\connect {name}",
            f"CREATE TABLE IF NOT EXISTS {PG_TABLE} (run_id text NOT NULL, tenant text NOT NULL, "
            "at timestamptz NOT NULL DEFAULT now());",
            f"CREATE INDEX IF NOT EXISTS {PG_TABLE}_run ON {PG_TABLE} (run_id);",
            f"ALTER TABLE {PG_TABLE} OWNER TO {name};",
        ]
    return "\n".join(lines) + "\n"


def setup_args(namespace):
    """`kubectl` arguments that run a psql script from stdin in the pod. The
    script holds the passwords, so it never is an argument."""
    return ["exec", "-i", "-n", namespace, f"deploy/{PG}", "--",
            "psql", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-q", "-f", "-"]


def postgres_manifests(namespace, admin_password, sql, image=PG_IMAGE):
    """The pod's Secret (the admin password and the setup script), its
    Deployment and its Service."""
    labels = dict(PG_LABELS)
    return [
        {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
         "metadata": {"name": PG_INIT_SECRET, "namespace": namespace, "labels": labels},
         "stringData": {"POSTGRES_PASSWORD": admin_password, PG_INIT_FILE: sql}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": PG, "namespace": namespace, "labels": labels},
         "spec": {
             "replicas": 1,
             # One server: never two pods on the same data.
             "strategy": {"type": "Recreate"},
             "selector": {"matchLabels": labels},
             "template": {
                 "metadata": {"labels": labels},
                 "spec": {
                     # uid 999 is the postgres user of the image.
                     "securityContext": {"runAsNonRoot": True, "runAsUser": 999, "fsGroup": 999,
                                         "seccompProfile": {"type": "RuntimeDefault"}},
                     "containers": [{
                         "name": "postgres",
                         "image": image,
                         "imagePullPolicy": "IfNotPresent",
                         "ports": [{"containerPort": PG_PORT, "name": "postgres"}],
                         "env": [
                             {"name": "POSTGRES_PASSWORD", "valueFrom": {"secretKeyRef": {
                                 "name": PG_INIT_SECRET, "key": "POSTGRES_PASSWORD"}}},
                             {"name": "PGDATA", "value": "/var/lib/postgresql/data/pgdata"}],
                         "readinessProbe": {
                             "exec": {"command": ["pg_isready", "-U", "postgres", "-h", "127.0.0.1"]},
                             "initialDelaySeconds": 5, "periodSeconds": 5},
                         "securityContext": {"allowPrivilegeEscalation": False,
                                             "capabilities": {"drop": ["ALL"]}},
                         "resources": {"requests": {"cpu": "50m", "memory": "128Mi"},
                                       "limits": {"cpu": "500m", "memory": "384Mi"}},
                         "volumeMounts": [
                             {"name": "data", "mountPath": "/var/lib/postgresql/data"},
                             {"name": "init", "mountPath": "/docker-entrypoint-initdb.d",
                              "readOnly": True}],
                     }],
                     "volumes": [
                         {"name": "data", "emptyDir": {"sizeLimit": "1Gi"}},
                         {"name": "init", "secret": {
                             "secretName": PG_INIT_SECRET,
                             "items": [{"key": PG_INIT_FILE, "path": PG_INIT_FILE}]}}],
                 }}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": PG, "namespace": namespace, "labels": labels},
         "spec": {"selector": labels,
                  "ports": [{"port": PG_PORT, "targetPort": PG_PORT, "name": "postgres"}]}},
    ]


def agent_egress_policy(tenant, namespace):
    """A NetworkPolicy of the tenant's namespace that lets its agents reach
    the receiver and the Postgres pod of the provider tasks. Policies add up:
    the agents keep the egress of their own policy (DNS and the server). The
    deployment's own Postgres is another pod: this policy does not name it."""
    def to(labels, port):
        return {"to": [{"namespaceSelector": {"matchLabels": {
                            "kubernetes.io/metadata.name": namespace}},
                        "podSelector": {"matchLabels": dict(labels)}}],
                "ports": [{"protocol": "TCP", "port": port}]}

    return {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": "standing-providers-egress",
                         "namespace": workload.agent_namespace(tenant),
                         "labels": {"cloacina.managed": "true"}},
            "spec": {
                "podSelector": {"matchLabels": {"app.kubernetes.io/name": "cloacina-agent"}},
                "policyTypes": ["Egress"],
                "egress": [to(receiver.LABELS, receiver.PORT), to(PG_LABELS, PG_PORT),
                           # CLOACINA-T-1396: the relay of the AWS Emulator.
                           to(aws_emulator.LABELS, aws_emulator.PORT)]}}
