"""The rules of the chapter "upgrade" that need no cluster (CLOACINA-T-1046).

Which release is the previous version, whether a rolling upgrade from it is
in the compatibility promise, the pins of a Rust package, the name of the
`cloacinactl` tarball of a release, and how the checks read what the driver
recorded: the fires of a schedule, the lines of the API probe, the log lines
of a server. Standard library only; the unit tests are in
`suite/tests/test_upgrade.py`.
"""

from __future__ import annotations

import re

# The first release of the rolling upgrade promise
# (docs/src/content/docs/reference/compatibility-promise.md): the upgrade to
# 0.13.0 is a full stop.
FIRST_ROLLING = (0, 13, 0)
TAG = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")


def parse_version(text):
    """`v0.13.1` or `0.13.1` -> (0, 13, 1); anything else -> None."""
    match = TAG.match((text or "").strip())
    return tuple(int(part) for part in match.groups()) if match else None


def text_of(version):
    return ".".join(str(part) for part in version)


def default_previous(tags, build_version, head_tags=()):
    """The previous version of a build: the newest release tag of the same
    major that is older than the build. A tag with the build's own version
    counts as older when HEAD is past it (HEAD is not the tagged commit):
    after a release, the nightly run upgrades from that release.

    `tags` are tag names, `build_version` the workspace version, `head_tags`
    the tags on HEAD. Returns the tag name, or None."""
    build = parse_version(build_version)
    if build is None:
        raise ValueError(f"not a release version: {build_version!r}")
    on_head = {parse_version(tag) for tag in head_tags}
    best = None
    for tag in tags:
        version = parse_version(tag)
        if version is None or version[0] != build[0]:
            continue
        older = version < build or (version == build and version not in on_head)
        if older and (best is None or version > best[0]):
            best = (version, tag)
    return best[1] if best else None


def rolling_allowed(previous, build_version):
    """Whether the promise covers a rolling upgrade from `previous` to the
    build. Returns (True, "") or (False, the reason)."""
    old = parse_version(previous)
    new = parse_version(build_version)
    if old is None:
        return False, f"no release tag of the same major is older than {build_version}"
    if old < FIRST_ROLLING:
        return False, (f"the previous release {text_of(old)} is before {text_of(FIRST_ROLLING)}: "
                       f"the upgrade to {text_of(FIRST_ROLLING)} is a full stop, and the rolling "
                       f"promise starts there (reference/compatibility-promise)")
    if old[0] != new[0]:
        return False, f"{text_of(old)} and {text_of(new)} are of different majors"
    if new[1] - old[1] > 1:
        return False, (f"{text_of(old)} is more than one minor before {text_of(new)}: "
                       "upgrade one minor at a time")
    if old > new:
        return False, f"{text_of(old)} is newer than the build, {text_of(new)}"
    return True, ""


# The two ways the driver upgrades (CLOACINA-T-1368). `full-stop` follows the
# Kubernetes steps of the upgrade to 0.13.0: every server and compiler to
# zero, a backup, `helm upgrade` with the values of the new chart, the first
# start, then the compilers and the agents.
MODES = ("rolling", "full-stop")


def full_stop_allowed(previous, build_version):
    """Whether a full-stop upgrade from `previous` to the build is one the
    promise covers: the same major, one minor at a time, not newer than the
    build. Returns (True, "") or (False, the reason)."""
    old = parse_version(previous)
    new = parse_version(build_version)
    if old is None:
        return False, f"no release tag of the same major is older than {build_version}"
    if old[0] != new[0]:
        return False, f"{text_of(old)} and {text_of(new)} are of different majors"
    if new[1] - old[1] > 1:
        return False, (f"{text_of(old)} is more than one minor before {text_of(new)}: "
                       "upgrade one minor at a time")
    if old > new:
        return False, f"{text_of(old)} is newer than the build, {text_of(new)}"
    return True, ""


def allowed(mode, previous, build_version):
    """`rolling_allowed` or `full_stop_allowed`, by mode."""
    if mode not in MODES:
        raise ValueError(f"unknown upgrade mode {mode!r}: one of {', '.join(MODES)}")
    if mode == "full-stop":
        return full_stop_allowed(previous, build_version)
    return rolling_allowed(previous, build_version)


def before_first_rolling(version):
    """True for a release before 0.13.0 (`0.12.0`, `v0.12.0`)."""
    parsed = parse_version(version)
    return parsed is not None and parsed < FIRST_ROLLING


# What a release before 0.13.0 lacks, that the fixtures and the driver use
# (CLOACINA-T-1368). 0.12 has Rust 1.99 in its compiler image, no
# `timeout_seconds` on a Python task, no `agent` key role (its actuator made
# agent keys with the role `read`), and a fixed 300 s limit on a fleet task.
RUST_VERSION_LINE = re.compile(r'(?m)^rust-version\s*=\s*"[^"]*"\s*\n')
TASK_TIMEOUT_ARG = re.compile(r",\s*timeout_seconds\s*=\s*\d+")
FLEET_LIMIT_BEFORE_0_13 = 300


def previous_cargo_toml(cargo_toml, previous_version):
    """The Cargo.toml of a fixture as a team on `previous_version` writes it:
    the pins of that minor, and no `rust-version` above that release's Rust
    before 0.13.0."""
    text = rewrite_pins(cargo_toml, minor_pin(previous_version))
    if before_first_rolling(previous_version):
        text = RUST_VERSION_LINE.sub("", text)
    return text


def previous_tasks_py(source, previous_version):
    """The tasks.py of a Python fixture for `previous_version`: before 0.13.0
    a task takes no `timeout_seconds`."""
    if before_first_rolling(previous_version):
        return TASK_TIMEOUT_ARG.sub("", source)
    return source


def agent_key_role(version):
    """The role of the key the driver gives an agent of `version`."""
    return "read" if before_first_rolling(version) else "agent"


def long_hold_seconds(previous_version, wanted):
    """How long the long task may hold an agent of `previous_version`: before
    0.13.0 the server gives each fleet task 300 s, so a minute less."""
    if before_first_rolling(previous_version):
        return min(wanted, FLEET_LIMIT_BEFORE_0_13 - 60)
    return wanted


def previous_values(values, previous_version):
    """The values file of the install of `previous_version`. A chart before
    0.13.0 has no `fleet.externalAgents`: the values file a 0.12 operator has
    holds none, and the 0.13.0 chart refuses it until it is set."""
    if before_first_rolling(previous_version):
        line = "  externalAgents: true\n"
        assert line in values, "the server values set no fleet.externalAgents"
        return values.replace(line, "")
    return values


FIRST_START = {
    "moved": "global tables moved to cloacina_global",
    "migrated": "tenant schema migrations checked",
}


def first_start_lines(log_text):
    """The log lines of a first start of 0.13.0 or later: the move of the
    global tables and the end of the tenant migrations. Returns
    {"moved": [...], "migrated": [...]}."""
    found = {name: [] for name in FIRST_START}
    for line in log_text.splitlines():
        for name, words in FIRST_START.items():
            if words in line:
                found[name].append(line.strip())
    return found


def judge_fires_across_stop(fire_times, start, end, down_start, policy):
    """The fires of a one-minute schedule across a full stop, judged by its
    catch-up policy (`schedules.catchup_policy`).

    Each minute from `start` to a minute before the stop fires one time.
    `skip`: the first minute the old servers did not fire fires one time (the
    due fire the new server takes at its start); the minutes after it may be
    missing as one block (the downtime); after the block each minute to `end`
    fires one time. `run_all`: no minute is missing. Never a minute fired
    twice. A fire at the minute before the stop cannot be told from the due
    fire: the block must follow a minute that fired.

    Returns (missing, doubled, gap, resumed): `missing` the minutes that
    should have fired, `doubled` the minutes fired more than once, `gap` the
    minutes the policy let go, `resumed` the first minute after the stop
    that fired after the gap (None when the schedule did not fire again)."""
    expected = minute_fires(start, end)
    counts = {}
    for stamp in fire_times:
        counts[int(stamp)] = counts.get(int(stamp), 0) + 1
    doubled = sorted(stamp for stamp, count in counts.items() if count > 1)
    absent = [stamp for stamp in expected if stamp not in counts]
    rest = [stamp for stamp in expected if stamp >= down_start - 60]
    rest_absent = [stamp for stamp in rest if stamp not in counts]
    if not rest_absent:
        resumed = next((stamp for stamp in rest if stamp >= down_start), None)
        return absent, doubled, [], resumed
    first = rest.index(rest_absent[0])
    block = []
    for stamp in rest[first:]:
        if stamp in counts:
            break
        block.append(stamp)
    resumed = next((stamp for stamp in rest[first:] if stamp in counts), None)
    if (policy or "skip") == "run_all" or first == 0:
        return absent, doubled, [], resumed
    missing = [stamp for stamp in absent if stamp not in block]
    return missing, doubled, block, resumed


def workspace_version(cargo_toml):
    """The version of `[workspace.package]` in the root Cargo.toml."""
    match = re.search(r'(?ms)^\[workspace\.package\]\s*$.*?^version\s*=\s*"([^"]+)"', cargo_toml)
    if match is None:
        raise ValueError("no version in [workspace.package]")
    return match.group(1)


def minor_pin(version):
    """The pin a team writes for a release: `0.13` for 0.13.2."""
    parsed = parse_version(version)
    if parsed is None:
        raise ValueError(f"not a release version: {version!r}")
    return f"{parsed[0]}.{parsed[1]}"


PIN_LINE = re.compile(r'^(cloacina[a-z-]*\s*=\s*(?:\{[^}]*version\s*=\s*)?")([^"]+)(")', re.M)


def rewrite_pins(cargo_toml, pin):
    """Set the version of every `cloacina*` dependency of a Cargo.toml to
    `pin`, as a team that wrote its package against that release would."""
    text, count = PIN_LINE.subn(lambda m: f"{m.group(1)}{pin}{m.group(3)}", cargo_toml)
    if count == 0:
        raise ValueError("the Cargo.toml has no cloacina dependency with a version")
    return text


def cli_asset(tag, system, machine):
    """The name of the `cloacinactl` tarball of a release for this host,
    as `release-artifacts.yml` names it."""
    system = system.lower()
    machine = machine.lower()
    if system == "linux" and machine in ("x86_64", "amd64"):
        target = "x86_64-unknown-linux-gnu"
    elif system == "linux" and machine in ("aarch64", "arm64"):
        target = "aarch64-unknown-linux-gnu"
    elif system == "darwin" and machine in ("arm64", "aarch64"):
        target = "aarch64-apple-darwin"
    else:
        raise ValueError(f"the release has no cloacinactl for {system} {machine}")
    return f"cloacinactl-{tag}-{target}.tar.gz"


def newest_migration(folder_names):
    """The version of the newest migration, from the folder names
    (`089_add_task_status_cancelled` -> `089`)."""
    versions = [name.split("_", 1)[0] for name in folder_names if re.match(r"^\d+_", name)]
    if not versions:
        raise ValueError("no migration folder")
    return max(versions, key=int)


def plugin_interface_version(source):
    """The plugin interface version of a build, from the text of
    `crates/cloacina-workflow-plugin/src/lib.rs`."""
    match = re.search(r"plugin_interface\(\s*version\s*=\s*(\d+)", source)
    if match is None:
        raise ValueError("no plugin_interface(version = N) in the source")
    return int(match.group(1))


def minute_fires(start, end):
    """The fire times of a schedule `* * * * *` from `start` to `end`
    (epoch seconds), both ends kept."""
    first = int(start // 60 + (1 if start % 60 else 0)) * 60
    return list(range(first, int(end) + 1, 60))


def judge_fires(fire_times, expected):
    """Compare the fire times a schedule recorded with the ones it should
    have. Returns (missing, doubled), each a sorted list of epoch seconds."""
    counts = {}
    for stamp in fire_times:
        counts[int(stamp)] = counts.get(int(stamp), 0) + 1
    missing = sorted(stamp for stamp in expected if stamp not in counts)
    doubled = sorted(stamp for stamp, count in counts.items() if count > 1)
    return missing, doubled


def probe_failures(lines, start, end):
    """The lines of the API probe pod (`<epoch> <http status>`) in the window
    whose status is not 200."""
    failed = []
    for line in lines:
        parts = line.split()
        if len(parts) != 2 or not parts[0].isdigit():
            continue
        stamp = int(parts[0])
        if start <= stamp <= end and parts[1] != "200":
            failed.append(line.strip())
    return failed


# The first release whose server chart stops a replica only after a
# `preStop` delay (CLOACINA-T-1501). A roll stops the pods of the previous
# release, so the delay applies when that release has it.
FIRST_PRESTOP_DELAY = (0, 13, 1)


def allowed_probe_misses(previous_version):
    """How many probes of the roll may get no answer. Before 0.13.1 a stopping
    replica closed its listener while the Service still sent it requests: one
    probe could fall in that gap. From 0.13.1 on, none may."""
    parsed = parse_version(previous_version)
    return 1 if parsed is not None and parsed < FIRST_PRESTOP_DELAY else 0


def probe_count(lines, start, end):
    """How many probe lines fall in the window."""
    count = 0
    for line in lines:
        parts = line.split()
        if len(parts) == 2 and parts[0].isdigit() and start <= int(parts[0]) <= end:
            count += 1
    return count


SQL_ERROR = re.compile(
    r"(sqlstate|relation \"[^\"]+\" does not exist|column \"[^\"]+\" does not exist"
    r"|violates (unique|foreign key|not-null|check) constraint|syntax error at or near"
    r"|DatabaseError|could not serialize access)",
    re.I,
)


def sql_errors(log_text):
    """The log lines of a server that name an SQL error."""
    return [line.strip() for line in log_text.splitlines() if SQL_ERROR.search(line)]
