"""Signing keys for the lanes that publish signed packages."""

from __future__ import annotations

import base64
import os
import subprocess
from pathlib import Path


def server_key_env() -> dict:
    """The environment of a server with a new server key. A server with
    `--require-signatures` does not start without one (CLOACINA-T-1781)."""
    key = base64.b64encode(os.urandom(32)).decode()
    return {**os.environ, "CLOACINA_SECRET_KEK": key}


def make_key(home: Path, name: str) -> tuple[Path, Path]:
    """Make an Ed25519 key pair with OpenSSL in `home`. Returns the private key
    (PKCS#8 PEM, mode 600) and its public key (PEM)."""
    private = home / f"{name}.pem"
    public = home / f"{name}.pub.pem"
    subprocess.run(
        ["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(private)],
        check=True,
        capture_output=True,
    )
    os.chmod(private, 0o600)
    subprocess.run(
        ["openssl", "pkey", "-in", str(private), "-pubout", "-out", str(public)],
        check=True,
        capture_output=True,
    )
    return private, public
