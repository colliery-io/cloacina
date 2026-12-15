from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.stored_context import StoredContext


T = TypeVar("T", bound="TaskContextDetail")


@_attrs_define
class TaskContextDetail:
    """The context that one task returned.

    Attributes:
        task_id (str): The task execution id: the `id` of the task in the task list of the
            execution.
        task_name (str): The name of the task in the workflow.
        context (None | StoredContext | Unset):
    """

    task_id: str
    task_name: str
    context: None | StoredContext | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.stored_context import StoredContext

        task_id = self.task_id

        task_name = self.task_name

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
                "task_id": task_id,
                "task_name": task_name,
            }
        )
        if context is not UNSET:
            field_dict["context"] = context

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.stored_context import StoredContext

        d = dict(src_dict)
        task_id = d.pop("task_id")

        task_name = d.pop("task_name")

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

        task_context_detail = cls(
            task_id=task_id,
            task_name=task_name,
            context=context,
        )

        task_context_detail.additional_properties = d
        return task_context_detail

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
