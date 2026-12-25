from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

if TYPE_CHECKING:
    from ..models.agent_provider_entry import AgentProviderEntry


T = TypeVar("T", bound="AgentProvidersResponse")


@_attrs_define
class AgentProvidersResponse:
    """The constructor providers of a package, for an agent.

    Attributes:
        providers (list[AgentProviderEntry]): The constructor providers of the package for the `target_triple` of the
            agent. The list is empty when the package uses no constructors.
    """

    providers: list[AgentProviderEntry]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        providers = []
        for providers_item_data in self.providers:
            providers_item = providers_item_data.to_dict()
            providers.append(providers_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "providers": providers,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.agent_provider_entry import AgentProviderEntry

        d = dict(src_dict)
        providers = []
        _providers = d.pop("providers")
        for providers_item_data in _providers:
            providers_item = AgentProviderEntry.from_dict(providers_item_data)

            providers.append(providers_item)

        agent_providers_response = cls(
            providers=providers,
        )

        agent_providers_response.additional_properties = d
        return agent_providers_response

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
