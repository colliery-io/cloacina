---
title: "CI and the Merge Queue"
description: "The two tiers of the CI checks, the merge queue, the label full-ci, and the repository settings that turn the queue on."
sidebar:
  order: 65
---

The CI checks of a pull request are in the workflow `.github/workflows/ci.yml`. The workflow has two tiers. The fast tier runs on each push to a pull request. The heavy tier runs one time, in the merge queue, on the result of the merge with `main`.

## The two tiers

| Tier | Jobs |
|---|---|
| Fast | Detect Changes, Quick Checks (format and lint), Repository Checks (Helm chart lint, the [release gate](../release-gate/), the provider guard), OpenAPI Spec Drift, UI Checks, Unit Tests, Macro Tests, Compiler Tests, Crate Tests, the docs build |
| Heavy | Feature Builds, Integration Tests, Server Tests (sqlite feature), Metrics Format, Provider Tests, HTTP Provider Tests, the examples and the tutorials, Helm chart e2e, Fleet E2E, CLI E2E, Signing E2E, AWS Emulator, Images |

The heavy tier runs in three cases:

- The run is in the merge queue (the event `merge_group`).
- The pull request has the label `full-ci`.
- The repository variable `MERGE_QUEUE` is not `on`. Then each pull request and each push to `main` runs the two tiers.

When `MERGE_QUEUE` is `on`, a push to `main` runs the fast tier only. The merge queue ran the heavy tier on the same files. The docs workflow (`.github/workflows/docs.yml`) still publishes the site on a push to `main`.

## Which jobs run

The job `Detect Changes` reads the files that the change touches. Then the script `.github/scripts/ci-plan.sh` decides the tier and the jobs. Its log shows one line for each job. A job runs only when the change touches its paths. For example, a change to the docs only runs the docs build and the release gate, and no Rust job. This is the same in the merge queue.

The jobs Fleet E2E, CLI E2E, Signing E2E, AWS Emulator and Images are workflows that `ci.yml` calls. The list of paths of each one is a filter of the job `Detect Changes`.

The base branch of a pull request also decides some jobs. The jobs that build the Rust crates run for a pull request to `main` or to `develop`. The release gate runs for a pull request to `main` or to an integration branch (`burn-down-*`). The jobs that `ci.yml` calls run for each base branch.

## The check `CI result`

The last job of the workflow is `CI result`. It needs each job of the two tiers. It fails when a job failed or when GitHub cancelled a job. A job that the workflow skipped passes. `CI result` is the only check that the ruleset on `main` requires.

When you add a job to `ci.yml`, add it to the `needs` list of `CI result`. If you do not, a failure of the new job does not stop a merge.

## The label `full-ci`

Add the label `full-ci` to a pull request to run the heavy tier before the merge queue. Use it for a change that you think can break a heavy job, for example a change to a Helm chart or to a provider.

The job `Detect Changes` reads the labels when it starts. If you add the label after a push, start the workflow again: on the page of the run, select **Re-run all jobs**. The next push also uses the label. To stop the heavy tier, remove the label.

## Merge a pull request

1. Push your change. The fast tier runs.
2. When `CI result` passes and the review is complete, select **Merge when ready**.
3. GitHub puts the pull request in the merge queue and makes a commit of your change on the current `main`. The two tiers run on that commit.
4. If `CI result` passes, GitHub merges the commit. If it fails, GitHub removes the pull request from the queue. Correct the fault, push, and add the pull request to the queue again.

## Turn the merge queue on

A repository administrator does these steps in the GitHub settings. The workflow does not change a setting.

1. Create the label `full-ci` (**Issues**, then **Labels**).
2. Make sure that `main` contains the workflow with the `merge_group` trigger. Without it, the queue waits for a check that does not start.
3. Create a ruleset for the branch `main` (**Settings**, then **Rules**, then **Rulesets**). Turn on **Require merge queue**. Turn on **Require status checks to pass** and add the check `CI result`. Add no other check.
4. Set the repository variable `MERGE_QUEUE` to `on` (**Settings**, then **Secrets and variables**, then **Actions**, then **Variables**).

Do steps 3 and 4 at the same time. With the variable only, no heavy job runs before a merge. With the ruleset only, each heavy job runs two times: on the pull request and in the queue.

To turn the queue off, delete the variable `MERGE_QUEUE` and disable the ruleset.

## Caches

A job in the merge queue cannot write a cache that a pull request can read. The runs on `main` write those caches: the fast tier on each push, and the heavy jobs in the nightly workflow.
