from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="WorkflowDeletedResponse")


@_attrs_define
class WorkflowDeletedResponse:
    """`DELETE /tenants/{tenant_id}/workflows/{name}/{version}` response.

    Attributes:
        package_name (str): The name of the package that the call deleted.
        status (str): Always `"deleted"`.
        version (str): The version that the call deleted.
    """

    package_name: str
    status: str
    version: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        package_name = self.package_name

        status = self.status

        version = self.version

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package_name": package_name,
                "status": status,
                "version": version,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        package_name = d.pop("package_name")

        status = d.pop("status")

        version = d.pop("version")

        workflow_deleted_response = cls(
            package_name=package_name,
            status=status,
            version=version,
        )

        workflow_deleted_response.additional_properties = d
        return workflow_deleted_response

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
