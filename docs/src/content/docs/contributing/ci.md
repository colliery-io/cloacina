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
| Fast | Detect Changes, Quick Checks (format, lint and the source checks), Repository Checks (Helm chart lint, the [release gate](../release-gate/), the provider guard, the checks of outside addresses), OpenAPI Spec Drift, UI Checks, Unit Tests, Macro Tests, Compiler Tests, Crate Tests, the docs build |
| Heavy | Debug Binaries, Release Images, Feature Builds, Integration Tests, Server Tests (sqlite feature), Metrics Format, Provider Tests, HTTP Provider Tests, the examples and the tutorials (with Python Wheel), Helm chart e2e, Build Jobs e2e, Fleet E2E, CLI E2E, Signing E2E, AWS Emulator, Images, Release Artifacts |

The heavy tier runs in three cases:

- The run is in the merge queue (the event `merge_group`).
- The pull request has the label `full-ci`.
- The repository variable `MERGE_QUEUE` is not `on`. Then each pull request and each push to `main` runs the two tiers.

The job `CI images` is not in a tier. It runs only when a job of the run uses a prebuilt image that the registry does not have (see [Prebuilt CI images](#prebuilt-ci-images)).

When `MERGE_QUEUE` is `on`, a push to `main` runs the fast tier only. The merge queue ran the heavy tier on the same files. The docs workflow (`.github/workflows/docs.yml`) still publishes the site on a push to `main`.

## Which jobs run

The job `Detect Changes` reads the files that the change touches. Then the script `.github/scripts/ci-plan.sh` decides the tier and the jobs. Its log shows one line for each job. A job runs only when the change touches its paths. For example, a change to the docs only runs Quick Checks, the docs build and the release gate. This is the same in the merge queue.

A change to the root `Cargo.toml`, the root `Cargo.lock` or `rust-toolchain.toml` changes the build of each crate in the folder `crates/`. In the heavy tier, such a change runs each job that builds these crates. These are the jobs of the heavy tier in the table above. A version bump changes the root `Cargo.toml`, so it runs them too.

Quick Checks runs for a change to `crates/`, `examples/`, `providers/`, `docs/`, `scripts/` or `.angreal/`. Its two source checks read these folders. `scripts/check_old_codes.py` refuses a new old Metis code. `scripts/check_dead_code_allows.py` refuses a module-wide `allow(dead_code)`, and an item `allow(dead_code)` with no `//` reason. Each script has an allow-list of the current occurrences; `--update` writes it again. The check of the old codes also fails when a file has fewer codes than its allow-list gives: remove a code, then run `--update`.

Quick Checks also runs the unit tests of the developer harness, and `.angreal/harness/structure.py`. That script checks the structure of the harness: no lane imports a second lane, and no test removes the volume of the development database. The rules are in `.angreal/README.md`.

Quick Checks also runs the unit tests of the scripts and of the angreal task code: each `test_*.py` under `scripts/tests/` and `.angreal/`. A new test file needs a step that names it, or a place in the folder of a runner (`.angreal/harness/tests/run.py`, `.angreal/test/bdd/suite/tests/run.py`). `scripts/check_test_files_run.py` fails when no step runs one of these files.

The workflow `.github/workflows/workflow-files.yml` checks each workflow file with actionlint and shellcheck. It runs for a change to `.github/`. It is not a job of `ci.yml`: when GitHub refuses a workflow file, it starts no job of `ci.yml`, and the pull request shows no failed check. `angreal lint workflows` runs the same check. The versions and the checksums are in `.angreal/harness/actionlint.py`.

Repository Checks also runs the two checks that open an outside address. `scripts/check_install_address.py` opens the address of the install command. `scripts/check_package_links.py` opens each link in the Helm chart files and the Python package files. They run on a pull request that changes a file that they read, for each base branch.

These two checks do not run in the merge queue, and they do not run on a push. There, a fault of the other server fails a change that did not cause it. The job `Outside addresses answer` of the nightly workflow also runs them, each night and before a release. The nightly workflow and the provider wave workflow also read the latest release of the repository (`scripts/check_latest_release.py --live`).

A request of these checks that fails gets more tries: `scripts/fetch_retry.py` has the rule. A server error (HTTP 5xx), a timeout and a connection reset get four tries, with waits of 2, 5 and 10 seconds. HTTP 408, 425 and 429 get four tries too. A host name that does not resolve gets two tries. A different HTTP status, such as 404, fails at once. The provider guard reads crates.io with the same rule, and it stays in the merge queue: it needs the answer to judge the change.

A step that downloads a tool with `curl` writes to a file and tries again: `curl -fsSL --retry 5 --retry-all-errors --retry-connrefused -o <file> <address>`. A `curl` that writes to a pipe has `--retry 5 --retry-connrefused` only. With `--retry-all-errors`, a new try after the first bytes writes those bytes to the pipe a second time.

`scripts/check_download_retries.py` (Quick Checks) reads each workflow, each action, each CI script and each Dockerfile. It fails on a `curl` of an outside address that has no `--retry`. A `curl` of a server that the job started needs none, and a package named `curl` in an install list is not a download. A download from Python in an angreal task uses `fetch_retry.fetch`.

Unit Tests and Crate Tests each use two runners. The unit tests of `cloacinactl` have one, because they compile the crate `cloacina` with other features. The tests of `cloacina-python` have one, because they take about as long as the tests of the other crates together.

The jobs Fleet E2E, CLI E2E, Signing E2E, AWS Emulator and Images are workflows that `ci.yml` calls. The list of paths of each one is a filter of the job `Detect Changes`.

The base branch of a pull request also decides some jobs. Some jobs run only for a pull request to `main` or to `develop`. These are Quick Checks, Helm chart lint, OpenAPI Spec Drift, UI Checks and the jobs that build the Rust crates. The release gate runs for a pull request to `main` or to an integration branch: a branch whose name starts with `burn-down-` or with `colliery-i-`. The jobs that `ci.yml` calls run for each base branch. The label `full-ci` takes these limits away: see [A pull request into an integration branch](#a-pull-request-into-an-integration-branch).

## The check `CI result`

The last job of the workflow is `CI result`. It needs each job of the two tiers. `CI result` is the only check that the ruleset on `main` requires.

A job passes with the result `success`. A job with the result `skipped` passes only when the plan did not select it. Each other result fails the check. For example, GitHub gives a called workflow the result `abandoned` when one of its jobs gets no runner. Run the failed jobs again in that case. The script is `.github/scripts/ci-result.sh`.

When you add a job to `ci.yml`, add it to the `needs` list of `CI result`. If you do not, a failure of the new job does not stop a merge. The script finds the output of the job in the plan by the job id, with `_` for `-`. If the output has a different name, add the name to the table in the script.

GitHub does not start a job after a skipped job, unless the `if` of the job has a status check such as `!cancelled()`. GitHub skips the job `CI images` in most runs. Thus each job that has `ci-images` in its `needs` has `!cancelled()` in its `if`. Its `if` also names the result that it needs of each other job, for example `needs.debug-binaries.result == 'success'`. The jobs of the workflows that `ci.yml` calls have `!cancelled()` for the same reason.

## The label `full-ci`

Add the label `full-ci` to a pull request to run the heavy tier before the merge queue. Use it for a change that you think can break a heavy job, for example a change to a Helm chart or to a provider.

The job `Detect Changes` reads the labels when it starts. You can add the label to an open pull request. Then the workflow `.github/workflows/full-ci-label.yml` starts the CI run of the head commit again. The new attempt has the full plan. If the run is in progress and made its plan before the label, the workflow cancels it first.

If you push after you add the label, the workflow does nothing: the CI run of the push reads the label. A label that is not `full-ci` starts no CI run.

The workflow cannot start a run again for a pull request from a fork. There, a maintainer selects **Re-run all jobs** on the page of the run.

The next push also uses the label. To stop the heavy tier, remove the label: the next run has the fast tier only.

### A pull request into an integration branch

An integration branch collects the pull requests of one piece of work before it goes to `main`. Its name starts with `burn-down-` or with `colliery-i-`. Without the label, a pull request into an integration branch runs only the release gate, the docs build and the jobs that `ci.yml` calls. Thus a change to Rust code, to a script, to a chart or to a workflow gets no check there.

With the label `full-ci`, the base branch does not change the plan. The pull request has the plan of a pull request into `main` with the label. The fast tier and the heavy tier run, for the paths that the change touches. To get the full plan:

1. Open the pull request into the integration branch.
2. Add the label `full-ci`, when you open the pull request or later.
3. Wait for `CI result`.

A change to the docs only does not need the label.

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

## Prebuilt CI images

Some jobs need a build that changes only when a lock file or a pinned version changes. A prebuilt image holds such a build. The images are packages on `ghcr.io`, with the name `ghcr.io/colliery-io/cloacina-ci-<name>`. They are not in the 10 GB of the Actions cache. They are not release images.

| Image | Contents | The jobs that use it |
|---|---|---|
| `deps` | The compiled third-party crates of the root crates, for the debug builds of the jobs, and the crate files that cargo downloaded | Debug Binaries, Integration Tests (rust, postgres), Server Tests, Compiler Tests, Crate Tests, OpenAPI Spec Drift, HTTP Provider Tests, Provider Tests (cloacina-provider-postgres), AWS Emulator (standing), the job `Build Cache` of the examples, and the nightly jobs that build the root crates. Unit Tests, the Feature Builds, Integration Tests (rust, sqlite) and the other provider jobs do not use it: the crate `cloacina` is most of their compile time, and the step takes longer than it saves |
| `duckdb` | The compiled third-party crates of the DuckDB provider and of its certify harness. DuckDB is one of them: its debug build and its release build | Provider Tests (cloacina-provider-duckdb) |
| `aws-emulator` | The image that `providers/aws-emulator/Dockerfile` builds | AWS Emulator, Provider Tests (cloacina-provider-duckdb) |
| `server-deps`, `agent-deps`, `compiler-deps` | The stage `deps` of the Dockerfile of a release image: the third-party crates, compiled in release mode | Release Images, the nightly Upgrade job (`server-deps`) |

The files of the images are in the folder `ci/images/`. The workflow `.github/workflows/ci-images.yml` builds them.

### How a tag is computed

The tag of an image is a hash of the inputs of the image. The script `ci/images/tags.sh` computes it from the files of the checkout. The same inputs give the same tag in each run. Thus a run uses an image that a different run built, and a pull request that changes an input gets its own image.

| Image | Inputs |
|---|---|
| `deps` | The skeleton of the root crates, the folder `ci/images/deps/`, and the scripts `skeleton.py`, `prune.sh` and `push-data.sh` |
| `duckdb` | The skeleton of the root crates, of the DuckDB provider and of its certify harness, the folder `ci/images/duckdb/`, and the same three scripts |
| `aws-emulator` | `providers/aws-emulator/Dockerfile` |
| `server-deps`, `agent-deps`, `compiler-deps` | The skeleton of the root crates, the Dockerfile of the release image, `skeleton.py` and `prune.sh` |

The root crates are the crates of the folder `crates/`, with the `Cargo.toml` and the `Cargo.lock` at the root. Their skeleton is each `Cargo.toml`, the `Cargo.lock`, `rust-toolchain.toml`, and an empty source file for each target. The script `ci/images/skeleton.py` makes it. A change to a source file does not change the skeleton, and does not change a tag. A change to a dependency, to a feature list or to the Rust version changes it.

This command shows the tag of each image for your checkout:

```bash
ci/images/tags.sh
```

### When an image is built

The job `Detect Changes` computes the tags and asks the registry for each one. The job `CI images` builds an image when these three conditions are true:

- The registry does not have the tag.
- A job of the run uses the image.
- The run can push a package. A pull request from a fork cannot.

The jobs that use an image wait for `CI images`. In most runs each tag is there, and `CI images` does not run.

The jobs `deps` and `duckdb` of `ci-images.yml` do not build in a container. They build on the runner, with the same steps as the jobs that use the image. Thus they have the same system packages, the same Python and the same Rust version. A build script of a dependency records the Python and the system libraries that it found. The jobs that use the image run on the runner, so the image must come from a runner.

The job puts the skeleton at the path of a checkout. Then it runs the cargo commands of `ci/images/<name>/build.sh`. Then it puts the `target` folders in an image that holds only files.

The skeleton has empty source files. The script `ci/images/prune.sh` removes the output of the crates of this repository from the image. Thus a job always compiles them from the real source files.

### How a job uses an image

A job uses an image with the step `./.github/actions/ci-image`:

```yaml
- name: Compiled dependencies (CI image)
  uses: ./.github/actions/ci-image
  with:
    image: deps
```

Put the step after the checkout and before the first cargo command. The step computes the tag, pulls the image and copies the files into the checkout and into `~/.cargo`. Then cargo compiles only the crates of this repository. For `aws-emulator`, the step gives the image the tag that `angreal aws-emulator up` starts, and the task builds nothing. For a `*-deps` image, the step pulls nothing: its output `reference` is the value of the build argument `DEPS_IMAGE`.

The jobs do not run in a container. Most of them start containers (the backing services, the AWS Emulator, a kind cluster) and connect to them on `localhost`.

If the image is not there, the step prints a notice and the job builds all by itself. The step does not fail a job.

A job that is in `ci.yml` must also wait for the image. Add `ci-images` to its `needs`, and write its `if` as the section [The check `CI result`](#the-check-ci-result) describes.

### A pull request from a fork

A pull request from a fork cannot push a package, so it builds no image. It can read a public package. Thus it uses each image whose tag is in the registry. If it changes an input of an image (for example `Cargo.lock`), the tag is new and no image has it. Then each job builds its dependencies itself, and takes more time. No job fails for this reason.

### Add a build to an image

When you add a job that builds the root crates with a new set of packages or features, add its cargo command to `ci/images/deps/build.sh`. For a test, use `cargo test --no-run` with the same packages and features. Without the command, the job compiles the dependencies that only it uses.

A change to a file of `ci/images/deps/` changes the tag, and the next run builds the image. To build an image again with no other change, change the number of the line `epoch` in its `build.sh`.

### Add a tool or a system package

The images hold no tool and no system package. A job installs its tools with its own steps (for example `./.github/actions/apt-install` and `./.github/actions/install-angreal`), as before. A step that installs a tool takes 5 to 30 seconds, and an image with the tools takes as much time to pull.

If a dependency compiles against a new system library (a `-dev` package), do these steps:

1. Install the package in each job that builds the dependency.
2. Install the package in the job `compiled` of `ci-images.yml`.
3. Change the number of the line `epoch` in `ci/images/deps/build.sh` (and in `ci/images/duckdb/build.sh`, if the DuckDB provider uses the library).

### The builds of the release images

Each Dockerfile of a release image (`Dockerfile`, `docker/Dockerfile.agent`, `deploy/docker/compiler.Dockerfile`) has a stage `deps`. The stage compiles the third-party crates from the skeleton of the root crates. The last build stage starts from it, copies the real source files and compiles the crates of this repository. A change to a source file does not change the stage `deps`.

In CI the stage `deps` is a prebuilt image (`server-deps`, `agent-deps`, `compiler-deps`). The job Release Images gives it to the build with the build argument `DEPS_IMAGE`. Thus the layer with the dependencies is in the registry, and not in the Actions cache. The nightly Upgrade job does the same for the server image. The nightly build of the server image exports no layers to the Actions cache.

A build with no `DEPS_IMAGE` argument makes the stage itself. A release build, an arm64 build and a build on your machine do this. The result is the same image.

### The demo stack and the development compiler image

No job of `ci.yml` builds `docker/Dockerfile.demo` or `docker/Dockerfile.compiler`. The workflow `.github/workflows/demo-stack.yml` builds the two each Sunday. Each build compiles the root crates in release mode, which takes long. So the workflow does not run on a pull request, in the merge queue or before a release.

The workflow builds the demo images and starts the stack with `angreal ui up`. Then it checks the result of the seed runs, and that each demo package builds. When you change one of these files, start the workflow by hand on your branch: `gh workflow run demo-stack.yml --ref <branch>`.

### Build Jobs e2e

Build Jobs e2e runs `scripts/build_jobs_e2e.py` on a kind cluster with two workers (`.github/kind/build-jobs-e2e.yaml`). The server builds the packages of each tenant as Kubernetes Jobs. The script checks the cap of 4 builds per tenant, the cluster cap and a build at its memory limit. It also checks a Job deleted by hand, the removal of the compiler Deployment of an older server, and the cache `volume` with `ReadWriteOnce`. It holds Jobs before they start with `kubectl cordon` on the workers, so it can count them. The job runs when the build code, the chart, the compiler or a workflow changes.

The script also checks the build limits of a package. The helm values set the build caps. A package with `[metadata.build]` gets its values in its Job, and in the maintenance Job after it. An upload over a cap gets `build_limits_refused`.

The script also checks the package sources of a tenant. A pod in the cluster serves, over HTTPS, a cargo registry with no login and git with a token (`scripts/build_jobs_e2e_sources.py`). A test CA that the script makes signs the certificate. The script gives the CA to the server only as its extra CA file (`extraCaBundle.configMap`). The compiler image does not trust the CA. Thus the fetch step reaches both sources only through the extra CA file.

The fixture `build-jobs-sources-rust` fetches from both sources. Its `build.rs` fails the build when the build step can read a token. A second tenant has a wrong token in the API settings. Its operator Secret `cloacina-package-sources-operator` has the right one, and the build uses the right one.

The script also checks the tenants file, the Secrets of a pool, workflow secrets and the members of a tenant (`scripts/build_jobs_e2e_tenants.py`). These checks use the agent image too. Each check makes its own tenants, and deletes them at the end:

- `tenantsfile`: the file declares the two tenants in `tenants.items`, and `cloacinactl tenant pool set` on a declared pool gets 409 `declared_in_tenants_file`. A new `memory_limit` in the values reaches the agent Deployment, and the server pods do not restart. The same holds for a ConfigMap in `tenants.existingConfigMap`, changed with `kubectl apply`. A tenant taken out of the file stays, with `undeclared`, and its agents run.
- `poolsecrets`: a pool gets the variables of its `secret_env` Secrets, and of `cloacina-tenant-env` unless `tenant_env` is false. Its `secret_files` Secret is a read-only file with mode 0440 that the agent can read. A missing Secret is in the `problems` of the pool and in the gauge `cloacina_pool_secret_missing`, with no crash loop; the Secret clears it. The script prints the kubelet messages and checks that the server's parser reads them.
- `workflowsecrets`: every pool of the tenant mounts a Secret with a canary value. The package that the file names gets the value in its task. Another package does not get it, and an audit row `secret.refused` records the refusal. The canary is not in a process of the agent, the logs, the API answers, the audit rows or a `pg_dump`.
- `members`: a Dex runs in the cluster, and the server logs in through it. A person whom the file lists in two tenants gets both at login. A person in no tenant gets 403 `identity_not_mapped`. A person taken out of a tenant in the file loses it at the next login.

`angreal test e2e build-jobs` runs the checks of build limits, package sources, the tenants file, pool Secrets, workflow secrets and members on a local k3s. The cluster has its own compose project and ports: `CLOACINA_K8S_API_PORT` (default 16443) and `CLOACINA_K8S_REGISTRY_PORT` (default 15050). The port-forward to the server uses `CLOACINA_K8S_FORWARD_PORT` (default 18197). The command builds the server, compiler and agent images from the checkout, and removes the cluster and the images at the end.

### List the images

This command lists the packages and shows if each one is public:

```bash
gh api "orgs/colliery-io/packages?package_type=container" \
  --jq '.[] | select(.name | startswith("cloacina-ci-")) | [.name, .visibility] | @tsv'
```

A run of this repository can read a private package of the repository with its token. A pull request from a fork can read only a public package.

## Build caches

GitHub gives the repository 10 GB for all its caches. When the caches are larger, GitHub removes the caches with the oldest last read.

A run can read the caches of its own ref and the caches of `main`. A pull request cannot read a cache that a different pull request saved. A run in the merge queue has its own branch. It reads the caches of `main`. No other run reads the caches that it saves.

For these reasons only a run on `main` saves a build cache. Each pull request and each run in the merge queue restores, and does not save.

The examples jobs obey the same rule. The job `Build Cache` gives its build to the other examples jobs of the run as an artifact, not as a cache. The folder `target/compiler-e2e-cache` of the examples shards has no cache: a restored folder from before a change to the provider interface made an example fail.

### The keys

Three jobs use the action `Swatinem/rust-cache`. The action caches the crates that cargo downloads and the compiled dependencies. It does not cache the compiled crates of this repository.

| Key | Contents | The job that saves it |
|---|---|---|
| `cloacina-wheel` | The dependencies of the release build of the cloaca wheel | `Build Caches (cloacina-wheel)` |
| `cloacina-quick-checks` | The clippy output of Quick Checks | Quick Checks, on `main` |

UI Checks has a cache of the folder `ui/target`. Each run restores it, and a run on `main` saves it.

The Python Integration Tests and the job Python Wheel read `cloacina-wheel`.

The debug builds of the root crates do not use the Actions cache. Their dependencies are in the image `deps`.

### The job `Build Caches`

The workflow `.github/workflows/build-caches.yml` saves the key `cloacina-wheel`. `ci.yml` calls it on a push to `main` that changes Rust code, and the nightly workflow calls it each night. The job restores the key. If the key is there for the current lock file, the job stops. If not, the job builds the wheel and saves the result.

After a change to `Cargo.lock` or to a `Cargo.toml`, the key is new. Until `Build Caches` saves it on `main`, a job restores the cache of the lock file before and compiles the dependencies that changed.

A job that reads the key must have the three variables `CARGO_NET_RETRY`, `CARGO_NET_GIT_FETCH_WITH_CLI` and `CARGO_HTTP_MULTIPLEXING`, with the values of `build-caches.yml`. Do not set a different variable whose name starts with `CARGO` or `RUST` on the job: set it on the step that needs it. Do not set the inputs `workspaces`, `cache-targets` or `cache-bin`.

The action puts the variables in the key, and GitHub puts the list of cached folders in the key. A job with a different key gets no cache and shows no error. To check, open the step of the action in the log of the job. The line `Restored from cache key "..." full match: true` shows a hit.

### Measure the caches

This command lists each cache with its ref and its size:

```bash
gh api --paginate "repos/colliery-io/cloacina/actions/caches?per_page=100" \
  --jq '.actions_caches[] | [.ref, (.size_in_bytes / 1048576 | floor), .key] | @tsv'
```

A pull request run adds no entry that starts with `v0-rust-`.

## Builds that jobs share

Some jobs of one run need the same build. One job makes the build and uploads it as an artifact. The other jobs download it. An artifact is not in the 10 GB of the Actions cache, and GitHub deletes it after one day.

All jobs of one run must use the same commit. On a pull request, this is the merge of the head commit into the target branch. Do not set `ref` to the head of the pull request on the step `actions/checkout`. The job then uses binaries of a different commit.

### The job `Debug Binaries`

The job builds the debug binaries `cloacina-server`, `cloacina-compiler`, `cloacinactl` and `cloacina-agent` one time for a run. One command builds the four: `cargo build --bin <name>` for each name, with no `-p`. Cargo then uses the features of all the crates, so the four binaries share one compile of the crate `cloacina`. A binary that you build alone with `--bin` is the same as the binary of this job. The Dockerfile of the server and the angreal tasks use the same command. These jobs download the artifact `debug-binaries` and build none of the four:

- Fleet E2E, CLI E2E and Signing E2E
- Metrics Format
- Integration Tests (rust, postgres), for its auth tests
- the examples shards (Rust Example Tests)
- Helm chart e2e and Build Jobs e2e, for `cloacinactl`

The job runs when one of these jobs runs. A run that has no such job (the nightly run, a manual run of one workflow) builds the binaries in each job, as before.

To use the binaries in a new job:

1. In `ci.yml`, add `debug-binaries` to the `needs` list of the job. In the script `ci-plan.sh`, add the output of the job to the condition of `debug_binaries`.
2. Install libpq and Python 3.12 in the job. The binaries link the two libraries.
3. Add the step `uses: ./.github/actions/prebuilt-binaries` after the checkout. The step puts the binaries in `target/debug` and sets `CLOACINA_PREBUILT_BINARIES=1`.
4. In the angreal task, call `prebuilt_binaries("<name>", ...)` from `.angreal/harness/binaries.py` before the `cargo build` command, and do not build when it returns `True`. With no variable the function returns `False`, and the task builds as on your machine.

### The job `Release Images`

The job builds the amd64 images `cloacina-server`, `cloacina-compiler` and `cloacina-agent` one time for a run, each on its own runner. Each image is an artifact with the name `release-image-<name>`. These jobs load the images and build none:

- Helm chart e2e
- Build Jobs e2e
- the amd64 builds of the job Images

The artifact is not in the registry. Thus a pull request from a fork has the images too, and no job must delete a tag.

To use the images in a new job:

1. In `ci.yml`, add `release-images` to the `needs` list of the job. In the script `ci-plan.sh`, add the output of the job to the condition of `release_images`.
2. Add the step `uses: ./.github/actions/release-images`. The step loads the images into Docker with the names `<name>:e2e`. The input `images` gives a shorter list.

### The job `Release Artifacts`

The workflow `.github/workflows/release-artifacts.yml` builds the wheels of `cloaca` and the archives of `cloacinactl`, as a release does. It publishes nothing. The release workflow calls it, and each job that publishes waits for it. `ci.yml` calls it when a change can change the libraries of these files. Such a change is in a `Cargo.toml`, the `Cargo.lock`, a `build.rs`, the workflow or its check.

The release files have libpq and OpenSSL in them (the cargo feature `bundled-libpq`). The feature is off in each other build.

The workflow builds the Linux files in the image `manylinux_2_28`, with the script `.github/scripts/build-on-old-glibc.sh`. The image uses the Rust toolchain of the runner, with the version in `rust-toolchain.toml`. It installs no toolchain. A Linux program does not start on a system with an older glibc than that of its build. The job then starts each Linux file on Debian 12, Ubuntu 22.04 and RHEL 9.

The script `scripts/check_linked_libraries.py` fails when a file loads a library that a system can be without, or needs a newer glibc than 2.28. With `--start`, it starts the file on a machine that has no libpq:

```sh
python3 scripts/check_linked_libraries.py dist/cloacinactl-*.tar.gz
python3 scripts/check_linked_libraries.py --start dist/cloacinactl-*.tar.gz
```

### The job `Python Wheel`

The job builds the cloaca wheel with the default features one time for a run. Python Tutorial Tests and the example `python-workflow` install it. The variable `CLOACINA_PREBUILT_WHEEL_DIR` gives the folder of the wheel to the task.

The Python Integration Tests do not use this wheel. Each one builds a wheel with the features of one backend (`postgres,macros` or `sqlite,macros`).

### The examples shards

Each `cargo run` example has, by default, its own `target` folder. Git ignores the lock files below `examples/`. An example with a committed lock file has other dependency versions, and cannot share a build with the others.

The job `Build Cache` builds the root crates one time and uploads the `target` folder as the artifact `examples-build`. The tutorials job and the shards unpack it with the step `./.github/actions/examples-build`. The shards set `CARGO_TARGET_DIR` to this root `target` folder. Thus the examples of one shard compile their dependencies one time.

All `cargo run` examples are in one shard, because they compile the same crate `cloacina`. The examples `fs-grant-demo` and `provider-guide` compile it with the WASM runtime and are in the other shard. `provider-guide` tests the provider crate that the page [Author a Constructor Provider](../../how-to/constructors/author-a-provider/) shows. The file `.angreal/harness/shards.py` has the rule.

### Add a test lane

A test lane is a job that runs `cargo test`. Only one lane builds each test program of this repository, with the features of that lane. For this reason no lane takes its test programs from a different job. The lane compiles the crates of this repository.

1. Add the job to `ci.yml` or to `cloacina.yml`. Add the step of [How a job uses an image](#how-a-job-uses-an-image) only if it saves time. The step takes about 1 minute, and the crate `cloacina` is most of the compile time of a job. If you add the step, add the cargo command of the job to the image (see [Add a build to an image](#add-a-build-to-an-image)).
2. Give the job a tier: add an output to `ci-plan.sh` and read it in the `if` of the job.
3. Add the job to the `needs` list of `CI result`.
4. If the job starts one of the four binaries, use the job `Debug Binaries`.

### Add a crate

The tests of `cloacina-storage` run in the same commands as the tests of `cloacina`. The tests of `cloacina-server-fleet` run in the same commands as the tests of `cloacina-server`. When you move code to a new crate, add `-p <crate>` to each command that ran its tests. If you do not, the tests do not run, and no job fails. Compare the number of tests before and after.

Name the default features of the new crate in the default features of the crate above it, for example `cloacina-storage/default` in `cloacina`. If you do not, `cargo test -p cloacina` and `cargo test -p cloacina -p cloacina-storage` have different features. Then cargo compiles almost all the crates again after each switch.

Also add the crate to these places:

- the path filters of `ci.yml`
- the publish order in `unified_release.yml`
- `ci/images/deps/build.sh`, if a job tests the crate with a command of its own
- the scripts that read a source path. Some scripts join a path from separate words, so a search for the full path does not find it.

### The provider jobs

A debug build of the runtime compiles each WASM provider with Cranelift when it loads the provider. The file `.cargo/config.toml` in the root of the repository builds Cranelift with optimization, also in a debug build. Without it, a loader test takes about 10 times as long. The file applies to each cargo command below the root, thus also to the providers, their certify harnesses and the examples.

The certify harnesses of AWS Emulator, Provider Tests and HTTP Provider Tests build cloacina in the root `target` folder (`CARGO_TARGET_DIR` on the step). Thus the harnesses of one job share one build of cloacina. Each harness has its own lock file, so the cache `cloacina-workspace` gives it nothing.

The loader tests in the same job build cloacina a second time, because they use other features. A harness must build cloacina as a user of the published crate does.

The DuckDB provider compiles DuckDB from the C++ source in the crate `libduckdb-sys` (the feature `bundled`). The S3 tests of the DuckDB provider run in `Provider Tests (cloacina-provider-duckdb)`, which starts the AWS Emulator for them. Thus only one job builds the DuckDB provider.

That job takes the image `duckdb`, which has DuckDB compiled from the same crate, and compiles no C++. The provider that a release ships does not change: it compiles DuckDB from the source.

With no image, the job compiles DuckDB two times. One debug build is for `cargo clippy` and `cargo test`. One release build is for the package of the certify harness. The step sets `CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG`. Without it, cargo compiles the crates that a build script uses with different settings in `cargo clippy` and in `cargo test`. Then the build script of `libduckdb-sys` runs one time for each command.

## Measure the build times

Two commands measure the build times. Use them before and after a change to a build or to a CI job.

- `angreal build-times ci <run>` reads a CI run that is complete. `<run>` is the number in the URL of the run. The command prints the time of each job, its time in the queue, and its slow steps. It also prints each step that compiles the crate `cloacina`. The command uses `gh`. It does not see a compile that runs in a pod, or a compile of a command that hides the output of cargo.
- `angreal build-times local` does a clean build of all the crates, then a clean build of the tests of `cloacina`, `cloacina-server` and `cloacina-server-fleet`. It prints the time of each crate and the slowest units with their features. It uses its own target folder and removes the folder at the end. It needs 40 GiB of free disk.

Stop the other builds before you use `angreal build-times local`. The command prints the load average, so that you can compare two results.
