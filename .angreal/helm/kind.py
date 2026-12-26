"""A kind cluster of its own for one lane."""

import uuid

from harness.processes import run


def kind_cluster_name() -> str:
    # Short suffix keeps repeated invocations from colliding.
    return f"cloacina-helm-{uuid.uuid4().hex[:6]}"


def wait_rollout(deploy_name: str, namespace: str, timeout: str = "5m") -> None:
    run([
        "kubectl", "rollout", "status",
        f"deployment/{deploy_name}",
        "-n", namespace,
        f"--timeout={timeout}",
    ])
