from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.execution_failed_task import ExecutionFailedTask
    from ..models.execution_trigger import ExecutionTrigger
    from ..models.execution_waiting_task import ExecutionWaitingTask
    from ..models.priority_grant import PriorityGrant


T = TypeVar("T", bound="TenantListResponseExecutionSummaryItemsItem")


@_attrs_define
class TenantListResponseExecutionSummaryItemsItem:
    """One row in the executions list.

    Attributes:
        id (str): Execution UUID.
        started_at (str): RFC 3339 timestamp.
        status (str): The status of the execution, for example `Pending`, `Running`,
            `Completed`, `Failed` or `Cancelled`.
        workflow_name (str): The name of the workflow that the execution runs.
        completed_at (None | str | Unset): RFC 3339 timestamp; `null` while the execution runs.
        failed_task (ExecutionFailedTask | None | Unset):
        priority (None | PriorityGrant | Unset):
        trigger (ExecutionTrigger | None | Unset):
        trigger_origin (None | str | Unset): What started the execution. `"manual"`: an operator started it with
            the REST execute endpoint, or fired a trigger by hand. `null`: a cron
            schedule, a trigger or a reactor started it. The UI marks a manual
            execution with a "manual" pill.
        waiting_task (ExecutionWaitingTask | None | Unset):
    """

    id: str
    started_at: str
    status: str
    workflow_name: str
    completed_at: None | str | Unset = UNSET
    failed_task: ExecutionFailedTask | None | Unset = UNSET
    priority: None | PriorityGrant | Unset = UNSET
    trigger: ExecutionTrigger | None | Unset = UNSET
    trigger_origin: None | str | Unset = UNSET
    waiting_task: ExecutionWaitingTask | None | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.execution_failed_task import ExecutionFailedTask
        from ..models.execution_trigger import ExecutionTrigger
        from ..models.execution_waiting_task import ExecutionWaitingTask
        from ..models.priority_grant import PriorityGrant

        id = self.id

        started_at = self.started_at

        status = self.status

        workflow_name = self.workflow_name

        completed_at: None | str | Unset
        if isinstance(self.completed_at, Unset):
            completed_at = UNSET
        else:
            completed_at = self.completed_at

        failed_task: dict[str, Any] | None | Unset
        if isinstance(self.failed_task, Unset):
            failed_task = UNSET
        elif isinstance(self.failed_task, ExecutionFailedTask):
            failed_task = self.failed_task.to_dict()
        else:
            failed_task = self.failed_task

        priority: dict[str, Any] | None | Unset
        if isinstance(self.priority, Unset):
            priority = UNSET
        elif isinstance(self.priority, PriorityGrant):
            priority = self.priority.to_dict()
        else:
            priority = self.priority

        trigger: dict[str, Any] | None | Unset
        if isinstance(self.trigger, Unset):
            trigger = UNSET
        elif isinstance(self.trigger, ExecutionTrigger):
            trigger = self.trigger.to_dict()
        else:
            trigger = self.trigger

        trigger_origin: None | str | Unset
        if isinstance(self.trigger_origin, Unset):
            trigger_origin = UNSET
        else:
            trigger_origin = self.trigger_origin

        waiting_task: dict[str, Any] | None | Unset
        if isinstance(self.waiting_task, Unset):
            waiting_task = UNSET
        elif isinstance(self.waiting_task, ExecutionWaitingTask):
            waiting_task = self.waiting_task.to_dict()
        else:
            waiting_task = self.waiting_task

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "started_at": started_at,
                "status": status,
                "workflow_name": workflow_name,
            }
        )
        if completed_at is not UNSET:
            field_dict["completed_at"] = completed_at
        if failed_task is not UNSET:
            field_dict["failed_task"] = failed_task
        if priority is not UNSET:
            field_dict["priority"] = priority
        if trigger is not UNSET:
            field_dict["trigger"] = trigger
        if trigger_origin is not UNSET:
            field_dict["trigger_origin"] = trigger_origin
        if waiting_task is not UNSET:
            field_dict["waiting_task"] = waiting_task

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.execution_failed_task import ExecutionFailedTask
        from ..models.execution_trigger import ExecutionTrigger
        from ..models.execution_waiting_task import ExecutionWaitingTask
        from ..models.priority_grant import PriorityGrant

        d = dict(src_dict)
        id = d.pop("id")

        started_at = d.pop("started_at")

        status = d.pop("status")

        workflow_name = d.pop("workflow_name")

        def _parse_completed_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        completed_at = _parse_completed_at(d.pop("completed_at", UNSET))

        def _parse_failed_task(data: object) -> ExecutionFailedTask | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                failed_task_type_0 = ExecutionFailedTask.from_dict(data)

                return failed_task_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(ExecutionFailedTask | None | Unset, data)

        failed_task = _parse_failed_task(d.pop("failed_task", UNSET))

        def _parse_priority(data: object) -> None | PriorityGrant | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                priority_type_0 = PriorityGrant.from_dict(data)

                return priority_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(None | PriorityGrant | Unset, data)

        priority = _parse_priority(d.pop("priority", UNSET))

        def _parse_trigger(data: object) -> ExecutionTrigger | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                trigger_type_0 = ExecutionTrigger.from_dict(data)

                return trigger_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(ExecutionTrigger | None | Unset, data)

        trigger = _parse_trigger(d.pop("trigger", UNSET))

        def _parse_trigger_origin(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        trigger_origin = _parse_trigger_origin(d.pop("trigger_origin", UNSET))

        def _parse_waiting_task(data: object) -> ExecutionWaitingTask | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                waiting_task_type_0 = ExecutionWaitingTask.from_dict(data)

                return waiting_task_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(ExecutionWaitingTask | None | Unset, data)

        waiting_task = _parse_waiting_task(d.pop("waiting_task", UNSET))

        tenant_list_response_execution_summary_items_item = cls(
            id=id,
            started_at=started_at,
            status=status,
            workflow_name=workflow_name,
            completed_at=completed_at,
            failed_task=failed_task,
            priority=priority,
            trigger=trigger,
            trigger_origin=trigger_origin,
            waiting_task=waiting_task,
        )

        tenant_list_response_execution_summary_items_item.additional_properties = d
        return tenant_list_response_execution_summary_items_item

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
