from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="CancelExecutionResponse")


@_attrs_define
class CancelExecutionResponse:
    """`POST /tenants/{tenant_id}/executions/{exec_id}/cancel` response.

    Attributes:
        agents_told (int): How many of those tasks ran on an agent that the server told to stop
            them.
        cancelled (bool): `true` when this call cancelled the execution. `false` when the
            execution had ended (`Completed`, `Failed` or `Cancelled`) and nothing
            changed.
        execution_id (str): The UUID of the execution.
        status (str): The status of the execution after the call: `Cancelled`, or the
            status of an execution that ended before the call.
        tasks_cancelled (int): How many tasks of the execution this call moved to `Cancelled`: the
            ones that waited and the ones that ran.
        tenant_id (str): The tenant of the execution.
    """

    agents_told: int
    cancelled: bool
    execution_id: str
    status: str
    tasks_cancelled: int
    tenant_id: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        agents_told = self.agents_told

        cancelled = self.cancelled

        execution_id = self.execution_id

        status = self.status

        tasks_cancelled = self.tasks_cancelled

        tenant_id = self.tenant_id

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "agents_told": agents_told,
                "cancelled": cancelled,
                "execution_id": execution_id,
                "status": status,
                "tasks_cancelled": tasks_cancelled,
                "tenant_id": tenant_id,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        agents_told = d.pop("agents_told")

        cancelled = d.pop("cancelled")

        execution_id = d.pop("execution_id")

        status = d.pop("status")

        tasks_cancelled = d.pop("tasks_cancelled")

        tenant_id = d.pop("tenant_id")

        cancel_execution_response = cls(
            agents_told=agents_told,
            cancelled=cancelled,
            execution_id=execution_id,
            status=status,
            tasks_cancelled=tasks_cancelled,
            tenant_id=tenant_id,
        )

        cancel_execution_response.additional_properties = d
        return cancel_execution_response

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
