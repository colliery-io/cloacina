from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.package_source import PackageSource


T = TypeVar("T", bound="ExecutionPackage")


@_attrs_define
class ExecutionPackage:
    """One package version an execution runs on (CLOACINA-T-1372).

    Attributes:
        package_id (str): Package UUID of the version.
        package_name (str): The name of the package.
        version (str): The version of the package.
        source (None | PackageSource | Unset):
    """

    package_id: str
    package_name: str
    version: str
    source: None | PackageSource | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_source import PackageSource

        package_id = self.package_id

        package_name = self.package_name

        version = self.version

        source: dict[str, Any] | None | Unset
        if isinstance(self.source, Unset):
            source = UNSET
        elif isinstance(self.source, PackageSource):
            source = self.source.to_dict()
        else:
            source = self.source

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package_id": package_id,
                "package_name": package_name,
                "version": version,
            }
        )
        if source is not UNSET:
            field_dict["source"] = source

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.package_source import PackageSource

        d = dict(src_dict)
        package_id = d.pop("package_id")

        package_name = d.pop("package_name")

        version = d.pop("version")

        def _parse_source(data: object) -> None | PackageSource | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                source_type_0 = PackageSource.from_dict(data)

                return source_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(None | PackageSource | Unset, data)

        source = _parse_source(d.pop("source", UNSET))

        execution_package = cls(
            package_id=package_id,
            package_name=package_name,
            version=version,
            source=source,
        )

        execution_package.additional_properties = d
        return execution_package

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
