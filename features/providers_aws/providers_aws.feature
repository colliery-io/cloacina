# CLOACINA-T-1396 (COLLIERY-I-0704). Driver: `angreal test bdd standing
# --chart-actuator --chapter providers_aws` (see ../README.md). It runs on
# the standing deployment, beside its workload.
#
# Each team runs one workflow whose tasks are members of the four AWS
# providers: s3, glue, athena and iceberg. The members call the AWS Emulator
# of the suite, through the relay of its pod. The checker's rules of this
# chapter (`.angreal/test/bdd/suite/rules/providers_aws.py`) judge every run
# of the workload, all the time; this scenario shows each promise once.
#
# A provider member prints no mark, and the emulator keeps no list of its
# calls. What a member did is what a later member of the same run read back.
#
# The disturbance `provider_away` of the schedule stops the pod of the
# emulator. No scenario does that: the checker's rules
# `providers_aws.service_away` and `providers_aws.service_back` judge each
# stop.
#
# A scenario tagged @gap does not hold today. It still runs. The second tag
# names the Kairos task that owns the gap, or is @unfiled when no task owns
# it yet.
@providers_aws
Feature: Each team's AWS provider tasks run one time and read back what they wrote

  A team publishes a workflow with tasks of the s3, glue, athena and iceberg
  providers. Each task runs one time for each attempt. A run writes one
  object, the tables it needs and one Iceberg snapshot, in the bucket and the
  database of its team. A task of the run reads back the row with the id of
  the run.

  Background:
    Given the standing workload runs for team A, team B and team C
    And the AWS package of each team is in service
    And the AWS Emulator has the bucket of each team

  Scenario: A run by hand uses each AWS provider one time
    When team A starts the AWS workflow by hand
    Then the run of the AWS workflow completes
    And each AWS provider task of the run has one attempt
    And the run wrote one object, the Glue table and one Iceberg snapshot in team A's bucket and database
    And the run read back the row with its id from the result of the Athena query
