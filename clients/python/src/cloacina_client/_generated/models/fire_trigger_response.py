from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.fired_execution import FiredExecution
    from ..models.not_started_workflow import NotStartedWorkflow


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
        not_started (list[NotStartedWorkflow] | Unset): The other workflows of the trigger that did not start, each with
            the
            reason. An older server does not send the field.
        skipped_paused (list[str] | Unset): The paused workflows of the trigger, which the server did not start. An
            older server does not send the field.
    """

    executions: list[FiredExecution]
    fired: int
    tenant_id: str
    trigger: str
    not_started: list[NotStartedWorkflow] | Unset = UNSET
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

        not_started: list[dict[str, Any]] | Unset = UNSET
        if not isinstance(self.not_started, Unset):
            not_started = []
            for not_started_item_data in self.not_started:
                not_started_item = not_started_item_data.to_dict()
                not_started.append(not_started_item)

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
        if not_started is not UNSET:
            field_dict["not_started"] = not_started
        if skipped_paused is not UNSET:
            field_dict["skipped_paused"] = skipped_paused

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.fired_execution import FiredExecution
        from ..models.not_started_workflow import NotStartedWorkflow

        d = dict(src_dict)
        executions = []
        _executions = d.pop("executions")
        for executions_item_data in _executions:
            executions_item = FiredExecution.from_dict(executions_item_data)

            executions.append(executions_item)

        fired = d.pop("fired")

        tenant_id = d.pop("tenant_id")

        trigger = d.pop("trigger")

        _not_started = d.pop("not_started", UNSET)
        not_started: list[NotStartedWorkflow] | Unset = UNSET
        if _not_started is not UNSET:
            not_started = []
            for not_started_item_data in _not_started:
                not_started_item = NotStartedWorkflow.from_dict(not_started_item_data)

                not_started.append(not_started_item)

        skipped_paused = cast(list[str], d.pop("skipped_paused", UNSET))

        fire_trigger_response = cls(
            executions=executions,
            fired=fired,
            tenant_id=tenant_id,
            trigger=trigger,
            not_started=not_started,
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
