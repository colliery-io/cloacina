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

## Build caches

GitHub gives the repository 10 GB for all its caches. When the caches are larger, GitHub removes the caches with the oldest last read.

A run can read the caches of its own ref and the caches of `main`. A pull request cannot read a cache that a different pull request saved. A run in the merge queue has its own branch. It reads the caches of `main`. No other run reads the caches that it saves.

For these reasons only a run on `main` saves a build cache. Each pull request and each run in the merge queue restores, and does not save.

The examples jobs have one exception. The job `Build Cache` saves the cache `examples-build` on each ref, because the other examples jobs of the same run restore it. The examples shards save the cache `compiler-e2e` in the same way.

### The keys

The Rust jobs use the action `Swatinem/rust-cache`. The action caches the crates that cargo downloads and the compiled dependencies. It does not cache the compiled crates of this repository.

| Key | Contents | The job that saves it |
|---|---|---|
| `cloacina-workspace` | The dependencies of the debug builds in the root `target` folder | `Build Caches (cloacina-workspace)` |
| `cloacina-wheel` | The dependencies of the release build of the cloaca wheel | `Build Caches (cloacina-wheel)` |
| `cloacina-quick-checks` | The clippy output of Quick Checks | Quick Checks, on `main` |

UI Checks has a cache of the folder `ui/target`. Each run restores it, and a run on `main` saves it.

These jobs read `cloacina-workspace`:

- Unit Tests, the Rust Integration Tests, Server Tests, Metrics Format and the Feature Builds
- Compiler Tests, Crate Tests and OpenAPI Spec Drift
- Fleet E2E, CLI E2E and Signing E2E
- Provider Tests and HTTP Provider Tests, for the loader tests and the certify harnesses
- the nightly jobs that build the root crates

The Python Integration Tests and the Python tutorials read `cloacina-wheel`.

### The job `Build Caches`

The workflow `.github/workflows/build-caches.yml` has one leg for each of the first two keys. `ci.yml` calls it on a push to `main` that changes Rust code, and the nightly workflow calls it each night. A leg restores its key. If the key is there for the current lock file, the leg stops. If not, the leg runs the build commands of the jobs that read the key, and saves the result.

One job saves each key. If many jobs save one key, the first job to end saves. Then the cache holds only the dependencies of that job.

After a change to `Cargo.lock` or to a `Cargo.toml`, the key is new. Until `Build Caches` saves it on `main`, a job restores the cache of the lock file before and compiles the dependencies that changed.

### Add a job to a key

1. Put the step `- uses: ./.github/actions/free-disk-space` after the checkout. Then put this step after the step that installs Rust:

   ```yaml
   - name: Cache Rust dependencies
     uses: Swatinem/rust-cache@v2
     with:
       shared-key: "cloacina-workspace"
       save-if: false
   ```

2. Do not set the inputs `workspaces`, `cache-targets` or `cache-bin`. GitHub puts the list of cached folders in the key.
3. Make sure that the workflow of the job has the three variables `CARGO_NET_RETRY`, `CARGO_NET_GIT_FETCH_WITH_CLI` and `CARGO_HTTP_MULTIPLEXING`, with the values of `build-caches.yml`. Do not set a different variable whose name starts with `CARGO` or `RUST` on the job: set it on the step that needs it. The action puts these variables in the key.
4. Add the build command of the job to the step of the key in `build-caches.yml`. For a test, add `--no-run`. Use the same packages and features as the job.

If step 2 or step 3 is wrong, the job gets no cache and shows no error. To check, open the step `Cache Rust dependencies` in the log of the job. The line `Restored from cache key "..." full match: true` shows a hit. The line `No cache found.` shows that the key of the job is different.

A build that no job on `main` can save gets no cache step. Examples are the target folders of the provider crates, AWS Emulator, Macro Tests and the coverage job.

The restored cache of `cloacina-workspace` uses several GB of the runner's disk. A job that reads it also has the step `./.github/actions/free-disk-space`.

### The image builds of Helm chart e2e

Helm chart e2e has no build cache: the three images and the kind cluster need the runner's disk. The three image builds have no layer cache. Each Dockerfile copies all the files before its one `cargo build` command. Thus a later run can use the compiled layer only when it has the same files, and a change to a chart changes the files.

### Measure the caches

This command lists each cache with its ref and its size:

```bash
gh api --paginate "repos/colliery-io/cloacina/actions/caches?per_page=100" \
  --jq '.actions_caches[] | [.ref, (.size_in_bytes / 1048576 | floor), .key] | @tsv'
```

After a run of `Build Caches` on `main`, the list shows the keys of the table on `refs/heads/main`. A pull request run adds no entry that starts with `v0-rust-`.
