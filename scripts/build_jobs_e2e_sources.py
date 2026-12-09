#!/usr/bin/env python3
# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
"""Package sources inside the cluster, for the Build Jobs e2e lane (CLOACINA-T-1487).

Test only. scripts/build_jobs_e2e.py runs this file in a pod of the
namespace `build-jobs-sources`, in the compiler image (it has python3 and
git). Standard library only.

It serves:

  - port 8080, plain HTTP, no login: a sparse cargo registry under
    `/registry/` with one crate, `e2e-registry-dep` 0.1.0. Index
    `sparse+http://<host>:8080/registry/index/`.
  - port 8443, HTTPS (the certificate in /etc/sources/tls): git over smart
    HTTP under `/git/` (`git http-backend`) with one repository,
    `e2e-git-dep.git`. Each request needs basic auth whose password is the
    token in /etc/sources/token/token.

Before it serves, it checks its own git login: no login and a wrong token
get 401, the token gets 200. It prints `self-check: ...`.

Each request prints one line: `<method> <path> <status>`, and for git
`auth=none|wrong|ok`. A line never holds a token.

`SOURCES_HOST` names the host of the download URLs. `SOURCES_TOKEN_FILE`
and `SOURCES_TLS_DIR` move the two mounts, to run it outside a cluster.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.server
import io
import json
import os
import ssl
import subprocess
import sys
import tarfile
import tempfile
import threading
import urllib.error
import urllib.request
from pathlib import Path

HOST = os.environ["SOURCES_HOST"]
TOKEN = Path(os.environ.get("SOURCES_TOKEN_FILE", "/etc/sources/token/token")).read_text().strip()
TLS_DIR = Path(os.environ.get("SOURCES_TLS_DIR", "/etc/sources/tls"))
ROOT = Path(tempfile.mkdtemp(prefix="sources-")).resolve()
GIT_ROOT = ROOT / "git"
REGISTRY = ROOT / "registry"
CRATE = "e2e-registry-dep"
VERSION = "0.1.0"


LOG_LOCK = threading.Lock()


def log(msg: str) -> None:
    with LOG_LOCK:
        sys.stdout.write(msg + "\n")
        sys.stdout.flush()


# ---------------------------------------------------------------------------
# Content
# ---------------------------------------------------------------------------


def lib_crate(name: str, function: str, value: int) -> dict[str, str]:
    return {
        "Cargo.toml": (
            f'[package]\nname = "{name}"\nversion = "{VERSION}"\nedition = "2021"\n'
            'license = "Apache-2.0"\n'
        ),
        "src/lib.rs": f"pub fn {function}() -> u32 {{\n    {value}\n}}\n",
    }


def make_git_repo() -> None:
    work = ROOT / "work" / "e2e-git-dep"
    for rel, text in lib_crate("e2e-git-dep", "git_value", 7).items():
        (work / rel).parent.mkdir(parents=True, exist_ok=True)
        (work / rel).write_text(text)
    env = {**os.environ, "GIT_AUTHOR_NAME": "e2e", "GIT_AUTHOR_EMAIL": "e2e@example.invalid",
           "GIT_COMMITTER_NAME": "e2e", "GIT_COMMITTER_EMAIL": "e2e@example.invalid"}
    for args in (["git", "init", "-q", "-b", "main", str(work)],
                 ["git", "-C", str(work), "add", "."],
                 ["git", "-C", str(work), "commit", "-q", "-m", "e2e-git-dep 0.1.0"],
                 ["git", "clone", "-q", "--bare", str(work),
                  str(GIT_ROOT / "e2e-git-dep.git")]):
        subprocess.run(args, check=True, env=env)


def make_registry() -> None:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for rel, text in lib_crate(CRATE, "registry_value", 5).items():
            data = text.encode()
            info = tarfile.TarInfo(f"{CRATE}-{VERSION}/{rel}")
            info.size = len(data)
            info.mtime = 0
            tar.addfile(info, io.BytesIO(data))
    crate = buf.getvalue()
    (REGISTRY / "dl" / CRATE / VERSION).mkdir(parents=True)
    (REGISTRY / "dl" / CRATE / VERSION / "download").write_bytes(crate)
    index = REGISTRY / "index"
    (index / CRATE[:2] / CRATE[2:4]).mkdir(parents=True)
    entry = {"name": CRATE, "vers": VERSION, "deps": [], "features": {},
             "cksum": hashlib.sha256(crate).hexdigest(), "yanked": False}
    (index / CRATE[:2] / CRATE[2:4] / CRATE).write_text(json.dumps(entry) + "\n")
    (index / "config.json").write_text(
        json.dumps({"dl": f"http://{HOST}:8080/registry/dl"}))


# ---------------------------------------------------------------------------
# HTTP
# ---------------------------------------------------------------------------


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *args) -> None:  # one line of our own per request
        pass

    def reply(self, status: int, body: bytes, headers: dict[str, str] | None = None,
              note: str = "") -> None:
        self.send_response(status)
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        log(f"{self.command} {self.path} {status}{note}")

    def do_HEAD(self) -> None:
        self.do_GET()

    def do_GET(self) -> None:
        self.route()

    def do_POST(self) -> None:
        self.route()

    def route(self) -> None:
        tls = self.server.server_port == 8443
        if tls and self.path.startswith("/git/"):
            self.git()
        elif not tls and self.path.startswith("/registry/"):
            self.registry()
        else:
            self.reply(404, b"not found\n")

    def registry(self) -> None:
        rel = self.path.split("?", 1)[0][len("/registry/"):]
        path = (REGISTRY / rel).resolve()
        if REGISTRY in path.parents and path.is_file():
            self.reply(200, path.read_bytes(), {"Content-Type": "application/octet-stream"})
        else:
            self.reply(404, b"not found\n")

    def auth(self) -> str:
        header = self.headers.get("Authorization", "")
        if not header.startswith("Basic "):
            return "none"
        try:
            _, _, password = base64.b64decode(header[6:]).decode().partition(":")
        except ValueError:
            return "wrong"
        return "ok" if hmac.compare_digest(password, TOKEN) else "wrong"

    def body(self) -> bytes:
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            out = b""
            while True:
                size = int(self.rfile.readline().split(b";")[0].strip(), 16)
                if size == 0:
                    self.rfile.readline()
                    return out
                out += self.rfile.read(size)
                self.rfile.readline()
        return self.rfile.read(int(self.headers.get("Content-Length") or 0))

    def git(self) -> None:
        auth = self.auth()
        if auth != "ok":
            self.reply(401, b"login needed\n",
                       {"WWW-Authenticate": 'Basic realm="e2e-git"'}, f" auth={auth}")
            return
        path, _, query = self.path[len("/git"):].partition("?")
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "GIT_PROJECT_ROOT": str(GIT_ROOT),
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_INFO": path,
            "QUERY_STRING": query,
            "REQUEST_METHOD": self.command,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "REMOTE_USER": "e2e",
            "REMOTE_ADDR": self.client_address[0],
            "HTTP_GIT_PROTOCOL": self.headers.get("Git-Protocol", ""),
            "HTTP_CONTENT_ENCODING": self.headers.get("Content-Encoding", ""),
        }
        data = self.body() if self.command == "POST" else b""
        env["CONTENT_LENGTH"] = str(len(data))
        proc = subprocess.run(["git", "http-backend"], input=data, env=env,
                              capture_output=True)
        raw = proc.stdout
        split = raw.find(b"\r\n\r\n")
        sep = 4
        if split < 0:
            split, sep = raw.find(b"\n\n"), 2
        head, body = (raw[:split], raw[split + sep:]) if split >= 0 else (b"", raw)
        status, headers = 200, {}
        for line in head.decode(errors="replace").splitlines():
            key, _, value = line.partition(":")
            if key.lower() == "status":
                status = int(value.strip().split()[0])
            elif key:
                headers[key.strip()] = value.strip()
        if proc.returncode != 0 and not raw:
            status, body = 500, proc.stderr
        self.reply(status, body, headers, f" auth={auth}")


def self_check() -> None:
    """The git login, from inside the pod: 401, 401, 200."""
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    url = "https://127.0.0.1:8443/git/e2e-git-dep.git/info/refs?service=git-upload-pack"
    seen = []
    for label, token in (("no login", None), ("wrong token", TOKEN + "-wrong"), ("token", TOKEN)):
        req = urllib.request.Request(url)
        if token is not None:
            login = base64.b64encode(f"e2e:{token}".encode()).decode()
            req.add_header("Authorization", f"Basic {login}")
        try:
            with urllib.request.urlopen(req, context=context, timeout=10) as resp:
                code = resp.status
        except urllib.error.HTTPError as exc:
            code = exc.code
        seen.append(f"{label} {code}")
    log(f"self-check: {', '.join(seen)}")
    if seen != ["no login 401", "wrong token 401", "token 200"]:
        sys.exit("self-check failed")


def serve(port: int, tls: bool) -> http.server.ThreadingHTTPServer:
    server = http.server.ThreadingHTTPServer(("0.0.0.0", port), Handler)
    if tls:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(TLS_DIR / "tls.crt", TLS_DIR / "tls.key")
        server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def main() -> None:
    make_git_repo()
    make_registry()
    serve(8443, tls=True)
    serve(8080, tls=False)
    self_check()
    log(f"ready: registry http://{HOST}:8080/registry/index/, git https://{HOST}:8443/git/")
    threading.Event().wait()


if __name__ == "__main__":
    main()
