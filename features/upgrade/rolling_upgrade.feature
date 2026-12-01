# CLOACINA-T-1046. Driver: `angreal test bdd upgrade` (see features/README.md).
#
# The scenarios run in order on one deployment. The first sets up the
# previous release, the second upgrades it in the order of the compatibility
# promise, and each later scenario is one check of the upgrade, by name. A
# check whose evidence the upgrade did not give says "cannot judge".
#
# Check 4 of the task's note n-1 (a task in the server process) has no
# scenario: tenant work runs on agents only (CLOACINA-A-0019).
@upgrade
Feature: A rolling upgrade with runs in flight

  An operator upgrades a shared orchestrator from one release to the next
  while two teams run work on it. The steps follow the upgrade order of the
  compatibility promise: back up the database; scale the compilers to zero
  and stop package uploads; upgrade the servers one replica at a time; start
  the compilers of the new release; upgrade the agents; upgrade cloacinactl.
  Packages built by the previous release and the work in flight carry on.

  Background:
    Given the previous release runs in Kubernetes with two server replicas, a compiler and an agent for each team

  Scenario: Two teams run work on the previous release
    Given team A and team B each have a Rust and a Python package, published with the previous release's cloacinactl
    And team A and team B each have a schedule that fires every minute
    When team A and team B each start a long task on an agent
    Then each long task is running on an agent of the previous release
    And each schedule fired before the upgrade

  Scenario: The upgrade follows the order of the compatibility promise
    When the operator backs up the database
    And the operator scales the compilers to zero and stops package uploads
    And the operator upgrades the servers one replica at a time to the build under test
    And the operator starts the compilers of the build under test
    And each team runs a short task on its agent of the previous release
    And the long tasks end
    And the previous release's cloacinactl lists runs and publishes a version
    And the operator upgrades the agents to the build under test
    And the operator upgrades cloacinactl to the build under test
    Then the servers report the release of the build under test
    And every agent that runs is of the build under test

  Scenario: Migrations reach every schema and no server replica exits
    Then every schema has the newest migration of the build under test
    And every schema records the release of the build under test
    And no server replica of the build under test restarted

  Scenario: The previous server stays ready and logs no SQL error during the roll
    Then each server replica of the previous release was ready until it was stopped
    And the server API answered on each probe during the roll
    And no server replica of the previous release logged an SQL error

  Scenario: A long task in flight across the server roll runs one time
    Then each long task was running when the last server replica of the previous release stopped
    And each long task completed
    And the server recorded one attempt of each long task
    And the body of each long task started one time

  Scenario: Each schedule fires once for each minute of the upgrade
    Then each schedule fired one time for each minute from before the backup to after the agents were upgraded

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
