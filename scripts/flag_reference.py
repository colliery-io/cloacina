#!/usr/bin/env python3
"""The flag reference pages of the docs, generated from the clap commands.

Each of `cloacina-server`, `cloacinactl`, `cloacina-agent` and
`cloacina-compiler` has a hidden `emit-flags` command. It prints each command
and each argument of the binary as JSON (`cloacina::flag_reference`). This
module builds the four binaries, runs `emit-flags`, keeps the JSON in
`docs/flags/<binary>.json`, and writes one reference page for each binary.

    angreal docs flags            # build, emit, write the JSON and the pages
    angreal docs flags --check    # fail when a JSON file or a page differs

The release gate (`check_release_compat.py`) reads the committed JSON of the
server: it needs no build.

Standard library only.
"""

from __future__ import annotations

import json
import os
import re
import subprocess

DATA_DIR = "docs/flags"
PAGES_DIR = "docs/src/content/docs/reference"
REGENERATE = "angreal docs flags"
CHECK = "angreal docs flags --check"

# binary -> (cargo package, page file, title, description)
BINARIES = {
    "cloacina-server": ("cloacina-server", "server-flags.md", "Server Flags",
                        "Each flag of cloacina-server, generated from its command."),
    "cloacinactl": ("cloacinactl", "cloacinactl-flags.md", "cloacinactl Flags",
                    "Each command and flag of cloacinactl, generated from its command."),
    "cloacina-agent": ("cloacina-agent", "agent-flags.md", "Agent Flags",
                       "Each flag of cloacina-agent, generated from its command."),
    "cloacina-compiler": ("cloacina-compiler", "compiler-flags.md", "Compiler Flags",
                          "Each flag of cloacina-compiler, generated from its command."),
}
SIDEBAR_ORDER = 16
SERVER = "cloacina-server"


def data_path(binary: str) -> str:
    return f"{DATA_DIR}/{binary}.json"


def page_path(binary: str) -> str:
    return f"{PAGES_DIR}/{BINARIES[binary][1]}"


# ---------------------------------------------------------------------------
# The emitters
# ---------------------------------------------------------------------------

def build(root: str) -> None:
    """Build the four binaries in one cargo run (one feature set for all)."""
    cmd = ["cargo", "build", "-q"]
    for package, *_ in BINARIES.values():
        cmd += ["-p", package]
    proc = subprocess.run(cmd, cwd=root, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"`{' '.join(cmd)}` failed with exit code {proc.returncode}")


def target_dir(root: str) -> str:
    proc = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"],
                          cwd=root, capture_output=True, text=True, check=True)
    return json.loads(proc.stdout)["target_directory"]


def emit(binary_path: str) -> str:
    """The JSON text that `<binary> emit-flags` prints."""
    proc = subprocess.run([binary_path, "emit-flags"], capture_output=True, text=True,
                          check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"`{binary_path} emit-flags` failed:\n{proc.stderr}")
    json.loads(proc.stdout)  # it must be JSON
    return proc.stdout.rstrip("\n") + "\n"


def emit_all(root: str) -> dict:
    """binary -> JSON text, from fresh debug builds."""
    build(root)
    debug = os.path.join(target_dir(root), "debug")
    return {binary: emit(os.path.join(debug, binary)) for binary in BINARIES}


# ---------------------------------------------------------------------------
# The server flags, for the release gate
# ---------------------------------------------------------------------------

def server_flags(data: dict) -> dict:
    """`--flag` -> {"long", "short", "env", "default"} of the root command."""
    flags = {}
    for arg in visible_args(root_command(data)):
        if arg.get("long"):
            flags["--" + arg["long"]] = {
                "long": arg["long"],
                "short": arg.get("short"),
                "env": arg.get("env"),
                "default": arg.get("default"),
            }
    return flags


def root_command(data: dict) -> dict:
    return data["commands"][0]


def visible_args(command: dict) -> list:
    return [a for a in command.get("args", []) if not a.get("hidden")]


# ---------------------------------------------------------------------------
# The pages
# ---------------------------------------------------------------------------

def slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def anchor(command: dict, arg: dict) -> str:
    if arg.get("long"):
        return f"{slug(command['path'])}--{slug(arg['long'])}"
    if arg.get("short") and not arg.get("positional"):
        return f"{slug(command['path'])}--{slug(arg['short'])}"
    return f"{slug(command['path'])}-{slug(arg['id'])}"


def _escape_text(text: str) -> str:
    """Escape `<`, `>` outside code spans and `|` everywhere (a table cell)."""
    parts = re.split(r"(`[^`\n]*`)", text)
    out = []
    for part in parts:
        if part.startswith("`") and part.endswith("`") and len(part) > 1:
            out.append(part.replace("|", "\\|"))
        else:
            out.append(part.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
                       .replace("|", "\\|"))
    return "".join(out)


def _cell(text: str) -> str:
    """Help text in one table cell: paragraphs joined with `<br><br>`."""
    return "<br><br>".join(_escape_text(p) for p in _paragraphs(text))


def _paragraphs(text: str) -> list:
    """The paragraphs of a help text, each on one line. clap drops the last
    period of a one-paragraph help text; the page puts it back."""
    paras = [" ".join(p.split()) for p in re.split(r"\n\s*\n", text or "") if p.strip()]
    if paras and not re.search(r"[.!?:]$", paras[-1]):
        paras[-1] += "."
    return paras


def _flag_cell(command: dict, arg: dict) -> str:
    names = arg.get("value_names") or []
    value = " ".join(f"<{n}>" for n in names)
    if arg.get("positional"):
        text = f"`{value}`"
    else:
        flag = f"--{arg['long']}" if arg.get("long") else f"-{arg['short']}"
        text = f"`{flag} {value}`" if arg.get("takes_value") and value else f"`{flag}`"
        if arg.get("long") and arg.get("short"):
            text += f", `-{arg['short']}`"
    return f'<a id="{anchor(command, arg)}"></a>{text.replace("|", chr(92) + "|")}'


def _description(arg: dict) -> str:
    out = _cell(arg.get("help") or "")
    extra = []
    if arg.get("required"):
        extra.append("Required.")
    if arg.get("possible_values"):
        values = ", ".join(f"`{v}`" for v in arg["possible_values"])
        extra.append(f"Values: {values}.")
    if arg.get("value_delimiter"):
        extra.append(f"Takes a list separated by `{arg['value_delimiter']}`.")
    if arg.get("global"):
        extra.append("Global.")
    if extra:
        out = (out + "<br><br>" if out else "") + " ".join(extra)
    return out or "—"


def _children(data: dict, command: dict) -> list:
    depth = command["path"].count(" ") + 1
    prefix = command["path"] + " "
    return [c for c in data["commands"]
            if c["path"].startswith(prefix) and c["path"].count(" ") == depth
            and not c.get("hidden")]


def render_page(binary: str, data: dict, env_only=None) -> str:
    _package, _file, title, description = BINARIES[binary]
    lines = [
        "---",
        f'title: "{title}"',
        f'description: "{description}"',
        "sidebar:",
        f"  order: {SIDEBAR_ORDER}",
        "---",
        "",
        f"This page is generated from the command of `{binary}` (its `clap` definition). "
        "Do not edit it by hand. To write it again, run "
        f"`{REGENERATE}`. In CI, `{CHECK}` fails when the page is different from the code.",
        "",
        "Each flag has an anchor: the command path and the flag joined by `--`, for example "
        f"`#{anchor(root_command(data), {'long': 'flag-name'})}`. A default is the value "
        "that `--help` shows; `~` is the home folder of the user that runs the program.",
        "",
    ]
    if any(a.get("global") for c in data["commands"] for a in visible_args(c)):
        lines += ["A global flag works before or after any command.", ""]
    if binary == SERVER:
        lines += [
            "The release gate compares these flags and their environment variables with the "
            "last release (see [the release gate](../../contributing/release-gate/)).",
            "",
        ]
    for command in data["commands"]:
        if command.get("hidden"):
            continue
        lines += [f"## {command['path']}", ""]
        for para in _paragraphs(command.get("about") or ""):
            lines += [_escape_text(para), ""]
        children = _children(data, command)
        if children:
            links = ", ".join(f"[`{c['name']}`](#{slug(c['path'])})" for c in children)
            lines += [f"Commands: {links}.", ""]
        args = visible_args(command)
        if args:
            lines += ["| Flag | Environment variable | Default | Description |",
                      "|------|----------------------|---------|-------------|"]
            for arg in args:
                env = f"`{arg['env']}`" if arg.get("env") else "—"
                default = arg.get("default")
                default = f"`{default}`" if default not in (None, "") else "—"
                lines.append(f"| {_flag_cell(command, arg)} | {env} | "
                             f"{default.replace('|', chr(92) + '|')} | {_description(arg)} |")
            lines.append("")
        elif not children:
            lines += ["No flags of its own.", ""]
    if env_only is not None:
        lines += ["## Environment variables with no flag", "",
                  "The environment variable names in the server code (tests left out) that",
                  "no flag reads: a name read with `env::var`, or a `CLOACINA_*` string. Most",
                  "are settings the server reads; some are variables it sets on the agent and",
                  "compiler pods it starts.", ""]
        if env_only:
            lines += [f"- `{name}`" for name in env_only]
        else:
            lines.append("None.")
        lines.append("")
    return "\n".join(lines).rstrip("\n") + "\n"


# ---------------------------------------------------------------------------
# Write and check
# ---------------------------------------------------------------------------

def _read(root: str, rel: str):
    path = os.path.join(root, rel)
    if not os.path.isfile(path):
        return None
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def _write(root: str, rel: str, text: str) -> None:
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def server_env_only(root: str, data: dict) -> list:
    """The server's environment variables that no flag reads (from the code)."""
    import check_release_compat as gate  # the scan of the server code lives there

    return gate.server_env_only(gate.TreeSource(root), server_flags(data))


def pages_from_json(root: str, texts: dict) -> dict:
    """page path -> page text, from binary -> JSON text."""
    out = {}
    for binary, text in texts.items():
        data = json.loads(text)
        env_only = server_env_only(root, data) if binary == SERVER else None
        out[page_path(binary)] = render_page(binary, data, env_only)
    return out


def committed_json(root: str) -> dict:
    """binary -> committed JSON text (a missing file is left out)."""
    out = {}
    for binary in BINARIES:
        text = _read(root, data_path(binary))
        if text is not None:
            out[binary] = text
    return out


def write(root: str, texts: dict) -> list:
    """Write the JSON files and the pages; return the paths written."""
    written = []
    for binary, text in texts.items():
        _write(root, data_path(binary), text)
        written.append(data_path(binary))
    for path, page in pages_from_json(root, texts).items():
        _write(root, path, page)
        written.append(path)
    return written


def differences(root: str, texts: dict) -> list:
    """The committed files that differ from `texts` (binary -> JSON text)."""
    bad = []
    for binary, text in texts.items():
        have = _read(root, data_path(binary))
        if have is None or json.loads(have) != json.loads(text):
            bad.append(data_path(binary))
    for path, page in pages_from_json(root, texts).items():
        if _read(root, path) != page:
            bad.append(path)
    return bad
