"""Calls to a JSON API."""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from collections.abc import Collection

_BOUNDARY = "----CloacinaHarness"


def _send(method, url, token, body, package, timeout_s) -> tuple[int, str]:
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    data = None
    if package is not None:
        headers["Content-Type"] = f"multipart/form-data; boundary={_BOUNDARY}"
        data = (
            f"--{_BOUNDARY}\r\n"
            'Content-Disposition: form-data; name="file"; filename="package.cloacina"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode() + package + f"\r\n--{_BOUNDARY}--\r\n".encode()
    elif body is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(body).encode()
    request_ = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(request_, timeout=timeout_s) as answer:
        return answer.status, answer.read().decode()


def parse_body(text: str):
    """The JSON value of a body. A body that is not JSON stays text, and an
    empty body is an empty dict."""
    if not text:
        return {}
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return text


def request(
    method: str,
    url: str,
    token: str | None = None,
    body=None,
    package: bytes | None = None,
    timeout_s: float | None = None,
    expect: Collection[int] | None = None,
) -> tuple[int, object]:
    """Send one request. Returns the status and the parsed body, also for a
    status of 4xx or 5xx.

    `body` is sent as JSON. `package` is the bytes of a `.cloacina` archive,
    sent as the form that `POST .../workflows` takes. `timeout_s`: None waits
    with no limit. `expect`: a status that is not in it raises.
    """
    try:
        status, text = _send(method, url, token, body, package, timeout_s)
    except urllib.error.HTTPError as error:
        status, text = error.code, error.read().decode(errors="replace")
    if expect is not None and status not in expect:
        raise AssertionError(f"{method} {url} -> {status} (expected {expect}); body: {text[:400]}")
    return status, parse_body(text)


def request_json(method: str, url: str, token: str | None = None, body=None, timeout_s: float = 10.0) -> dict:
    """Send one request and return its JSON body. A status of 4xx or 5xx
    raises `urllib.error.HTTPError`."""
    return json.loads(_send(method, url, token, body, None, timeout_s)[1])


def get_text(url: str, timeout_s: float = 5.0) -> str:
    """The body of a GET as text."""
    return _send("GET", url, None, None, None, timeout_s)[1]


def status_of(url: str, timeout_s: float = 5.0) -> int:
    """The status of a GET, or 0 when nothing answers."""
    try:
        return request("GET", url, timeout_s=timeout_s)[0]
    except Exception:
        return 0


class Api:
    """The API of one server, with one key."""

    def __init__(self, base_url: str, token: str, timeout_s: float = 10.0):
        self.base_url = base_url
        self.token = token
        self.timeout_s = timeout_s

    def request(self, method: str, path: str, body=None, expect: Collection[int] | None = (200, 201)):
        """See `request`. `expect=None` accepts each status."""
        return request(
            method, f"{self.base_url}{path}", self.token, body, timeout_s=self.timeout_s, expect=expect
        )
