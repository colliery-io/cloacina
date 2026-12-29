"""Unit tests of `scripts/check_download_retries.py` (CLOACINA-T-1695).

    python3 -I scripts/tests/test_check_download_retries.py

Standard library only, and no network.
"""

from __future__ import annotations

import contextlib
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_download_retries as check

URL = '"https://github.com/owner/tool/releases/download/v1/tool.tar.gz"'


def step(*lines: str) -> dict[str, str]:
    return {"ci.yml": "      - run: |\n" + "".join(f"          {line}\n" for line in lines)}


class DownloadRetries(unittest.TestCase):
    def test_a_download_with_one_request_fails(self) -> None:
        # The fault of CLOACINA-T-1695.
        bad = check.faults(step(f"curl -fsSL {URL} \\", "  | tar -xz -C /usr/local/bin tool"))
        self.assertEqual(len(bad), 1)
        self.assertTrue(bad[0].startswith("ci.yml:2: no `--retry`"), bad[0])

    def test_a_download_to_a_file_with_retries_passes(self) -> None:
        good = step('curl -fsSL --retry 5 --retry-all-errors --retry-connrefused -o "$RUNNER_TEMP/t.tar.gz" \\',
                    f"  {URL}",
                    'tar -xzf "$RUNNER_TEMP/t.tar.gz"')
        self.assertEqual(check.faults(good), [])
        self.assertEqual(check.faults(step(f"curl -fsSLO --retry 5 --retry-all-errors {URL}")), [])

    def test_each_error_tried_again_into_a_pipe_fails(self) -> None:
        bad = check.faults(step(f"curl -fsSL --retry 5 --retry-all-errors {URL} | tar -xz"))
        self.assertEqual(len(bad), 1)
        self.assertIn("`--retry-all-errors` with the output in a pipe", bad[0])

    def test_a_pipe_with_retry_alone_passes(self) -> None:
        self.assertEqual(check.faults(step('token=$(curl -fsS --retry 5 "$scope" | jq -r .token)')), [])

    def test_an_address_in_a_variable_needs_retries(self) -> None:
        bad = check.faults(step('token=$(curl -fsS "$scope" | jq -r .token) \\',
                                '  || token=$(curl -fsS --retry 5 "$scope" | jq -r .token)'))
        self.assertEqual(len(bad), 1)

    def test_a_server_of_the_job_needs_none(self) -> None:
        local = step('curl -sf "${API}/ready" > /dev/null && break',
                     'curl -fsS "$CLOACINA_SERVER_URL/health"',
                     "curl -s http://localhost:8080/health",
                     "curl -s http://127.0.0.1:8080/health",
                     'curl -sS -H "Authorization: Bearer $(cat key)" "$@"')
        self.assertEqual(check.faults(local), [])

    def test_a_comment_is_not_a_command(self) -> None:
        self.assertEqual(check.faults(step(f"# curl -fsSL {URL}")), [])

    def test_a_word_that_ends_in_curl_is_not_curl(self) -> None:
        self.assertEqual(check.faults(step("./tools/my-curl --help", "echo libcurl is here")), [])

    def test_a_dockerfile_download_with_one_request_fails(self) -> None:
        # The fault of CLOACINA-T-1700.
        bad = check.faults({"Dockerfile": "RUN case x in esac \\\n"
                                          f" && curl -fsSL {URL} \\\n"
                                          "    | tar -xz -C /usr/local/bin tool\n"})
        self.assertEqual(len(bad), 1)
        self.assertTrue(bad[0].startswith("Dockerfile:1: no `--retry`"), bad[0])

    def test_a_package_named_curl_is_not_a_download(self) -> None:
        installs = {"Dockerfile": "RUN apt-get update \\\n"
                                  " && apt-get install -y --no-install-recommends ca-certificates curl \\\n"
                                  " && rm -rf /var/lib/apt/lists/*\n"
                                  "RUN apt-get install -y curl git\n"
                                  "RUN apk add --no-cache curl\n"
                                  "RUN dnf install -y curl tar\n"}
        self.assertEqual(check.faults(installs), [])

    def test_a_download_after_an_install_is_still_read(self) -> None:
        bad = check.faults({"Dockerfile": f"RUN apt-get install -y curl && curl -fsSL -o /tmp/t {URL}\n"})
        self.assertEqual(len(bad), 1)

    def test_each_dockerfile_name_is_found(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for name in ("Dockerfile", "docker/Dockerfile.demo", "deploy/docker/compiler.Dockerfile",
                         "target/Dockerfile", "docs/Dockerfiles.md"):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(f"RUN curl -fsSL -o /tmp/t {URL}\n")
            found = [str(path.relative_to(root)) for path in check.dockerfiles(root)]
            self.assertEqual(found, ["Dockerfile", "deploy/docker/compiler.Dockerfile", "docker/Dockerfile.demo"])
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(check.main(root), 1)
            self.assertEqual(out.getvalue().count("FAIL "), 3)

    def test_the_repository_passes(self) -> None:
        self.assertEqual(check.main(), 0)


if __name__ == "__main__":
    unittest.main()
