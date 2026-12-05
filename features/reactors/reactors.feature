# CLOACINA-T-1393 (COLLIERY-I-0704). Driver: `angreal test bdd standing
# --chart-actuator --chapter reactors` (see ../README.md). It runs on the standing deployment,
# beside its workload.
#
# Each team runs one reactor on its own agents (the graph runner of
# COLLIERY-I-0689). Its sources: a Kafka stream accumulator on the team's
# topic of the standing Redpanda broker, and a polling accumulator. The
# self-driving workflow produces events to the topic and injects events
# through the API on every run. The checker's rules of this chapter
# (`.angreal/test/bdd/suite/rules/reactors.py`) judge every event of the
# workload, all the time; these scenarios show each promise once.
#
# A scenario tagged @gap does not hold today. It still runs. The second tag
# names the Kairos task that owns the gap, or is @unfiled when no task owns
# it yet.
@reactors
Feature: Each team's reactor runs on its own agents and fires on every event

  A team publishes a reactor with a Kafka source and a polling source. The
  orchestrator runs it on one agent of the team, stores its checkpoints, and
  moves it to another agent of the team when its agent dies. Every event
  reaches a firing at least once; the broker's committed offset never passes
  a stored checkpoint.

  Background:
    Given the standing workload runs for team A, team B and team C
    And the reactor package of each team is in service

  Scenario: Each team's reactor runs on one of its own agents
    Then the reactor of each team has an owner agent of that team
    And the consumer group of each team's reactor reads that team's topic

  Scenario: An event produced to the topic and an event injected through the API both fire
    When team A produces an event to its topic
    And team A injects an event through the API
    Then both events are in a firing of team A's reactor within five minutes
    And no produced event of team A below the committed offset is missing from a stored firing

  Scenario: The owner of a reactor dies, and an event sent while it moves still fires
    Given the reactor of team B has an owner agent
    When the owner agent of team B's reactor is killed with no time to stop
    And team B injects an event through the API
    Then the reactor of team B has another owner at a higher epoch
    And the injected event is in a firing of team B's reactor within five minutes
