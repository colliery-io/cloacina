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
| Heavy | Debug Binaries, Feature Builds, Integration Tests, Server Tests (sqlite feature), Metrics Format, Provider Tests, HTTP Provider Tests, the examples and the tutorials (with Python Wheel), Helm chart e2e, Fleet E2E, CLI E2E, Signing E2E, AWS Emulator, Images |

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

The examples jobs obey the same rule. The job `Build Cache` gives its build to the other examples jobs of the run as an artifact, not as a cache. The folder `target/compiler-e2e-cache` of the examples shards has no cache: a restored folder from before a change to the provider interface made an example fail.

### The keys

The Rust jobs use the action `Swatinem/rust-cache`. The action caches the crates that cargo downloads and the compiled dependencies. It does not cache the compiled crates of this repository.

| Key | Contents | The job that saves it |
|---|---|---|
| `cloacina-workspace` | The dependencies of the debug builds in the root `target` folder | `Build Caches (cloacina-workspace)` |
| `cloacina-wheel` | The dependencies of the release build of the cloaca wheel | `Build Caches (cloacina-wheel)` |
| `cloacina-quick-checks` | The clippy output of Quick Checks | Quick Checks, on `main` |

UI Checks has a cache of the folder `ui/target`. Each run restores it, and a run on `main` saves it.

These jobs read `cloacina-workspace`:

- Debug Binaries
- Integration Tests (rust, postgres) and Server Tests
- Compiler Tests, Crate Tests and OpenAPI Spec Drift
- the nightly jobs that build the root crates

The restore of this cache takes 1 to 2 minutes. The cache holds the dependencies only, and the crate `cloacina` is most of the compile time of a job. Thus the cache helps only a job that compiles the dependencies more than one time, with different features. In some jobs the restore takes longer than the cache saves. These jobs have no cache step: Unit Tests, the Feature Builds, Integration Tests (rust, sqlite), Provider Tests, HTTP Provider Tests and AWS Emulator. Measure before you add the cache to a job: compare the time of the step `Cache Rust dependencies` with the compile time that the job saves.

Fleet E2E, CLI E2E, Signing E2E and Metrics Format read `cloacina-workspace` only when they build their own binaries (see [Builds that jobs share](#builds-that-jobs-share)).

The Python Integration Tests and the job Python Wheel read `cloacina-wheel`.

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

A build that no job on `main` can save gets no cache step. Examples are the target folders of the provider crates, Macro Tests and the coverage job.

The restored cache of `cloacina-workspace` uses several GB of the runner's disk. A job that reads it also has the step `./.github/actions/free-disk-space`.

### The image builds of Helm chart e2e

Helm chart e2e has no build cache: the three images and the kind cluster need the runner's disk. The job builds `cloacinactl` itself. It does not wait for the job Debug Binaries, because it is the longest job of a run.

The three image builds have no layer cache between runs. Each Dockerfile copies all the files before its one `cargo build` command. Thus a later run can use the compiled layer only when it has the same files, and a change to a chart changes the files.

Inside one job, the builds share BuildKit cache mounts. A cache mount is a folder that BuildKit keeps between the builds of one job. It is not a layer, it is not in the image, and it uses none of the 10 GB of the Actions cache.

The three Dockerfiles share the mount of the cargo registry. The `cloacina-server` and `cloacina-agent` Dockerfiles also share the mount of the `target` folder, because they have the same base image. Thus the agent build uses the dependencies that the server build compiled. The compiler Dockerfile has a different base image and its own `target` folder.

A release build of one image starts with empty mounts and gives the same image.

A layer cache between runs needs a registry. That is a decision about the packages of the repository, and the maintainers did not make it.

### Measure the caches

This command lists each cache with its ref and its size:

```bash
gh api --paginate "repos/colliery-io/cloacina/actions/caches?per_page=100" \
  --jq '.actions_caches[] | [.ref, (.size_in_bytes / 1048576 | floor), .key] | @tsv'
```

After a run of `Build Caches` on `main`, the list shows the keys of the table on `refs/heads/main`. A pull request run adds no entry that starts with `v0-rust-`.

## Builds that jobs share

Some jobs of one run need the same build. One job makes the build and uploads it as an artifact. The other jobs download it. An artifact is not in the 10 GB of the Actions cache, and GitHub deletes it after one day.

### The job `Debug Binaries`

The job builds the debug binaries `cloacina-server`, `cloacina-compiler`, `cloacinactl` and `cloacina-agent` one time for a run. Each binary has its own `cargo build -p` command, as in the angreal tasks. These jobs download the artifact `debug-binaries` and build none of the four:

- Fleet E2E, CLI E2E and Signing E2E
- Metrics Format
- Integration Tests (rust, postgres), for its auth tests
- the examples shards (Rust Example Tests)

The job runs when one of these jobs runs. A run that has no such job (the nightly run, a manual run of one workflow) builds the binaries in each job, as before.

To use the binaries in a new job:

1. In `ci.yml`, add `debug-binaries` to the `needs` list of the job. In the script `ci-plan.sh`, add the output of the job to the condition of `debug_binaries`.
2. Install libpq and Python 3.12 in the job. The binaries link the two libraries.
3. Add the step `uses: ./.github/actions/prebuilt-binaries` after the checkout. The step puts the binaries in `target/debug` and sets `CLOACINA_PREBUILT_BINARIES=1`.
4. In the angreal task, call `prebuilt_binaries("<name>", ...)` from `.angreal/utils.py` before the `cargo build` command, and do not build when it returns `True`. With no variable the function returns `False`, and the task builds as on your machine.

### The job `Python Wheel`

The job builds the cloaca wheel with the default features one time for a run. Python Tutorial Tests and the example `python-workflow` install it. The variable `CLOACINA_PREBUILT_WHEEL_DIR` gives the folder of the wheel to the task.

The Python Integration Tests do not use this wheel. Each one builds a wheel with the features of one backend (`postgres,macros` or `sqlite,macros`).

### The examples shards

Each `cargo run` example has its own lock file and, by default, its own `target` folder. The job `Build Cache` builds the root crates one time and uploads the `target` folder as the artifact `examples-build`. The tutorials job and the shards unpack it with the step `./.github/actions/examples-build`. The shards set `CARGO_TARGET_DIR` to this root `target` folder. Thus the examples of one shard compile their dependencies one time.

### Add a test lane

A test lane is a job that runs `cargo test`. Only one lane builds each test program of this repository, with the features of that lane. For this reason no lane takes its test programs from a different job. Each lane compiles the crates of this repository.

1. Add the job to `ci.yml` or to `cloacina.yml`. Add the cache `cloacina-workspace` only if it saves time (see [Add a job to a key](#add-a-job-to-a-key)).
2. Give the job a tier: add an output to `ci-plan.sh` and read it in the `if` of the job.
3. Add the job to the `needs` list of `CI result`.
4. If the job starts one of the four binaries, use the job `Debug Binaries`.

### The provider jobs

The certify harnesses of AWS Emulator, Provider Tests and HTTP Provider Tests build cloacina in the root `target` folder (`CARGO_TARGET_DIR` on the step). Thus one job builds cloacina one time. Each harness has its own lock file, so the cache `cloacina-workspace` gives it nothing.

The DuckDB provider compiles DuckDB from its C++ source. The S3 tests of the DuckDB provider run in `Provider Tests (cloacina-provider-duckdb)`, which starts the AWS Emulator for them. Thus only one job compiles DuckDB.
