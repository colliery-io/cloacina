"""The MySQL pod of the standing workload (CLOACINA-T-1395), for the tasks of
`cloacina-provider-mysql`.

One pod in the deployment's namespace, `standing-mysql`, owned by the suite.
Each tenant has a user and a database of its own in it, with one table,
`provider_marks`, and one stored procedure, `provider_mark`. A tenant's user
can read its table and call its procedure, and sees no other database.

The procedure writes one row for each call, so the rows of a run are the
attempts of its write task that reached the server.

The pod's data is in an `emptyDir`. A new pod makes the users, the databases,
the tables and the procedures itself: the SQL of `setup_sql` is in a Secret
that the image runs when it makes a new data folder, before the server
listens on TCP. So the pod that comes back after the disturbance
`provider_away` (`disturb.py`) is ready with each tenant's database, and
with no row of an earlier run. The bring-up also runs that SQL in a pod that
is there, so a new password or a new tenant reaches it. A procedure that is
there is kept: a changed procedure needs a new pod.

The password of each tenant is a test value made at the first bring-up and
kept in the Secret `cloacina-tenant-env` of the tenant's namespace, with the
other variables that the members read on the agent (`tenant_env`). A later
bring-up keeps the value that is there.

Nothing here talks to a cluster.
"""

from __future__ import annotations

from . import provider_services, workload

NAME = "standing-mysql"
PORT = 3306
# The image of the provider's own tests in CI.
IMAGE = "mysql:8.4"
LABELS = {"app.kubernetes.io/name": NAME}
INIT_SECRET = f"{NAME}-init"
INIT_FILE = "10-tenants.sql"
ROOT_PASSWORD = "MYSQL_ROOT_PASSWORD"
TABLE = "provider_marks"
PROCEDURE = "provider_mark"
# The variable of `cloacina-tenant-env` that holds the tenant's password.
PASSWORD_VAR = "MYSQL_STANDING_PASSWORD"



def host(namespace):
    return f"{NAME}.{namespace}.svc.cluster.local"


def name(tenant):
    """The user and the database of a tenant: one name for both, the name
    the tenant has in the suite's Postgres pod."""
    return provider_services.pg_name(tenant)


def credentials(have=None):
    """The password of a tenant: the value `have` holds when it has the form
    of a credential of the suite, else a new one."""
    return {PASSWORD_VAR: provider_services.credential((have or {}).get(PASSWORD_VAR))}


def tenant_env(tenant, namespace, made):
    """The variables the MySQL tasks of a tenant read, for the Secret
    `cloacina-tenant-env`. `connection = "standing"` in the package selects
    them. `made` is what `credentials` gave."""
    return {
        "MYSQL_STANDING_HOST": host(namespace),
        "MYSQL_STANDING_PORT": str(PORT),
        "MYSQL_STANDING_USER": name(tenant),
        "MYSQL_STANDING_DATABASE": name(tenant),
        # A pod of the suite with no certificate that a client trusts.
        "MYSQL_STANDING_SSLMODE": "disable",
        # A worker keeps few connections open: the pod serves every agent.
        "MYSQL_STANDING_POOL_SIZE": "2",
        PASSWORD_VAR: made[PASSWORD_VAR],
    }


def procedure_sql():
    """The statement that makes the procedure of a tenant's database."""
    return "\n".join([
        f"CREATE PROCEDURE IF NOT EXISTS {PROCEDURE}(IN p_run VARCHAR(128), IN p_tenant VARCHAR(64))",
        "BEGIN",
        f"  INSERT INTO {TABLE} (run_id, tenant) VALUES (p_run, p_tenant);",
        "END",
    ])


def setup_sql(passwords):
    """The script of the `mysql` client that makes the user, the database,
    the table and the procedure of each tenant (`passwords`: tenant ->
    password). It can run again: it makes what is absent and sets each
    password."""
    lines = []
    for tenant in sorted(passwords):
        mine, password = name(tenant), passwords[tenant]
        if not provider_services.CREDENTIAL.match(password or ""):
            raise ValueError(f"the password of {tenant} is not in the form of `credentials`")
        # `_` in the database name of a GRANT stands for any character.
        pattern = mine.replace("_", "\\_")
        lines += [
            f"CREATE DATABASE IF NOT EXISTS `{mine}`;",
            f"CREATE USER IF NOT EXISTS '{mine}'@'%' IDENTIFIED BY '{password}';",
            f"ALTER USER '{mine}'@'%' IDENTIFIED BY '{password}';",
            # A tenant's user reads its table and calls its procedure. The
            # procedure writes with the rights of the user that made it.
            f"GRANT SELECT, EXECUTE ON `{pattern}`.* TO '{mine}'@'%';",
            f"USE `{mine}`;",
            f"CREATE TABLE IF NOT EXISTS {TABLE} (id BIGINT AUTO_INCREMENT PRIMARY KEY, "
            "run_id VARCHAR(128) NOT NULL, tenant VARCHAR(64) NOT NULL, "
            "at TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), "
            f"KEY {TABLE}_run (run_id));",
            "DELIMITER //",
            procedure_sql() + "//",
            "DELIMITER ;",
        ]
    return "\n".join(lines) + "\n"


def setup_args(namespace):
    """`kubectl` arguments that run a script of the `mysql` client from
    stdin in the pod. The script holds the passwords, so it never is an
    argument; the client reads the root password from the pod's own
    environment."""
    return ["exec", "-i", "-n", namespace, f"deploy/{NAME}", "--",
            "sh", "-c", f'MYSQL_PWD="${ROOT_PASSWORD}" exec mysql -uroot']


def manifests(namespace, root_password, sql, image=IMAGE):
    """The pod's Secret (the root password and the setup script), its
    Deployment and its Service."""
    labels = dict(LABELS)
    return [
        {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
         "metadata": {"name": INIT_SECRET, "namespace": namespace, "labels": labels},
         "stringData": {ROOT_PASSWORD: root_password, INIT_FILE: sql}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {
             "replicas": 1,
             # One server: never two pods on the same data.
             "strategy": {"type": "Recreate"},
             "selector": {"matchLabels": labels},
             "template": {
                 "metadata": {"labels": labels},
                 "spec": {
                     # uid 999 is the mysql user of the image.
                     "securityContext": {"runAsNonRoot": True, "runAsUser": 999, "fsGroup": 999,
                                         "seccompProfile": {"type": "RuntimeDefault"}},
                     "containers": [{
                         "name": "mysql",
                         "image": image,
                         "imagePullPolicy": "IfNotPresent",
                         # A small server: no binary log, a small buffer pool,
                         # no performance schema.
                         "args": ["--skip-log-bin", "--innodb-buffer-pool-size=64M",
                                  "--performance-schema=OFF", "--max-connections=100"],
                         "ports": [{"containerPort": PORT, "name": "mysql"}],
                         "env": [
                             {"name": ROOT_PASSWORD, "valueFrom": {"secretKeyRef": {
                                 "name": INIT_SECRET, "key": ROOT_PASSWORD}}},
                             # The root user logs in from inside the pod only.
                             {"name": "MYSQL_ROOT_HOST", "value": "localhost"}],
                         # The server listens on TCP only after the image ran
                         # the setup script.
                         "readinessProbe": {
                             "exec": {"command": ["mysqladmin", "ping", "-h", "127.0.0.1",
                                                  "--silent"]},
                             "initialDelaySeconds": 10, "periodSeconds": 5},
                         "securityContext": {"allowPrivilegeEscalation": False,
                                             "capabilities": {"drop": ["ALL"]}},
                         "resources": {"requests": {"cpu": "50m", "memory": "256Mi"},
                                       "limits": {"cpu": "500m", "memory": "768Mi"}},
                         "volumeMounts": [
                             {"name": "data", "mountPath": "/var/lib/mysql"},
                             {"name": "init", "mountPath": "/docker-entrypoint-initdb.d",
                              "readOnly": True}],
                     }],
                     "volumes": [
                         {"name": "data", "emptyDir": {"sizeLimit": "2Gi"}},
                         {"name": "init", "secret": {
                             "secretName": INIT_SECRET,
                             "items": [{"key": INIT_FILE, "path": INIT_FILE}]}}],
                 }}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {"selector": labels,
                  "ports": [{"port": PORT, "targetPort": PORT, "name": "mysql"}]}},
    ]


def agent_egress_policy(tenant, namespace):
    """A NetworkPolicy of the tenant's namespace that lets its agents reach
    the MySQL pod. Policies add up: the agents keep the egress of their
    other policies."""
    return {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": f"{NAME}-egress",
                         "namespace": workload.agent_namespace(tenant),
                         "labels": {"cloacina.managed": "true"}},
            "spec": {
                "podSelector": {"matchLabels": {"app.kubernetes.io/name": "cloacina-agent"}},
                "policyTypes": ["Egress"],
                "egress": [{
                    "to": [{"namespaceSelector": {"matchLabels": {
                                "kubernetes.io/metadata.name": namespace}},
                            "podSelector": {"matchLabels": dict(LABELS)}}],
                    "ports": [{"protocol": "TCP", "port": PORT}]}]}}
