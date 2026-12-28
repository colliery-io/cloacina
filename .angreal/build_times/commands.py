"""build-times — how long the builds of this repository take, here and in CI."""

import json
import os
import shutil
import subprocess

import angreal  # type: ignore
from harness import build_times as times
from harness.cargo import pin_toolchain
from harness.output import flush_each_line, print_section_header
from harness.paths import REPO_ROOT

build_times = angreal.command_group(name="build-times", about="measure the build times, here and in CI")

# Each build is clean: it has a target folder of its own, which the command
# removes at the end. `target/` stays as it is.
TARGET = REPO_ROOT / "target" / "build-times"
BUILDS = {
    "build": ["build", "--workspace"],
    "test": ["test", "--no-run", "-p", "cloacina", "-p", "cloacina-server", "-p", "cloacina-server-fleet"],
}
# The larger build, of the tests, takes 19 GiB (2026-12-26). The rest keeps the
# disk above 20 GiB.
FREE_GIB = 40


def _load() -> str:
    return " ".join(f"{load:.1f}" for load in os.getloadavg())


def _workspace_crates() -> set[str]:
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=REPO_ROOT, capture_output=True, text=True, check=True,
    )
    return {package["name"] for package in json.loads(metadata.stdout)["packages"]}


def _measure(name: str, crates: set[str], top: int) -> None:
    command = ["cargo", *BUILDS[name], "--timings"]
    before = _load()
    try:
        subprocess.run(command, cwd=REPO_ROOT, env={**os.environ, "CARGO_TARGET_DIR": str(TARGET)}, check=True)
        found = times.units((TARGET / "cargo-timings" / "cargo-timing.html").read_text())
    finally:
        shutil.rmtree(TARGET, ignore_errors=True)
    print_section_header(" ".join(command))
    print(f"Total: {times.end_of_build(found) / 60:.1f} min. Load average (1, 5, 15 min) before: {before}; after: {_load()}\n")
    print(times.table(("Crate", "Units", "Seconds"), times.crate_rows(found, crates)))
    print()
    print(times.table(("Unit", "Seconds", "Features"), times.unit_rows(found, crates, top)))


@build_times()
@angreal.command(
    name="local",
    about="time a clean workspace build and a clean test build, for each crate",
    when_to_use=["measuring a change of the build", "finding the crate that a build waits for"],
    when_not_to_use=["while other builds run: they change the times", "with less than 40 GiB of free disk"],
)
@angreal.argument(name="only", long="only", takes_value=True, required=False, help="one of the two: build or test")
@angreal.argument(name="top", python_type="int", long="top", takes_value=True, required=False, help="how many units to list (default 25)")
def local(only: str | None = None, top: int | None = None) -> None:
    """Run the clean builds with `cargo --timings`, and print their tables."""
    flush_each_line()
    if only is not None and only not in BUILDS:
        raise SystemExit(f"--only is one of: {', '.join(BUILDS)}")
    free = shutil.disk_usage(REPO_ROOT).free / 2**30
    if free < FREE_GIB:
        raise SystemExit(f"{free:.0f} GiB of disk are free; the builds need {FREE_GIB} GiB")
    pin_toolchain()
    crates = _workspace_crates()
    wrapper = os.environ.get("RUSTC_WRAPPER", "as in the cargo configuration of the user")
    print(f"Machine: {os.cpu_count()} CPUs, {free:.0f} GiB free. Compiler wrapper: {wrapper}")
    for name in [only] if only else BUILDS:
        _measure(name, crates, 25 if top is None else top)


def _gh(path: str) -> str:
    # The bytes of a log are not all UTF-8.
    return subprocess.run(
        ["gh", "api", path], cwd=REPO_ROOT, capture_output=True, text=True, errors="replace", check=True
    ).stdout


@build_times()
@angreal.command(
    name="ci",
    about="time each job of a CI run and its slow steps, and count the compiles of cloacina",
    when_to_use=["comparing a CI run with the baseline", "finding the job that sets the time of a run"],
    when_not_to_use=["a run that is not finished"],
)
@angreal.argument(name="run", required=True, help="the id of the run: the number in its URL")
@angreal.argument(name="step_minutes", python_type="float", long="step-minutes", takes_value=True, required=False, help="list the steps that took this long or longer (default 1.0)")
def ci(run: str, step_minutes: float | None = None) -> None:
    """Read the jobs and the logs of the run with `gh`, and print the tables."""
    flush_each_line()
    limit = 1.0 if step_minutes is None else step_minutes
    actions = "repos/{owner}/{repo}/actions"
    jobs, page = [], 1
    while True:
        part = json.loads(_gh(f"{actions}/runs/{run}/jobs?per_page=100&page={page}"))
        jobs += part["jobs"]
        if len(jobs) >= part["total_count"] or not part["jobs"]:
            break
        page += 1
    if any(job["status"] != "completed" for job in jobs):
        raise SystemExit(f"the run {run} is not finished")
    ran = times.jobs_that_ran(jobs)
    print_section_header(f"CI run {run}")
    print(f"Wall clock: {times.wall_clock(ran):.1f} min, {len(ran)} jobs, {sum(map(times.minutes, ran)):.0f} job minutes\n")
    print(times.table(("Job", "Minutes", "In the queue"), [(job["name"], times.minutes(job), times.queued(job)) for job in ran]))
    slow = [
        (job["name"], step["name"], times.minutes(step))
        for job in ran for step in job["steps"] if times.minutes(step) >= limit
    ]
    print(f"\nSteps of {limit:g} min or more:\n")
    print(times.table(("Job", "Step", "Minutes"), slow))
    found = [(job["name"], *row) for job in ran for row in times.compiles(job, _gh(f"{actions}/jobs/{job['id']}/logs"))]
    print(f"\nThe crate cloacina in the logs, {len(found)} times:\n")
    print(times.table(("Job", "Step", "Cargo says"), found))
