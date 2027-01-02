from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="TenantPriorityLimitInfo")


@_attrs_define
class TenantPriorityLimitInfo:
    """The priority limit of a tenant: `GET`, `PUT` and
    `DELETE /tenants/{tenant_id}/limits/priority` (CLOACINA-T-1813).

        Attributes:
            max_priority (int): The best priority that the work of the tenant can have, 0 to 10. 0 is
                the best priority, so 0 is no limit.
            tenant_id (str): The tenant of the limit.
    """

    max_priority: int
    tenant_id: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        max_priority = self.max_priority

        tenant_id = self.tenant_id

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "max_priority": max_priority,
                "tenant_id": tenant_id,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        max_priority = d.pop("max_priority")

        tenant_id = d.pop("tenant_id")

        tenant_priority_limit_info = cls(
            max_priority=max_priority,
            tenant_id=tenant_id,
        )

        tenant_priority_limit_info.additional_properties = d
        return tenant_priority_limit_info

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
