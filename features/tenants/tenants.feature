# CLOACINA-T-1113. Driver: `angreal test bdd standing --chapter tenants`.
#
# The Tenants row of the behaviour suite. Several teams share one server;
# each scenario shows once, on the standing deployment, that one team reaches
# nothing of another. The checker's rules of the chapter
# (`.angreal/test/bdd/suite/rules/tenants.py`) judge the first five on every
# pass: the checker's own calls across tenants (`suite/tenant_wall.py`) and
# the probe job that the self-driving workflow of each team starts four times
# an hour (`examples/fixtures/standing-probe-py`).
#
# Every refusal has its control: the same call with the team's own key gets
# past the wall. A refusal with no control could be a broken route. The probe
# reports names, counts and status codes only, never a secret value, a key or
# a file's content.
#
# The fixes this chapter proves: CLOACINA-T-1016, CLOACINA-T-1050,
# CLOACINA-T-1051, CLOACINA-T-1052, CLOACINA-T-1053, CLOACINA-T-1055 (the
# keys and the agent routes); CLOACINA-T-1081 (a task reads only the secrets
# its package declares); CLOACINA-T-1033 (the agent's token and key).
#
# Scenarios 8 and 9 hold what the publish chapter's scenario 8 held alone
# (CLOACINA-T-1194): an agent key on another team's packages by digest and on
# the routes outside the agent set, and a task that names another team's
# secret. Since CLOACINA-T-1033 a task has no agent key, so scenario 8 uses
# the agent keys the suite holds. The checker does not make these calls.
#
# The ten claims of the ADR on tenant code, CLOACINA-A-0019, are in the same
# row of the report. Their scenarios are in
# `features/tenant_code/tenant_code_boundary.feature` (CLOACINA-T-1079,
# `angreal test bdd standing --chart-actuator --chapter tenant_code`), one
# for each claim, in the order of the ADR:
#
#   1. A Rust package's load-time code never runs in the server process: scenario 1.
#   2. A Python package's import never runs in the server process: scenario 2.
#   3. A default chart install runs no packaged work in the server process: scenario 3.
#   4. A graph firing with no agent fails with a reason: scenario 4.
#   5. A poll trigger's code runs on the tenant's agent: scenario 5.
#   6. Native provider and Python accumulator or reactor code do not run in
#      the server; a WASM provider runs under its grants: scenario 6.
#   7. A package of public is treated as a package of a named tenant: scenario 7.
#   8. A tenant's compiler holds a credential that opens only that tenant's
#      build tables: scenario 8, and the rule `tenant_code.build_role_reach`.
#   9. A package built before the change runs after an upgrade, or is shown
#      as not loaded: scenario 9.
#  10. A query from a tenant's pool on another tenant's schema is refused by
#      Postgres: scenario 10, and the rule `tenant_code.tenant_pool_role`.
#
# Scenario 7 needs a compiler made by the chart or by the server's
# actuator: run it with `--chart-actuator`. The compilers the driver applies
# itself have no NetworkPolicy.
#
# A scenario tagged @gap does not hold today. It still runs. The second tag
# names the Kairos task that owns the gap. When such a scenario passes, the
# run says so loudly: remove the tags then. A scenario that fails on a run
# stays here, tagged with the task that owns its gap.
@tenants
Feature: A key or a task of one team reaches nothing of another team

  Three teams share one server. Each has its own tenant, keys, secrets,
  agents and compiler. A key of one team does nothing in another team's
  tenant, and a task of one team cannot read another team's packages or
  secrets, nor its own agent's credentials.

  Background:
    Given a shared orchestrator runs in Kubernetes with three teams, each with its own agents
    And each team has the packages and the secrets of the standing workload

  Scenario: A key of one team does nothing in another team's tenant
    When each team uses its read, write and admin keys on each other team's tenant
    Then no team can read another team's packages, package source, executions, secrets or keys
    And no team can run another team's job
    And no team can publish a package to another team
    And the same calls succeed with the team's own key

  Scenario: An agent key of one team cannot act as an agent of another team
    Given each team has an agent key that no agent uses
    When each team uses its agent key on an agent of each other team
    Then the other team's agent refuses the heartbeat, the result and the take-over of its id
    And the other team's agent's delivery stream does not open
    And an ack of another team's delivery row on the team's own stream is refused
    And the other team's agents keep their heartbeat

  Scenario: A task of one team cannot read another team's packages or secrets
    When team A runs the probe job, looking for team B
    Then the probe task found nothing of team B in its environment or on its disk
    And the probe task could not reach the orchestrator's database

  Scenario: A task reads only the secrets its package declares
    When team A runs the probe job, looking for team B
    Then the probe task read the secret its package declares
    And the probe task was refused a secret of team A that its package does not declare

  Scenario: A task can read neither its agent pod's token nor its agent's key
    When team A runs the probe job, looking for team B
    Then the probe task could not read its pod's service account token
    And the probe task found no value of its agent's key in any environment it can read
    And the probe task did not run in its agent's process and could not open its agent's memory

  Scenario: A package signed by a key its team trusts loads, and another team's key is refused
    Given team A and team B each trust a signing key of their own
    When team A publishes its ledger job signed by team A's key
    Then the publish is accepted and the ledger job runs to the end in team A
    When team A publishes its ledger job signed by team B's key
    Then the publish is refused because team A does not trust the key

  Scenario: Only the allowed pods reach the server API, the compiler and Postgres
    When a pod with no allowed label tries the server API, each compiler and Postgres
    Then that pod reaches none of them
    When a pod with the label the chart allows tries the server API and Postgres
    Then that pod reaches both
    When a pod of a team's agent namespace tries the server API and Postgres
    Then that pod reaches the server API and not Postgres

  Scenario: An agent key of one team fetches no package of another team and opens no route outside the agent routes
    Given each team has an agent key that no agent uses
    And each team has a built package that no other team has
    When each team uses its agent key on the artifact, source and providers of each other team's package
    Then each of those fetches is refused
    And each team's agent key fetches its own team's package on the same routes
    When each team uses its agent key on its own packages, secrets and keys, the agent roster, the tenant list and the compiler status
    Then the agent key is refused on each of them
    And the team's admin key reads its own packages, secrets, keys and agent roster

  Scenario: A task cannot get another team's secret by naming it
    Given team B keeps a secret whose name team A does not have
    When team A runs the probe job with its declared secret bound to the name of team B's secret
    Then the probe task did not read that secret
    And team B's own key finds that secret in team B
