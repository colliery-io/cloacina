from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.stored_context import StoredContext
    from ..models.task_context_detail import TaskContextDetail


T = TypeVar("T", bound="ExecutionContextResponse")


@_attrs_define
class ExecutionContextResponse:
    """`GET /tenants/{tenant_id}/executions/{id}/context` response: the stored
    context values of an execution (CLOACINA-T-1507).

        Attributes:
            execution_id (str): The UUID of the execution.
            max_context_bytes (int): The largest context, in bytes, that the answer gives with its values.
            max_total_bytes (int): The largest sum of context sizes, in bytes, that one answer gives
                with their values.
            tasks (list[TaskContextDetail]): The context that each task returned, in task name order. A task
                that has not ended has no row.
            tenant_id (str): The tenant of the execution.
            context (None | StoredContext | Unset):
    """

    execution_id: str
    max_context_bytes: int
    max_total_bytes: int
    tasks: list[TaskContextDetail]
    tenant_id: str
    context: None | StoredContext | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.stored_context import StoredContext

        execution_id = self.execution_id

        max_context_bytes = self.max_context_bytes

        max_total_bytes = self.max_total_bytes

        tasks = []
        for tasks_item_data in self.tasks:
            tasks_item = tasks_item_data.to_dict()
            tasks.append(tasks_item)

        tenant_id = self.tenant_id

        context: dict[str, Any] | None | Unset
        if isinstance(self.context, Unset):
            context = UNSET
        elif isinstance(self.context, StoredContext):
            context = self.context.to_dict()
        else:
            context = self.context

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "execution_id": execution_id,
                "max_context_bytes": max_context_bytes,
                "max_total_bytes": max_total_bytes,
                "tasks": tasks,
                "tenant_id": tenant_id,
            }
        )
        if context is not UNSET:
            field_dict["context"] = context

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.stored_context import StoredContext
        from ..models.task_context_detail import TaskContextDetail

        d = dict(src_dict)
        execution_id = d.pop("execution_id")

        max_context_bytes = d.pop("max_context_bytes")

        max_total_bytes = d.pop("max_total_bytes")

        tasks = []
        _tasks = d.pop("tasks")
        for tasks_item_data in _tasks:
            tasks_item = TaskContextDetail.from_dict(tasks_item_data)

            tasks.append(tasks_item)

        tenant_id = d.pop("tenant_id")

        def _parse_context(data: object) -> None | StoredContext | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                context_type_0 = StoredContext.from_dict(data)

                return context_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(None | StoredContext | Unset, data)

        context = _parse_context(d.pop("context", UNSET))

        execution_context_response = cls(
            execution_id=execution_id,
            max_context_bytes=max_context_bytes,
            max_total_bytes=max_total_bytes,
            tasks=tasks,
            tenant_id=tenant_id,
            context=context,
        )

        execution_context_response.additional_properties = d
        return execution_context_response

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
