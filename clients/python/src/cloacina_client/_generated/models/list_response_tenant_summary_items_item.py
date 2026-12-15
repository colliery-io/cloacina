from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..models.managed_by import ManagedBy
from ..types import UNSET, Unset

T = TypeVar("T", bound="ListResponseTenantSummaryItemsItem")


@_attrs_define
class ListResponseTenantSummaryItemsItem:
    """One row in the tenant list (`GET /tenants`).

    Attributes:
        name (str): The name of the tenant.
        managed_by (ManagedBy | Unset): Who owns the declared fields of a tenant or a pool (CLOACINA-T-1516).
        undeclared_at (None | str | Unset): When the tenants file stopped listing the tenant (RFC 3339). Absent
            when a file declares it now, or when no file ever declared it.
    """

    name: str
    managed_by: ManagedBy | Unset = UNSET
    undeclared_at: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        name = self.name

        managed_by: str | Unset = UNSET
        if not isinstance(self.managed_by, Unset):
            managed_by = self.managed_by.value

        undeclared_at: None | str | Unset
        if isinstance(self.undeclared_at, Unset):
            undeclared_at = UNSET
        else:
            undeclared_at = self.undeclared_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "name": name,
            }
        )
        if managed_by is not UNSET:
            field_dict["managed_by"] = managed_by
        if undeclared_at is not UNSET:
            field_dict["undeclared_at"] = undeclared_at

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        name = d.pop("name")

        _managed_by = d.pop("managed_by", UNSET)
        managed_by: ManagedBy | Unset
        if isinstance(_managed_by, Unset):
            managed_by = UNSET
        else:
            managed_by = ManagedBy(_managed_by)

        def _parse_undeclared_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        undeclared_at = _parse_undeclared_at(d.pop("undeclared_at", UNSET))

        list_response_tenant_summary_items_item = cls(
            name=name,
            managed_by=managed_by,
            undeclared_at=undeclared_at,
        )

        list_response_tenant_summary_items_item.additional_properties = d
        return list_response_tenant_summary_items_item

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
