"""The helm values of the servers that the behaviour suite installs: the values
of `harness.k3s.server_values`, changed for each chapter."""

from harness.k3s import server_values

from .suite import rollout

# A 32-byte KEK, base64 — so the secrets routes answer instead of 503. This is
# a throwaway test key, never a real one.
SECRET_KEK = "YmRkLXB1Ymxpc2gta2VrLWJkZC1wdWJsaXNoLWsxMjM="


def fleet_server_values(tag, agent_ref, chart_actuator, compiler_ref=None):
    """The e2e server values, plus fleet executor + a secret KEK.

    With `chart_actuator` false the server runs with `fleet.actuator=none` and
    the driver applies the agents (`PublishWorld.deploy_agent`).

    The e2e harness runs the server with the default executor (no task reaches
    an agent) and no KEK (the secrets routes answer 503). The publishing spec
    needs both, so we append them to the extraEnv the e2e values already open.
    """
    base = server_values(tag, agent_ref)
    # Let tenant creation bring up one agent, so a publish has somewhere to run
    # without a separate provision call. The e2e values set 0.
    zero = '{name: CLOACINA_INITIAL_AGENTS, value: "0"}'
    assert zero in base, "the e2e server values changed: CLOACINA_INITIAL_AGENTS not found"
    base = base.replace(zero, '{name: CLOACINA_INITIAL_AGENTS, value: "1"}')
    assert "  actuator: kubernetes\n" in base, "the e2e server values changed: actuator not found"
    if not chart_actuator:
        # CLOACINA-T-1075: the driver runs the agents; the chart must be told.
        base = base.replace(
            "  actuator: kubernetes\n", "  actuator: none\n  externalAgents: true\n"
        )
    else:
        # The server's actuator makes each tenant's compiler (CLOACINA-T-1034),
        # with what the driver's own manifest gave it: the test image as it is
        # built (it carries the workspace and a warm target directory, and
        # runs as root, so not hardened), a release build, the workspace for
        # the unpublished crates. The ref may carry a digest
        # (CLOACINA-T-1293): the tag keeps it.
        compiler_repository, compiler_tag = rollout.split_ref(compiler_ref)
        base = base.replace(
            "  actuator: kubernetes\n",
            "  actuator: kubernetes\n"
            "  compiler:\n"
            "    enabled: true\n"
            "    image:\n"
            f"      repository: {compiler_repository}\n"
            f"      tag: {compiler_tag}\n"
            "    cargoFlags: [build, --release, --lib]\n"
            "    devWorkspace: /workspace\n"
            "    targetDir: /workspace/target\n"
            "    hardened: false\n"
            "    egress: all\n",
        )
    extra = (
        '    - {name: CLOACINA_DEFAULT_EXECUTOR, value: "fleet"}\n'
        f'    - {{name: CLOACINA_SECRET_KEK, value: "{SECRET_KEK}"}}\n'
    )
    return base + extra


def with_kept_database(values):
    """The values with a Postgres that keeps its data when its pod restarts."""
    kept = "  persistence:\n    enabled: false\n"
    assert kept in values, "the e2e server values changed: postgres persistence not found"
    assert "replicaCount" not in values, "the e2e server values set replicaCount themselves"
    return values.replace(kept, "  persistence:\n    enabled: true\n")
