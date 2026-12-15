from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="FleetScaleInfo")


@_attrs_define
class FleetScaleInfo:
    """A tenant's fleet-scaling view: requested count, live count, and the ceiling.

    Attributes:
        actual_count (int): Agents of this tenant that are live now (with a recent heartbeat). The
            server reads them from the roster in the database. The count is of the
            WHOLE fleet, whatever server replica each agent registered with.
        default_max_agents (int): Platform-wide default (`CLOACINA_DEFAULT_MAX_AGENTS`).
        desired_count (int): The tenant's requested agent count (self-service provisioning target).
        effective_limit (int): The hard ceiling of provisioning: the override of the tenant if it has
            one, else the platform default.
        tenant_id (str): The tenant.
    """

    actual_count: int
    default_max_agents: int
    desired_count: int
    effective_limit: int
    tenant_id: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        actual_count = self.actual_count

        default_max_agents = self.default_max_agents

        desired_count = self.desired_count

        effective_limit = self.effective_limit

        tenant_id = self.tenant_id

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "actual_count": actual_count,
                "default_max_agents": default_max_agents,
                "desired_count": desired_count,
                "effective_limit": effective_limit,
                "tenant_id": tenant_id,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        actual_count = d.pop("actual_count")

        default_max_agents = d.pop("default_max_agents")

        desired_count = d.pop("desired_count")

        effective_limit = d.pop("effective_limit")

        tenant_id = d.pop("tenant_id")

        fleet_scale_info = cls(
            actual_count=actual_count,
            default_max_agents=default_max_agents,
            desired_count=desired_count,
            effective_limit=effective_limit,
            tenant_id=tenant_id,
        )

        fleet_scale_info.additional_properties = d
        return fleet_scale_info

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
