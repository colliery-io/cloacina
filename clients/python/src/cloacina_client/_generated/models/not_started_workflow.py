from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="NotStartedWorkflow")


@_attrs_define
class NotStartedWorkflow:
    """One workflow that a manual trigger fire could not start.

    Attributes:
        code (str): The error code, as the execute route gives it: `workflow_not_loaded`
            or `execution_failed`.
        error (str): Why the workflow did not start.
        workflow_name (str): The name of the workflow that did not start.
    """

    code: str
    error: str
    workflow_name: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        code = self.code

        error = self.error

        workflow_name = self.workflow_name

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "code": code,
                "error": error,
                "workflow_name": workflow_name,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        code = d.pop("code")

        error = d.pop("error")

        workflow_name = d.pop("workflow_name")

        not_started_workflow = cls(
            code=code,
            error=error,
            workflow_name=workflow_name,
        )

        not_started_workflow.additional_properties = d
        return not_started_workflow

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
