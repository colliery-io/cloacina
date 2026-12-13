from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define

from ..models.package_source_kind import PackageSourceKind
from ..types import UNSET, Unset

T = TypeVar("T", bound="SetPackageSourceRequest")


@_attrs_define
class SetPackageSourceRequest:
    """Request body for `PUT /v1/tenants/{tenant_id}/package-sources/{name}`:
    set one source, or replace it. Each kind uses some of the fields:

    - `git_https`: `host` and `token`; `username` is optional
      (default `x-access-token`).
    - `git_ssh`: `host`, `private_key` and `known_hosts`.
    - `cargo_registry`: `url` (the index URL); `token` is optional.
    - `python_index`: `url`; `username` and `password` are optional.

    The server refuses a field that the kind does not use. The `Debug` output hides
    each credential.

        Attributes:
            kind (PackageSourceKind): The kind of a package source.
            host (None | str | Unset): The host name, with a port for `git_https` only
                (`git.example.com`, `git.example.com:8443`).
            known_hosts (None | str | Unset): The `known_hosts` lines of the host of a `git_ssh` source.
            password (None | str | Unset): The password of a `python_index` source. Write-only.
            private_key (None | str | Unset): The private key of a `git_ssh` source, in OpenSSH or PEM form.
                Write-only.
            token (None | str | Unset): The token of a `git_https` or `cargo_registry` source. Write-only.
            url (None | str | Unset): The index URL of a cargo registry (`sparse+https://...`,
                `https://...` or `ssh://...`) or of a Python index (`https://...`).
                It must not hold a user name or a password: give them in their own
                fields.
            username (None | str | Unset): The user name of a `git_https` or `python_index` source.
    """

    kind: PackageSourceKind
    host: None | str | Unset = UNSET
    known_hosts: None | str | Unset = UNSET
    password: None | str | Unset = UNSET
    private_key: None | str | Unset = UNSET
    token: None | str | Unset = UNSET
    url: None | str | Unset = UNSET
    username: None | str | Unset = UNSET

    def to_dict(self) -> dict[str, Any]:
        kind = self.kind.value

        host: None | str | Unset
        if isinstance(self.host, Unset):
            host = UNSET
        else:
            host = self.host

        known_hosts: None | str | Unset
        if isinstance(self.known_hosts, Unset):
            known_hosts = UNSET
        else:
            known_hosts = self.known_hosts

        password: None | str | Unset
        if isinstance(self.password, Unset):
            password = UNSET
        else:
            password = self.password

        private_key: None | str | Unset
        if isinstance(self.private_key, Unset):
            private_key = UNSET
        else:
            private_key = self.private_key

        token: None | str | Unset
        if isinstance(self.token, Unset):
            token = UNSET
        else:
            token = self.token

        url: None | str | Unset
        if isinstance(self.url, Unset):
            url = UNSET
        else:
            url = self.url

        username: None | str | Unset
        if isinstance(self.username, Unset):
            username = UNSET
        else:
            username = self.username

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "kind": kind,
            }
        )
        if host is not UNSET:
            field_dict["host"] = host
        if known_hosts is not UNSET:
            field_dict["known_hosts"] = known_hosts
        if password is not UNSET:
            field_dict["password"] = password
        if private_key is not UNSET:
            field_dict["private_key"] = private_key
        if token is not UNSET:
            field_dict["token"] = token
        if url is not UNSET:
            field_dict["url"] = url
        if username is not UNSET:
            field_dict["username"] = username

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        kind = PackageSourceKind(d.pop("kind"))

        def _parse_host(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        host = _parse_host(d.pop("host", UNSET))

        def _parse_known_hosts(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        known_hosts = _parse_known_hosts(d.pop("known_hosts", UNSET))

        def _parse_password(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        password = _parse_password(d.pop("password", UNSET))

        def _parse_private_key(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        private_key = _parse_private_key(d.pop("private_key", UNSET))

        def _parse_token(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        token = _parse_token(d.pop("token", UNSET))

        def _parse_url(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        url = _parse_url(d.pop("url", UNSET))

        def _parse_username(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        username = _parse_username(d.pop("username", UNSET))

        set_package_source_request = cls(
            kind=kind,
            host=host,
            known_hosts=known_hosts,
            password=password,
            private_key=private_key,
            token=token,
            url=url,
            username=username,
        )

        return set_package_source_request
