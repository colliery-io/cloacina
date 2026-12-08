from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="CreateInstanceRequest")


@_attrs_define
class CreateInstanceRequest:
    """Body for `POST /tenants/{tenant_id}/workflows/{name}/instances`.

    Attributes:
        instance_name (str): Instance name, unique per `(workflow_name, instance_name)` within the
            tenant.
        catchup_policy (None | str | Unset): What the schedule does with the fire times that it missed while no
            scheduler ran. `skip` (the default) fires once. `run_all` fires each of
            them, oldest first. Needs `cron`.
        cron (None | str | Unset): Cron expression. Without it, the server creates the instance
            **unscheduled**: a durable named param binding that never fires on its
            own.
        enabled (bool | None | Unset): Whether the schedule is on when the server creates it. Defaults to
            `true`.
        max_active_runs (int | None | Unset): The most executions of this schedule that may be active at once, 1 or
            more. At the limit, the scheduler starts no new execution and leaves
            the schedule due. Without it, a `run_all` schedule runs one fire at a
            time, and a `skip` schedule has no limit. Needs `cron`.
        params (Any | Unset): Parameter values bound to this instance. The server validates them
            against the `params(...)` slots that the workflow declares.
        priority (int | None | Unset): The workflow priority of each fire, 0 (the highest) to 10.
            The server holds each fire to the limit of the creator at the time of
            the fire. It does not refuse a priority above the limit. Not set: the
            priority that the workflow declares.
        timezone (None | str | Unset): IANA timezone for `cron`. Defaults to `UTC`.
    """

    instance_name: str
    catchup_policy: None | str | Unset = UNSET
    cron: None | str | Unset = UNSET
    enabled: bool | None | Unset = UNSET
    max_active_runs: int | None | Unset = UNSET
    params: Any | Unset = UNSET
    priority: int | None | Unset = UNSET
    timezone: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        instance_name = self.instance_name

        catchup_policy: None | str | Unset
        if isinstance(self.catchup_policy, Unset):
            catchup_policy = UNSET
        else:
            catchup_policy = self.catchup_policy

        cron: None | str | Unset
        if isinstance(self.cron, Unset):
            cron = UNSET
        else:
            cron = self.cron

        enabled: bool | None | Unset
        if isinstance(self.enabled, Unset):
            enabled = UNSET
        else:
            enabled = self.enabled

        max_active_runs: int | None | Unset
        if isinstance(self.max_active_runs, Unset):
            max_active_runs = UNSET
        else:
            max_active_runs = self.max_active_runs

        params = self.params

        priority: int | None | Unset
        if isinstance(self.priority, Unset):
            priority = UNSET
        else:
            priority = self.priority

        timezone: None | str | Unset
        if isinstance(self.timezone, Unset):
            timezone = UNSET
        else:
            timezone = self.timezone

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "instance_name": instance_name,
            }
        )
        if catchup_policy is not UNSET:
            field_dict["catchup_policy"] = catchup_policy
        if cron is not UNSET:
            field_dict["cron"] = cron
        if enabled is not UNSET:
            field_dict["enabled"] = enabled
        if max_active_runs is not UNSET:
            field_dict["max_active_runs"] = max_active_runs
        if params is not UNSET:
            field_dict["params"] = params
        if priority is not UNSET:
            field_dict["priority"] = priority
        if timezone is not UNSET:
            field_dict["timezone"] = timezone

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        instance_name = d.pop("instance_name")

        def _parse_catchup_policy(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        catchup_policy = _parse_catchup_policy(d.pop("catchup_policy", UNSET))

        def _parse_cron(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        cron = _parse_cron(d.pop("cron", UNSET))

        def _parse_enabled(data: object) -> bool | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(bool | None | Unset, data)

        enabled = _parse_enabled(d.pop("enabled", UNSET))

        def _parse_max_active_runs(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        max_active_runs = _parse_max_active_runs(d.pop("max_active_runs", UNSET))

        params = d.pop("params", UNSET)

        def _parse_priority(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        priority = _parse_priority(d.pop("priority", UNSET))

        def _parse_timezone(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        timezone = _parse_timezone(d.pop("timezone", UNSET))

        create_instance_request = cls(
            instance_name=instance_name,
            catchup_policy=catchup_policy,
            cron=cron,
            enabled=enabled,
            max_active_runs=max_active_runs,
            params=params,
            priority=priority,
            timezone=timezone,
        )

        create_instance_request.additional_properties = d
        return create_instance_request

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
