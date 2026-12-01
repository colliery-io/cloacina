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
    as `unified_release.yml` names it."""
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
