from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="ListResponseAgentInfoItemsItem")


@_attrs_define
class ListResponseAgentInfoItemsItem:
    """One live agent of the fleet roster, which the server keeps in the
    database.

        Attributes:
            agent_id (str): The id of the agent. The agent gives it at registration.
            available_capacity (int): The free capacity of the agent at its last heartbeat: `max_concurrency -
                in_flight`.
            capabilities (list[str]): The capability tags that the agent gives at registration
                (`--capabilities`).
            in_flight (int): The number of tasks that the agent runs now.
            max_concurrency (int): The largest number of tasks that the agent runs at one time.
            seconds_since_heartbeat (int): Seconds since the last heartbeat of this agent. An operator reads it
                to see if the agent is alive. The server computes it from the
                wall-clock time of the heartbeat in the roster.
            target_triple (str): The target triple of the agent, for example `x86_64-unknown-linux-gnu`.
                The fleet sends an agent only the packages that have a build for its
                platform.
            tenant_id (None | str | Unset): The tenant that the agent registered for, if any.
    """

    agent_id: str
    available_capacity: int
    capabilities: list[str]
    in_flight: int
    max_concurrency: int
    seconds_since_heartbeat: int
    target_triple: str
    tenant_id: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        agent_id = self.agent_id

        available_capacity = self.available_capacity

        capabilities = self.capabilities

        in_flight = self.in_flight

        max_concurrency = self.max_concurrency

        seconds_since_heartbeat = self.seconds_since_heartbeat

        target_triple = self.target_triple

        tenant_id: None | str | Unset
        if isinstance(self.tenant_id, Unset):
            tenant_id = UNSET
        else:
            tenant_id = self.tenant_id

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "agent_id": agent_id,
                "available_capacity": available_capacity,
                "capabilities": capabilities,
                "in_flight": in_flight,
                "max_concurrency": max_concurrency,
                "seconds_since_heartbeat": seconds_since_heartbeat,
                "target_triple": target_triple,
            }
        )
        if tenant_id is not UNSET:
            field_dict["tenant_id"] = tenant_id

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        agent_id = d.pop("agent_id")

        available_capacity = d.pop("available_capacity")

        capabilities = cast(list[str], d.pop("capabilities"))

        in_flight = d.pop("in_flight")

        max_concurrency = d.pop("max_concurrency")

        seconds_since_heartbeat = d.pop("seconds_since_heartbeat")

        target_triple = d.pop("target_triple")

        def _parse_tenant_id(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        tenant_id = _parse_tenant_id(d.pop("tenant_id", UNSET))

        list_response_agent_info_items_item = cls(
            agent_id=agent_id,
            available_capacity=available_capacity,
            capabilities=capabilities,
            in_flight=in_flight,
            max_concurrency=max_concurrency,
            seconds_since_heartbeat=seconds_since_heartbeat,
            target_triple=target_triple,
            tenant_id=tenant_id,
        )

        list_response_agent_info_items_item.additional_properties = d
        return list_response_agent_info_items_item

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
