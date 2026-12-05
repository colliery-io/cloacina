# CLOACINA-T-1395 (COLLIERY-I-0704). Driver: `angreal test bdd standing
# --chart-actuator --chapter mysql` (see ../README.md). It runs on the
# standing deployment, beside its workload.
#
# Each team runs one workflow whose two provider tasks are members of the
# MySQL provider. They use the MySQL pod of the suite: the write task calls a
# stored procedure that writes one row for each call, and the read task
# counts the rows of the run. The checker's rules of this chapter
# (`.angreal/test/bdd/suite/rules/mysql.py`) judge every run of the workload,
# all the time; these scenarios show each promise once.
#
# A provider member prints no mark. "Ran once" is counted from the rows.
#
# A scenario tagged @gap does not hold today. It still runs. The second tag
# names the Kairos task that owns the gap, or is @unfiled when no task owns
# it yet.
@mysql
Feature: Each team's MySQL tasks write one row for each attempt and are retried after a transient error

  A team publishes a workflow that writes a row with the MySQL provider and
  reads it back. The write task writes one row for each attempt. After a
  transient error of the MySQL server, the retry policy of the task starts
  the task again, and the run completes.

  Background:
    Given the standing workload runs for team A, team B and team C
    And the MySQL package of each team is in service

  Scenario: A run by hand writes one row and reads it back
    When team A starts the MySQL workflow by hand
    Then the run of the MySQL workflow completes
    And each MySQL task of the run has one attempt
    And the run read back one row that it wrote with MySQL

  Scenario: After the planned deadlock of the MySQL pod, the write task is retried and the run completes
    When a run of team B with the planned deadlock of the MySQL pod has ended
    Then the write task of each such run of team B has two attempts and two rows, and the run completed
