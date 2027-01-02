from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define

T = TypeVar("T", bound="SetTenantPriorityLimitRequest")


@_attrs_define
class SetTenantPriorityLimitRequest:
    """Request body for `PUT /tenants/{tenant_id}/limits/priority`.

    Attributes:
        max_priority (int): The best priority that the work of the tenant can have, 0 to 10. 0 is
            no limit.
    """

    max_priority: int

    def to_dict(self) -> dict[str, Any]:
        max_priority = self.max_priority

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "max_priority": max_priority,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        max_priority = d.pop("max_priority")

        set_tenant_priority_limit_request = cls(
            max_priority=max_priority,
        )

        return set_tenant_priority_limit_request
