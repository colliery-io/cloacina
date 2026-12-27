from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="CompilerTenantQueue")


@_attrs_define
class CompilerTenantQueue:
    """The build queue of one tenant, in [`CompilerStatus`].

    Attributes:
        building (int): Packages of the tenant that build now.
        pending (int): Packages of the tenant that wait for a compiler.
        tenant (str): The tenant. `public` is the tenant of the default schema.
    """

    building: int
    pending: int
    tenant: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        building = self.building

        pending = self.pending

        tenant = self.tenant

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "building": building,
                "pending": pending,
                "tenant": tenant,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        building = d.pop("building")

        pending = d.pop("pending")

        tenant = d.pop("tenant")

        compiler_tenant_queue = cls(
            building=building,
            pending=pending,
            tenant=tenant,
        )

        compiler_tenant_queue.additional_properties = d
        return compiler_tenant_queue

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
