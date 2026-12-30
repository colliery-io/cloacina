from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.package_source import PackageSource


T = TypeVar("T", bound="TenantListResponseWorkflowVersionSummaryItemsItem")


@_attrs_define
class TenantListResponseWorkflowVersionSummaryItemsItem:
    """One stored version of a package, in
    `GET /tenants/{tenant_id}/workflows/{name}/versions`.

        Attributes:
            active (bool): `true` for the version in service: built and not superseded. At most
                one version of a package is active.
            build_status (str): `pending`, `building`, `success`, `failed` or `skipped`. `skipped`: a
                newer version superseded this one before or during its build. It is
                final: the version never becomes active, and `build_error` says why. A
                later release can add a value: a client shows a value it does not
                know as it is.
            content_hash (str): SHA-256 of the uploaded archive.
            created_at (str): Upload time (RFC 3339).
            id (str): Package UUID of this version.
            package_name (str): The name of the package.
            superseded (bool): `true` once another version replaced this one, or a newer upload
                replaced it before its build.
            version (str): The version of this row.
            build_error (None | str | Unset): The error of the build, or the reason for `skipped`. Absent when the
                build had no error.
            compiled_at (None | str | Unset): Time the build succeeded (RFC 3339).
            describe_error (None | str | Unset): Why the compiler could not write the metadata document of this built
                version. Absent when the compiler described the version, or has not
                tried yet.
            load_error (None | str | Unset): Why the last load failed. When the server went back to an earlier
                version, the text names that version. Absent when `load_status` is not
                `failed`.
            load_status (None | str | Unset): What the last load of this version gave. For the active version it is
                `loaded`, `waiting` (no server has loaded it yet) or `failed`. For
                another version it is `failed` or absent.
            source (None | PackageSource | Unset):
            warnings (list[str] | Unset): What the build found in this version and did not refuse. An example is
                a computation graph of a Python package that does not run. Absent when
                there is none, and for a version that an older compiler built.
    """

    active: bool
    build_status: str
    content_hash: str
    created_at: str
    id: str
    package_name: str
    superseded: bool
    version: str
    build_error: None | str | Unset = UNSET
    compiled_at: None | str | Unset = UNSET
    describe_error: None | str | Unset = UNSET
    load_error: None | str | Unset = UNSET
    load_status: None | str | Unset = UNSET
    source: None | PackageSource | Unset = UNSET
    warnings: list[str] | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_source import PackageSource

        active = self.active

        build_status = self.build_status

        content_hash = self.content_hash

        created_at = self.created_at

        id = self.id

        package_name = self.package_name

        superseded = self.superseded

        version = self.version

        build_error: None | str | Unset
        if isinstance(self.build_error, Unset):
            build_error = UNSET
        else:
            build_error = self.build_error

        compiled_at: None | str | Unset
        if isinstance(self.compiled_at, Unset):
            compiled_at = UNSET
        else:
            compiled_at = self.compiled_at

        describe_error: None | str | Unset
        if isinstance(self.describe_error, Unset):
            describe_error = UNSET
        else:
            describe_error = self.describe_error

        load_error: None | str | Unset
        if isinstance(self.load_error, Unset):
            load_error = UNSET
        else:
            load_error = self.load_error

        load_status: None | str | Unset
        if isinstance(self.load_status, Unset):
            load_status = UNSET
        else:
            load_status = self.load_status

        source: dict[str, Any] | None | Unset
        if isinstance(self.source, Unset):
            source = UNSET
        elif isinstance(self.source, PackageSource):
            source = self.source.to_dict()
        else:
            source = self.source

        warnings: list[str] | Unset = UNSET
        if not isinstance(self.warnings, Unset):
            warnings = self.warnings

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "active": active,
                "build_status": build_status,
                "content_hash": content_hash,
                "created_at": created_at,
                "id": id,
                "package_name": package_name,
                "superseded": superseded,
                "version": version,
            }
        )
        if build_error is not UNSET:
            field_dict["build_error"] = build_error
        if compiled_at is not UNSET:
            field_dict["compiled_at"] = compiled_at
        if describe_error is not UNSET:
            field_dict["describe_error"] = describe_error
        if load_error is not UNSET:
            field_dict["load_error"] = load_error
        if load_status is not UNSET:
            field_dict["load_status"] = load_status
        if source is not UNSET:
            field_dict["source"] = source
        if warnings is not UNSET:
            field_dict["warnings"] = warnings

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.package_source import PackageSource

        d = dict(src_dict)
        active = d.pop("active")

        build_status = d.pop("build_status")

        content_hash = d.pop("content_hash")

        created_at = d.pop("created_at")

        id = d.pop("id")

        package_name = d.pop("package_name")

        superseded = d.pop("superseded")

        version = d.pop("version")

        def _parse_build_error(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        build_error = _parse_build_error(d.pop("build_error", UNSET))

        def _parse_compiled_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        compiled_at = _parse_compiled_at(d.pop("compiled_at", UNSET))

        def _parse_describe_error(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        describe_error = _parse_describe_error(d.pop("describe_error", UNSET))

        def _parse_load_error(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        load_error = _parse_load_error(d.pop("load_error", UNSET))

        def _parse_load_status(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        load_status = _parse_load_status(d.pop("load_status", UNSET))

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

        warnings = cast(list[str], d.pop("warnings", UNSET))

        tenant_list_response_workflow_version_summary_items_item = cls(
            active=active,
            build_status=build_status,
            content_hash=content_hash,
            created_at=created_at,
            id=id,
            package_name=package_name,
            superseded=superseded,
            version=version,
            build_error=build_error,
            compiled_at=compiled_at,
            describe_error=describe_error,
            load_error=load_error,
            load_status=load_status,
            source=source,
            warnings=warnings,
        )

        tenant_list_response_workflow_version_summary_items_item.additional_properties = d
        return tenant_list_response_workflow_version_summary_items_item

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
