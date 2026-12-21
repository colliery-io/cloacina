"""The host folder of the standing deployment (CLOACINA-T-1580).

The folder holds the kubeconfigs of the k3s cluster, the settings of the
checker and of the disturbance schedule, and the Helm values. It is
`$XDG_STATE_HOME/cloacina/<project>`, or `~/.local/state/cloacina/<project>`
when `XDG_STATE_HOME` is not set. The OS does not clean this folder. The
cluster is one for each host, not one for each checkout, so the folder is
one for each host too.

Before CLOACINA-T-1580 the folder was `$TMPDIR/<project>`. macOS deletes
files there after some days with no access. `migrate_once` copies the files
of the old folder to the new folder one time, when the new folder is empty.
It does not delete the old files.

When a kubeconfig is missing and the k3s container runs, `restore_kubeconfigs`
copies it from the container's `/output` volume. `attach` uses it: it never
starts `docker compose up` for a k3s container that runs or that is stopped,
because a new container changes the node name and strands the Postgres
volume.

Standard library only. The Docker calls go through one function, so a test
can give a fake.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
from pathlib import Path

KUBECONFIGS = ("kubeconfig.host.yaml", "kubeconfig.docker.yaml")
# The control files of a process that runs: not state, so not copied.
NOT_COPIED = ("disturb.lock", "disturb.stop")
# The volume of the k3s container where its kubeconfigs are.
OUTPUT = "/output"
K3S_SERVICE = "k3s"


def state_dir(project, environ=None):
    """The host folder of the deployment `project`. Not made here."""
    environ = os.environ if environ is None else environ
    base = environ.get("XDG_STATE_HOME")
    if not base:
        home = environ.get("HOME") or os.path.expanduser("~")
        base = os.path.join(home, ".local", "state")
    return Path(base) / "cloacina" / project


def legacy_dir(project):
    """The host folder before CLOACINA-T-1580, in `$TMPDIR`."""
    return Path(tempfile.gettempdir()) / project


def migrate_once(old, new):
    """Make `new`. When `new` has no file and `old` has files, copy each
    file of `old` to `new`, with its mode. The files of `old` stay. Returns
    the names of the files copied."""
    new = Path(new)
    old = Path(old)
    new.mkdir(parents=True, exist_ok=True, mode=0o700)
    if any(new.iterdir()) or not old.is_dir():
        return []
    copied = []
    for path in sorted(old.iterdir()):
        if path.is_file() and path.name not in NOT_COPIED:
            shutil.copy2(path, new / path.name)
            copied.append(path.name)
    return copied


def docker(args):
    """Run `docker` with `args`. Returns the exit code and the output."""
    try:
        proc = subprocess.run(["docker", *args], capture_output=True, text=True,
                              timeout=60, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 1, f"{exc.__class__.__name__}: {exc}"
    return proc.returncode, proc.stdout if proc.returncode == 0 else (proc.stderr or proc.stdout)


def k3s_container(project, run=docker):
    """The k3s container of the compose project `project`: its name and
    whether it runs, or None when there is no such container. Raises
    RuntimeError when `docker ps` fails."""
    code, out = run(["ps", "-a",
                     "--filter", f"label=com.docker.compose.project={project}",
                     "--filter", f"label=com.docker.compose.service={K3S_SERVICE}",
                     "--format", "{{.Names}}\t{{.State}}"])
    if code != 0:
        raise RuntimeError(f"docker ps failed: {out.strip()[:300] or f'exit {code}'}")
    for line in out.splitlines():
        name, _, state = line.strip().partition("\t")
        if name:
            return name, state.strip() == "running"
    return None


def restore_kubeconfigs(hostdir, container, run=docker):
    """Copy each kubeconfig that `hostdir` does not have from the `/output`
    volume of `container`. Owner-only. Returns the names restored. Raises
    RuntimeError when the container does not give one."""
    hostdir = Path(hostdir)
    hostdir.mkdir(parents=True, exist_ok=True, mode=0o700)
    restored = []
    for name in KUBECONFIGS:
        target = hostdir / name
        if target.exists():
            continue
        code, text = run(["exec", container, "cat", f"{OUTPUT}/{name}"])
        if code != 0 or not text.strip():
            raise RuntimeError(f"cannot read {OUTPUT}/{name} in the container {container}: "
                               f"{text.strip()[:300] or f'docker exited {code}'}")
        handle = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(handle, "w", encoding="utf-8") as out:
            out.write(text)
        restored.append(name)
    return restored


def attach(project, hostdir, kubeconfig, *, reachable, bring_up, run=docker, log=print):
    """Use the k3s cluster of `project`, or bring one up.

    - No k3s container: call `bring_up` (the compose bring-up).
    - A k3s container that is stopped: raise RuntimeError. Start it with
      `docker start`; a new container strands the cluster's volumes.
    - A k3s container that runs: restore the missing kubeconfigs from its
      `/output` volume, then use it. Raise RuntimeError when its API does not
      answer (`reachable(kubeconfig)` is false).

    Returns "brought up", "restored" or "reused"."""
    found = k3s_container(project, run)
    if found is None:
        bring_up()
        return "brought up"
    container, running = found
    if not running:
        raise RuntimeError(f"the k3s container {container} is stopped. Start it with "
                           f"`docker start {container}` (and its registry), then run again. "
                           "The bring-up does not make a new container: that strands the "
                           "cluster's volumes.")
    restored = restore_kubeconfigs(hostdir, container, run)
    if restored:
        log(f"  restored {', '.join(restored)} from {container}:{OUTPUT} into {hostdir}")
    if not reachable(kubeconfig):
        raise RuntimeError(f"the k3s container {container} runs, but its API does not answer "
                           f"with {kubeconfig}. The bring-up does not recreate a running "
                           "container. Look at `docker logs` of the container.")
    log(f"  reuse: the k3s container {container} runs and answers")
    return "restored" if restored else "reused"
