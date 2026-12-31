# Cloacina test suites — the `test` command group and its subgroups.
from harness.cargo import pin_toolchain

from . import (
    all,  # noqa: F401
    auth,  # noqa: F401
    coverage,  # noqa: F401
    integration,  # noqa: F401
    macros,  # noqa: F401
    metrics_format,  # noqa: F401
    unit,  # noqa: F401
)
from .bdd import publish as bdd_publish  # noqa: F401
from .bdd import standing as bdd_standing  # noqa: F401
from .bdd import upgrade as bdd_upgrade  # noqa: F401
from .e2e import build_jobs as e2e_build_jobs  # noqa: F401
from .e2e import cli, compiler, k8s_fleet, k8s_leader, sdk_contract, ui_e2e, ws  # noqa: F401
from .e2e import compose as e2e_compose  # noqa: F401
from .e2e import fleet as e2e_fleet  # noqa: F401
from .e2e import fleet_long_task as e2e_fleet_long_task  # noqa: F401
from .e2e import fleet_pools as e2e_fleet_pools  # noqa: F401
from .e2e import fleet_workers as e2e_fleet_workers  # noqa: F401
from .e2e import graph_runner as e2e_graph_runner  # noqa: F401
from .e2e import graph_runner_kafka as e2e_graph_runner_kafka  # noqa: F401
from .e2e import measure_cache as e2e_measure_cache  # noqa: F401
from .e2e import service_tutorial as e2e_service_tutorial  # noqa: F401
from .e2e import signed_publish as e2e_signed_publish  # noqa: F401
from .e2e import signed_revoke as e2e_signed_revoke  # noqa: F401
from .soak import daemon, server  # noqa: F401
from .soak import fleet as soak_fleet  # noqa: F401
from .soak import fleet_actuator as soak_fleet_actuator  # noqa: F401
from .soak import graph_runner as soak_graph_runner  # noqa: F401
from .soak import k8s_fleet as soak_k8s_fleet  # noqa: F401

# For each lane: a lane builds packages in folders outside the repository.
pin_toolchain()
