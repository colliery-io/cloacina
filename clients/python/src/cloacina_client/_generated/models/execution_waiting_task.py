from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

if TYPE_CHECKING:
    from ..models.task_wait_reason import TaskWaitReason


T = TypeVar("T", bound="ExecutionWaitingTask")


@_attrs_define
class ExecutionWaitingTask:
    """The waiting task of a row of the executions list.

    Attributes:
        id (str): Task execution UUID.
        task_name (str): Task identifier within the workflow.
        wait_reason (TaskWaitReason): Why a task waits: a short code and the same in words.

            The codes are an open set: a client shows an unknown code with its
            message. The codes of this release: `plugin_interface`, `no_agent`,
            `platform`, `too_large`, `no_capacity`, `agent_refused`,
            `artifact_fetch`, `dispatch_retry`, `secret_keys`, `pool_at_max`,
            `tenant_agent_limit`, `task_not_loaded`.
        waiting_tasks (int): How many tasks of the execution wait, this one included.
    """

    id: str
    task_name: str
    wait_reason: TaskWaitReason
    waiting_tasks: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        id = self.id

        task_name = self.task_name

        wait_reason = self.wait_reason.to_dict()

        waiting_tasks = self.waiting_tasks

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "task_name": task_name,
                "wait_reason": wait_reason,
                "waiting_tasks": waiting_tasks,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.task_wait_reason import TaskWaitReason

        d = dict(src_dict)
        id = d.pop("id")

        task_name = d.pop("task_name")

        wait_reason = TaskWaitReason.from_dict(d.pop("wait_reason"))

        waiting_tasks = d.pop("waiting_tasks")

        execution_waiting_task = cls(
            id=id,
            task_name=task_name,
            wait_reason=wait_reason,
            waiting_tasks=waiting_tasks,
        )

        execution_waiting_task.additional_properties = d
        return execution_waiting_task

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
