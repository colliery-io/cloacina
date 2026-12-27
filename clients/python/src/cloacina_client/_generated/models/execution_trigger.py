from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="ExecutionTrigger")


@_attrs_define
class ExecutionTrigger:
    """The schedule that started an execution (CLOACINA-T-1568), as it was at
    that time. It stays after a delete of the schedule (CLOACINA-T-1640). The
    fields have the names of the trigger list.

        Attributes:
            id (str): Schedule UUID. `GET /tenants/{tenant_id}/triggers/{name}` takes it as
                `name` for a `cron` or `trigger` schedule that exists.
            schedule_type (str): `cron`, `trigger` or `backfill`.
            workflow_name (str): The workflow that the schedule starts.
            cron_expression (None | str | Unset): The cron expression of a `cron` schedule.
            trigger_name (None | str | Unset): The name of the trigger of the schedule. `null` for a `cron` schedule
                that no named trigger declares.
    """

    id: str
    schedule_type: str
    workflow_name: str
    cron_expression: None | str | Unset = UNSET
    trigger_name: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        id = self.id

        schedule_type = self.schedule_type

        workflow_name = self.workflow_name

        cron_expression: None | str | Unset
        if isinstance(self.cron_expression, Unset):
            cron_expression = UNSET
        else:
            cron_expression = self.cron_expression

        trigger_name: None | str | Unset
        if isinstance(self.trigger_name, Unset):
            trigger_name = UNSET
        else:
            trigger_name = self.trigger_name

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "schedule_type": schedule_type,
                "workflow_name": workflow_name,
            }
        )
        if cron_expression is not UNSET:
            field_dict["cron_expression"] = cron_expression
        if trigger_name is not UNSET:
            field_dict["trigger_name"] = trigger_name

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        id = d.pop("id")

        schedule_type = d.pop("schedule_type")

        workflow_name = d.pop("workflow_name")

        def _parse_cron_expression(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        cron_expression = _parse_cron_expression(d.pop("cron_expression", UNSET))

        def _parse_trigger_name(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        trigger_name = _parse_trigger_name(d.pop("trigger_name", UNSET))

        execution_trigger = cls(
            id=id,
            schedule_type=schedule_type,
            workflow_name=workflow_name,
            cron_expression=cron_expression,
            trigger_name=trigger_name,
        )

        execution_trigger.additional_properties = d
        return execution_trigger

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
