from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="TenantDeclarationInfo")


@_attrs_define
class TenantDeclarationInfo:
    """A tenant or a pool that a tenants file declares or declared.

    Attributes:
        status (str): `declared`: the last applied file lists it. `undeclared`: the file
            does not list it. The server removes no undeclared tenant or pool.
        tenant_id (str): The tenant.
        declared_at (None | str | Unset): When a file first declared it (RFC 3339).
        file_digest (None | str | Unset): The digest of the file that last declared it. Absent for a pool that
            no file declared: a pool of a declared tenant that the file does not
            list.
        pool (None | str | Unset): The pool. Absent: the row of the tenant itself.
        updated_at (None | str | Unset): When its status last changed (RFC 3339).
    """

    status: str
    tenant_id: str
    declared_at: None | str | Unset = UNSET
    file_digest: None | str | Unset = UNSET
    pool: None | str | Unset = UNSET
    updated_at: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        status = self.status

        tenant_id = self.tenant_id

        declared_at: None | str | Unset
        if isinstance(self.declared_at, Unset):
            declared_at = UNSET
        else:
            declared_at = self.declared_at

        file_digest: None | str | Unset
        if isinstance(self.file_digest, Unset):
            file_digest = UNSET
        else:
            file_digest = self.file_digest

        pool: None | str | Unset
        if isinstance(self.pool, Unset):
            pool = UNSET
        else:
            pool = self.pool

        updated_at: None | str | Unset
        if isinstance(self.updated_at, Unset):
            updated_at = UNSET
        else:
            updated_at = self.updated_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "status": status,
                "tenant_id": tenant_id,
            }
        )
        if declared_at is not UNSET:
            field_dict["declared_at"] = declared_at
        if file_digest is not UNSET:
            field_dict["file_digest"] = file_digest
        if pool is not UNSET:
            field_dict["pool"] = pool
        if updated_at is not UNSET:
            field_dict["updated_at"] = updated_at

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        status = d.pop("status")

        tenant_id = d.pop("tenant_id")

        def _parse_declared_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        declared_at = _parse_declared_at(d.pop("declared_at", UNSET))

        def _parse_file_digest(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        file_digest = _parse_file_digest(d.pop("file_digest", UNSET))

        def _parse_pool(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        pool = _parse_pool(d.pop("pool", UNSET))

        def _parse_updated_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        updated_at = _parse_updated_at(d.pop("updated_at", UNSET))

        tenant_declaration_info = cls(
            status=status,
            tenant_id=tenant_id,
            declared_at=declared_at,
            file_digest=file_digest,
            pool=pool,
            updated_at=updated_at,
        )

        tenant_declaration_info.additional_properties = d
        return tenant_declaration_info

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
