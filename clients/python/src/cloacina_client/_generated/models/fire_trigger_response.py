from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.fired_execution import FiredExecution


T = TypeVar("T", bound="FireTriggerResponse")


@_attrs_define
class FireTriggerResponse:
    """`POST /tenants/{tenant_id}/triggers/{name}/fire` response.

    Attributes:
        executions (list[FiredExecution]): The started executions: `(workflow_name, execution_id)`.
        fired (int): How many workflows the server fired (the fan-out count). They are the
            `on = ..` workflow of the trigger and its subscribers, each once.
        tenant_id (str): The tenant of the trigger.
        trigger (str): The name of the trigger that the server fired.
        skipped_paused (list[str] | Unset): The paused workflows of the trigger, which the server did not start. An
            older server does not send the field.
    """

    executions: list[FiredExecution]
    fired: int
    tenant_id: str
    trigger: str
    skipped_paused: list[str] | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        executions = []
        for executions_item_data in self.executions:
            executions_item = executions_item_data.to_dict()
            executions.append(executions_item)

        fired = self.fired

        tenant_id = self.tenant_id

        trigger = self.trigger

        skipped_paused: list[str] | Unset = UNSET
        if not isinstance(self.skipped_paused, Unset):
            skipped_paused = self.skipped_paused

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "executions": executions,
                "fired": fired,
                "tenant_id": tenant_id,
                "trigger": trigger,
            }
        )
        if skipped_paused is not UNSET:
            field_dict["skipped_paused"] = skipped_paused

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.fired_execution import FiredExecution

        d = dict(src_dict)
        executions = []
        _executions = d.pop("executions")
        for executions_item_data in _executions:
            executions_item = FiredExecution.from_dict(executions_item_data)

            executions.append(executions_item)

        fired = d.pop("fired")

        tenant_id = d.pop("tenant_id")

        trigger = d.pop("trigger")

        skipped_paused = cast(list[str], d.pop("skipped_paused", UNSET))

        fire_trigger_response = cls(
            executions=executions,
            fired=fired,
            tenant_id=tenant_id,
            trigger=trigger,
            skipped_paused=skipped_paused,
        )

        fire_trigger_response.additional_properties = d
        return fire_trigger_response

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
