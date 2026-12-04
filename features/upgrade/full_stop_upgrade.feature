# CLOACINA-T-1368. Driver: `angreal test bdd upgrade --mode full-stop` (see
# features/README.md).
#
# The upgrade to 0.13.0 is a full stop: the steps of "The upgrade from 0.12 to
# 0.13.0" in docs/src/content/docs/how-to/service/deploying-to-kubernetes.md.
# The checks are those of the rolling feature, with the meaning note n-5 of
# CLOACINA-T-1046 gives them across a stop:
#
# - Check 2 (the previous server stays ready during the roll) does not apply:
#   no server runs during the stop. It has no scenario. Nor has the race of
#   two replicas that migrate in a roll, nor agents against mixed servers.
# - Check 3: the long task is in flight when the servers stop; the new start
#   takes over its open dispatch, and it runs one time.
# - Check 5: the minutes of the downtime follow the schedule's catch-up
#   policy. A Rust package listed as needing a new build is not loaded after
#   the stop, so its schedule fires again only after a new build.
# - Checks 7, 8, 9 are as in a roll.
# - Not a failure: the computation graph state of named tenants starts empty
#   once, and pending run-finished notices of `public` stay in `public`. No
#   step counts them.
#
# Check 4 (a task in the server process) has no scenario: tenant work runs on
# agents only (CLOACINA-A-0019).
@upgrade
Feature: A full-stop upgrade with runs in flight

  An operator upgrades a shared orchestrator to a release that cannot roll
  from the one before. Two teams run work on it. The operator stops package
  uploads and scales every server and compiler to zero, backs up the
  database, upgrades the chart with the values of the new release, waits for
  the first start of the new servers, starts the compilers again, gives the
  agents it runs keys of the role agent, then upgrades the agents and
  cloacinactl. The service is down between the stop and the first start.

  Background:
    Given the previous release runs in Kubernetes with two server replicas, a compiler and an agent for each team

  Scenario: Two teams run work on the previous release before the stop
    Given team A and team B each have a Rust and a Python package, published with the previous release's cloacinactl
    And team A and team B each have a schedule that fires every minute
    Then each schedule fired before the upgrade
    When team A and team B each start a long task on an agent
    Then each long task is running on an agent of the previous release

  Scenario: The full-stop upgrade follows the Kubernetes steps
    When the operator stops package uploads and scales the servers and the compilers to zero
    And the operator backs up the database
    And the operator upgrades the chart to the build under test with the values of the build under test
    And the operator waits for the first start of the build under test
    And the operator starts the compilers of the build under test
    And the operator gives each agent it runs a key of the role agent
    And each team runs a short task on its agent of the previous release
    And the long tasks end
    And the previous release's cloacinactl lists runs and publishes a version
    And the operator upgrades the agents to the build under test
    And the operator upgrades cloacinactl to the build under test
    Then the servers report the release of the build under test
    And every agent that runs is of the build under test
    And the chart of the build under test refused the values of the previous release until they said where tenant tasks run

  Scenario: Migrations reach every schema at the first start and no server replica exits
    Then every schema has the newest migration of the build under test
    And every schema records the release of the build under test
    And the first start moved the global tables to cloacina_global and checked the tenant migrations
    And no server replica of the build under test restarted

  Scenario: A long task in flight across the stop runs one time
    Then each long task was running when the servers stopped
    And each long task completed
    And the server recorded one attempt of each long task
    And the body of each long task started one time

  Scenario: Each schedule fires once for each minute, and the downtime follows the catch-up policy
    Then each schedule fired one time for each minute before the stop, and after it as its catch-up policy says

  Scenario: Agents of the previous release work for the new server before they are upgraded
    Then the agents of the previous release kept their heartbeat with the new server
    And the short task of each team completed on an agent of the previous release

  Scenario: Packages of the previous release run, or are listed as needing a new build
    Then the Rust package of each team loads the plugin interface of the build under test, or is listed as needing a new build
    And the Rust package of each team runs on its schedule after the upgrade, unless it is listed
    And the Python package of each team runs after the upgrade

  Scenario: The previous release's cloacinactl works against the new server
    Then the previous release's cloacinactl listed the runs of each team
    And the version that the previous release's cloacinactl published came into service

  Scenario: A run started after the upgrade finishes
    When each team starts its Python job and its Rust job by hand
    Then each Python run completes
    And each Rust run completes, unless its package is listed as needing a new build
