from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..models.package_source_kind import PackageSourceKind
from ..types import UNSET, Unset

T = TypeVar("T", bound="ListResponsePackageSourceInfoItemsItem")


@_attrs_define
class ListResponsePackageSourceInfoItemsItem:
    """One package source of a tenant, as an answer gives it. It never holds a
    credential: `has_credential` says whether the source has one.

        Attributes:
            created_at (str): RFC 3339 timestamp.
            has_credential (bool): Whether the source has a token, a password or a private key.
            kind (PackageSourceKind): The kind of a package source.
            name (str): The name of the source. For a `cargo_registry`, the registry name.
            updated_at (str): RFC 3339 timestamp.
            host (None | str | Unset): The host name of a `git_https` or `git_ssh` source.
            url (None | str | Unset): The index URL of a `cargo_registry` or `python_index` source.
            username (None | str | Unset): The user name of a `git_https` or `python_index` source.
    """

    created_at: str
    has_credential: bool
    kind: PackageSourceKind
    name: str
    updated_at: str
    host: None | str | Unset = UNSET
    url: None | str | Unset = UNSET
    username: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        created_at = self.created_at

        has_credential = self.has_credential

        kind = self.kind.value

        name = self.name

        updated_at = self.updated_at

        host: None | str | Unset
        if isinstance(self.host, Unset):
            host = UNSET
        else:
            host = self.host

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
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "created_at": created_at,
                "has_credential": has_credential,
                "kind": kind,
                "name": name,
                "updated_at": updated_at,
            }
        )
        if host is not UNSET:
            field_dict["host"] = host
        if url is not UNSET:
            field_dict["url"] = url
        if username is not UNSET:
            field_dict["username"] = username

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        created_at = d.pop("created_at")

        has_credential = d.pop("has_credential")

        kind = PackageSourceKind(d.pop("kind"))

        name = d.pop("name")

        updated_at = d.pop("updated_at")

        def _parse_host(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        host = _parse_host(d.pop("host", UNSET))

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

        list_response_package_source_info_items_item = cls(
            created_at=created_at,
            has_credential=has_credential,
            kind=kind,
            name=name,
            updated_at=updated_at,
            host=host,
            url=url,
            username=username,
        )

        list_response_package_source_info_items_item.additional_properties = d
        return list_response_package_source_info_items_item

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> Any:
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: Any) -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
