from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="KeyCreatedResponse")


@_attrs_define
class KeyCreatedResponse:
    """`201 Created` body for a new API key. The server returns the plaintext
    `key` exactly once; a client cannot get it again.

        Attributes:
            created_at (str): RFC 3339 timestamp.
            id (str): Key UUID.
            is_admin (bool): Platform admin flag. Only `POST /auth/keys` with
                `platform_admin: true`, and the bootstrap, set it.
            key (str): One-time plaintext API key.
            name (str): The name of the key.
            permissions (str): Role string: `read` | `write` | `admin` | `agent`.
            expires_at (None | str | Unset): When the key expires (RFC 3339); `null`: it does not expire.
            max_priority (int | None | Unset): The highest priority the key may set; `null`: the default of its
                role.
            tenant_id (None | str | Unset): Tenant scope; `null` for global keys.
    """

    created_at: str
    id: str
    is_admin: bool
    key: str
    name: str
    permissions: str
    expires_at: None | str | Unset = UNSET
    max_priority: int | None | Unset = UNSET
    tenant_id: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        created_at = self.created_at

        id = self.id

        is_admin = self.is_admin

        key = self.key

        name = self.name

        permissions = self.permissions

        expires_at: None | str | Unset
        if isinstance(self.expires_at, Unset):
            expires_at = UNSET
        else:
            expires_at = self.expires_at

        max_priority: int | None | Unset
        if isinstance(self.max_priority, Unset):
            max_priority = UNSET
        else:
            max_priority = self.max_priority

        tenant_id: None | str | Unset
        if isinstance(self.tenant_id, Unset):
            tenant_id = UNSET
        else:
            tenant_id = self.tenant_id

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "created_at": created_at,
                "id": id,
                "is_admin": is_admin,
                "key": key,
                "name": name,
                "permissions": permissions,
            }
        )
        if expires_at is not UNSET:
            field_dict["expires_at"] = expires_at
        if max_priority is not UNSET:
            field_dict["max_priority"] = max_priority
        if tenant_id is not UNSET:
            field_dict["tenant_id"] = tenant_id

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        created_at = d.pop("created_at")

        id = d.pop("id")

        is_admin = d.pop("is_admin")

        key = d.pop("key")

        name = d.pop("name")

        permissions = d.pop("permissions")

        def _parse_expires_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        expires_at = _parse_expires_at(d.pop("expires_at", UNSET))

        def _parse_max_priority(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        max_priority = _parse_max_priority(d.pop("max_priority", UNSET))

        def _parse_tenant_id(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        tenant_id = _parse_tenant_id(d.pop("tenant_id", UNSET))

        key_created_response = cls(
            created_at=created_at,
            id=id,
            is_admin=is_admin,
            key=key,
            name=name,
            permissions=permissions,
            expires_at=expires_at,
            max_priority=max_priority,
            tenant_id=tenant_id,
        )

        key_created_response.additional_properties = d
        return key_created_response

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
