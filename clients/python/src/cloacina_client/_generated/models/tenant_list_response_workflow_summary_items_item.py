from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.needs_new_build import NeedsNewBuild


T = TypeVar("T", bound="TenantListResponseWorkflowSummaryItemsItem")


@_attrs_define
class TenantListResponseWorkflowSummaryItemsItem:
    """One row in the workflow list (`GET /tenants/{tenant_id}/workflows`).

    Attributes:
        created_at (str): RFC 3339 timestamp.
        id (str): Package UUID.
        package_name (str): The name of the package.
        tasks (list[str]): IDs of the tasks in this package.
        version (str): The version of the package.
        workflow_name (str): Executable workflow name (the identifier for an execute). Under the
            standard convention it is not the same as `package_name` (package
            `demo-slow-rust` → workflow `demo_slow_workflow`). It is `package_name`
            for a package that is older than the stored workflow name.
        build_status (None | str | Unset): The build state of the row: `success` for a package in service. A row
            that `include_unbuilt` adds has `pending`, `building` or `failed`, and
            the server has not loaded its workflow. Absent in an answer from an
            older server, where each row is in service.
        description (None | str | Unset): The description of the package, from its metadata. `null` when the
            package has none.
        load_error (None | str | Unset): Why the last load failed. Absent when `load_status` is not `failed`.
        load_status (None | str | Unset): What the last load of a built package gave. `loaded`: it passed.
            `waiting`: no server has loaded the package yet. `failed`: the last try
            of a server failed, and that server tries again.

            A `failed` package still runs on a server that loaded it. Absent for a row
            with no build, and in an answer from an older server.
        needs_new_build (NeedsNewBuild | None | Unset):
        paused (bool | Unset): True when an operator paused this workflow. A paused workflow refuses
            new executions until an operator resumes it.
        plugin_interface_version (int | None | Unset): The plugin interface version of the build of the package. Absent
            for a
            Python package with no native provider, and for a build with no recorded
            interface yet.
        uploaded_by (None | str | Unset): Who uploaded the package: the login identity, or the name of the API
            key. The server reads it from the audit record. `null` for a package
            that is older than the audit record.
    """

    created_at: str
    id: str
    package_name: str
    tasks: list[str]
    version: str
    workflow_name: str
    build_status: None | str | Unset = UNSET
    description: None | str | Unset = UNSET
    load_error: None | str | Unset = UNSET
    load_status: None | str | Unset = UNSET
    needs_new_build: NeedsNewBuild | None | Unset = UNSET
    paused: bool | Unset = UNSET
    plugin_interface_version: int | None | Unset = UNSET
    uploaded_by: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.needs_new_build import NeedsNewBuild

        created_at = self.created_at

        id = self.id

        package_name = self.package_name

        tasks = self.tasks

        version = self.version

        workflow_name = self.workflow_name

        build_status: None | str | Unset
        if isinstance(self.build_status, Unset):
            build_status = UNSET
        else:
            build_status = self.build_status

        description: None | str | Unset
        if isinstance(self.description, Unset):
            description = UNSET
        else:
            description = self.description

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

        needs_new_build: dict[str, Any] | None | Unset
        if isinstance(self.needs_new_build, Unset):
            needs_new_build = UNSET
        elif isinstance(self.needs_new_build, NeedsNewBuild):
            needs_new_build = self.needs_new_build.to_dict()
        else:
            needs_new_build = self.needs_new_build

        paused = self.paused

        plugin_interface_version: int | None | Unset
        if isinstance(self.plugin_interface_version, Unset):
            plugin_interface_version = UNSET
        else:
            plugin_interface_version = self.plugin_interface_version

        uploaded_by: None | str | Unset
        if isinstance(self.uploaded_by, Unset):
            uploaded_by = UNSET
        else:
            uploaded_by = self.uploaded_by

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "created_at": created_at,
                "id": id,
                "package_name": package_name,
                "tasks": tasks,
                "version": version,
                "workflow_name": workflow_name,
            }
        )
        if build_status is not UNSET:
            field_dict["build_status"] = build_status
        if description is not UNSET:
            field_dict["description"] = description
        if load_error is not UNSET:
            field_dict["load_error"] = load_error
        if load_status is not UNSET:
            field_dict["load_status"] = load_status
        if needs_new_build is not UNSET:
            field_dict["needs_new_build"] = needs_new_build
        if paused is not UNSET:
            field_dict["paused"] = paused
        if plugin_interface_version is not UNSET:
            field_dict["plugin_interface_version"] = plugin_interface_version
        if uploaded_by is not UNSET:
            field_dict["uploaded_by"] = uploaded_by

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.needs_new_build import NeedsNewBuild

        d = dict(src_dict)
        created_at = d.pop("created_at")

        id = d.pop("id")

        package_name = d.pop("package_name")

        tasks = cast(list[str], d.pop("tasks"))

        version = d.pop("version")

        workflow_name = d.pop("workflow_name")

        def _parse_build_status(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        build_status = _parse_build_status(d.pop("build_status", UNSET))

        def _parse_description(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        description = _parse_description(d.pop("description", UNSET))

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

        def _parse_needs_new_build(data: object) -> NeedsNewBuild | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                needs_new_build_type_0 = NeedsNewBuild.from_dict(data)

                return needs_new_build_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(NeedsNewBuild | None | Unset, data)

        needs_new_build = _parse_needs_new_build(d.pop("needs_new_build", UNSET))

        paused = d.pop("paused", UNSET)

        def _parse_plugin_interface_version(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        plugin_interface_version = _parse_plugin_interface_version(
            d.pop("plugin_interface_version", UNSET)
        )

        def _parse_uploaded_by(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        uploaded_by = _parse_uploaded_by(d.pop("uploaded_by", UNSET))

        tenant_list_response_workflow_summary_items_item = cls(
            created_at=created_at,
            id=id,
            package_name=package_name,
            tasks=tasks,
            version=version,
            workflow_name=workflow_name,
            build_status=build_status,
            description=description,
            load_error=load_error,
            load_status=load_status,
            needs_new_build=needs_new_build,
            paused=paused,
            plugin_interface_version=plugin_interface_version,
            uploaded_by=uploaded_by,
        )

        tenant_list_response_workflow_summary_items_item.additional_properties = d
        return tenant_list_response_workflow_summary_items_item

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
