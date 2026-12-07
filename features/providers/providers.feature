# CLOACINA-T-1394 (COLLIERY-I-0704). Driver: `angreal test bdd standing
# --chart-actuator --chapter providers` (see ../README.md). It runs on the
# standing deployment, beside its workload.
#
# Each team runs one workflow whose tasks are members of six providers:
# postgres, http, slack, fs, duckdb and pagerduty. The HTTP, Slack and
# PagerDuty members call the receiver of the suite, which keeps each call.
# The Postgres members use the Postgres pod of the suite. The checker's rules
# of this chapter (`.angreal/test/bdd/suite/rules/providers.py`) judge every
# run of the workload, all the time; these scenarios show each promise once.
#
# A provider member prints no mark. "Ran once" is counted from what a start
# did: a call that the receiver kept, a row in the team's table.
#
# The disturbance `provider_away` of the schedule stops the receiver and the
# Postgres pod of the suite. No scenario does that: the checker's rules
# `providers.service_away` and `providers.service_back` judge each stop.
#
# A scenario tagged @gap does not hold today. It still runs. The second tag
# names the Kairos task that owns the gap, or is @unfiled when no task owns
# it yet.
@providers
Feature: Each team's provider tasks run one time and are retried as their provider says

  A team publishes a workflow with a task for each of six providers. Each
  task runs one time for each attempt. A service that a task calls gets one
  call for each attempt. After an error of the service, the task is retried
  as the contract of its provider says.

  Background:
    Given the standing workload runs for team A, team B and team C
    And the provider package of each team is in service
    And the provider receiver answers

  Scenario: A run by hand uses each provider one time
    When team A starts the provider workflow by hand
    Then the run of the provider workflow completes
    And each provider task of the run has one attempt
    And the receiver got one HTTP call, one Slack call and one PagerDuty call of the run
    And the run read back what it wrote with Postgres, fs and DuckDB

  Scenario: After a planned error of the receiver, a provider task is retried as its provider says
    When a run of team B with a planned error of the receiver has ended
    Then each planned error of the receiver in team B's runs was retried as the contract of its provider says
    And the receiver got one call for each attempt of team B's provider tasks
