from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="FiredExecution")


@_attrs_define
class FiredExecution:
    """One workflow that a manual trigger fire started.

    Attributes:
        execution_id (str): The UUID of the execution that the fire started.
        workflow_name (str): The name of the workflow that the fire started.
        priority_notice (None | str | Unset): The sentence when the priority limit of the tenant holds the execution
            (CLOACINA-T-1813). An older server does not send the field.
    """

    execution_id: str
    workflow_name: str
    priority_notice: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        execution_id = self.execution_id

        workflow_name = self.workflow_name

        priority_notice: None | str | Unset
        if isinstance(self.priority_notice, Unset):
            priority_notice = UNSET
        else:
            priority_notice = self.priority_notice

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "execution_id": execution_id,
                "workflow_name": workflow_name,
            }
        )
        if priority_notice is not UNSET:
            field_dict["priority_notice"] = priority_notice

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        execution_id = d.pop("execution_id")

        workflow_name = d.pop("workflow_name")

        def _parse_priority_notice(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        priority_notice = _parse_priority_notice(d.pop("priority_notice", UNSET))

        fired_execution = cls(
            execution_id=execution_id,
            workflow_name=workflow_name,
            priority_notice=priority_notice,
        )

        fired_execution.additional_properties = d
        return fired_execution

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
