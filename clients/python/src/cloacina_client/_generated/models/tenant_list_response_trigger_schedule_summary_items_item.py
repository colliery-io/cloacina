from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="TenantListResponseTriggerScheduleSummaryItemsItem")


@_attrs_define
class TenantListResponseTriggerScheduleSummaryItemsItem:
    """One row in the trigger list.

    Attributes:
        created_at (str): RFC 3339 timestamp.
        enabled (bool): `false` when the schedule is off. The scheduler does not fire a schedule
            that is off.
        id (str): Schedule UUID. `GET /tenants/{tenant_id}/triggers/{name}` takes it as
            `name`.
        schedule_type (str): `cron` or `trigger`.
        workflow_name (str): The name of the workflow that the schedule starts.
        cron_expression (None | str | Unset): The cron expression of a `cron` schedule. `None` for a `trigger`
            schedule.
        last_poll_at (None | str | Unset): RFC 3339 timestamp of the last poll of this trigger by the scheduler.
            Only for `trigger`-type schedules; `None` for cron, or before the first
            poll. The next poll is due `poll_interval_ms` after this.
        last_poll_error (None | str | Unset): Why the last poll of this trigger gave no answer. No agent of the
            tenant could take it, no answer came in time, the agent refused it, or
            the trigger returned an error. Nothing fired for that poll. `None`
            after a poll that answered fire or skip.
        last_run_at (None | str | Unset): RFC 3339 timestamp.
        next_run_at (None | str | Unset): RFC 3339 timestamp.
        paused (bool | Unset): True when an operator paused the schedule. The scheduler does not fire
            a paused schedule until an operator resumes it. It is not the same as
            `enabled`.
        paused_at (None | str | Unset): RFC 3339 timestamp of the pause, if an operator paused the schedule.
        poll_interval_ms (int | None | Unset): The poll interval in milliseconds of a `trigger` schedule. `None` for a
            `cron` schedule.
        trigger_name (None | str | Unset): The name of the trigger of the schedule. `None` for a `cron` schedule
            that no named trigger declares.
    """

    created_at: str
    enabled: bool
    id: str
    schedule_type: str
    workflow_name: str
    cron_expression: None | str | Unset = UNSET
    last_poll_at: None | str | Unset = UNSET
    last_poll_error: None | str | Unset = UNSET
    last_run_at: None | str | Unset = UNSET
    next_run_at: None | str | Unset = UNSET
    paused: bool | Unset = UNSET
    paused_at: None | str | Unset = UNSET
    poll_interval_ms: int | None | Unset = UNSET
    trigger_name: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        created_at = self.created_at

        enabled = self.enabled

        id = self.id

        schedule_type = self.schedule_type

        workflow_name = self.workflow_name

        cron_expression: None | str | Unset
        if isinstance(self.cron_expression, Unset):
            cron_expression = UNSET
        else:
            cron_expression = self.cron_expression

        last_poll_at: None | str | Unset
        if isinstance(self.last_poll_at, Unset):
            last_poll_at = UNSET
        else:
            last_poll_at = self.last_poll_at

        last_poll_error: None | str | Unset
        if isinstance(self.last_poll_error, Unset):
            last_poll_error = UNSET
        else:
            last_poll_error = self.last_poll_error

        last_run_at: None | str | Unset
        if isinstance(self.last_run_at, Unset):
            last_run_at = UNSET
        else:
            last_run_at = self.last_run_at

        next_run_at: None | str | Unset
        if isinstance(self.next_run_at, Unset):
            next_run_at = UNSET
        else:
            next_run_at = self.next_run_at

        paused = self.paused

        paused_at: None | str | Unset
        if isinstance(self.paused_at, Unset):
            paused_at = UNSET
        else:
            paused_at = self.paused_at

        poll_interval_ms: int | None | Unset
        if isinstance(self.poll_interval_ms, Unset):
            poll_interval_ms = UNSET
        else:
            poll_interval_ms = self.poll_interval_ms

        trigger_name: None | str | Unset
        if isinstance(self.trigger_name, Unset):
            trigger_name = UNSET
        else:
            trigger_name = self.trigger_name

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "created_at": created_at,
                "enabled": enabled,
                "id": id,
                "schedule_type": schedule_type,
                "workflow_name": workflow_name,
            }
        )
        if cron_expression is not UNSET:
            field_dict["cron_expression"] = cron_expression
        if last_poll_at is not UNSET:
            field_dict["last_poll_at"] = last_poll_at
        if last_poll_error is not UNSET:
            field_dict["last_poll_error"] = last_poll_error
        if last_run_at is not UNSET:
            field_dict["last_run_at"] = last_run_at
        if next_run_at is not UNSET:
            field_dict["next_run_at"] = next_run_at
        if paused is not UNSET:
            field_dict["paused"] = paused
        if paused_at is not UNSET:
            field_dict["paused_at"] = paused_at
        if poll_interval_ms is not UNSET:
            field_dict["poll_interval_ms"] = poll_interval_ms
        if trigger_name is not UNSET:
            field_dict["trigger_name"] = trigger_name

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        created_at = d.pop("created_at")

        enabled = d.pop("enabled")

        id = d.pop("id")

        schedule_type = d.pop("schedule_type")

        workflow_name = d.pop("workflow_name")

        def _parse_cron_expression(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        cron_expression = _parse_cron_expression(d.pop("cron_expression", UNSET))

        def _parse_last_poll_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_poll_at = _parse_last_poll_at(d.pop("last_poll_at", UNSET))

        def _parse_last_poll_error(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_poll_error = _parse_last_poll_error(d.pop("last_poll_error", UNSET))

        def _parse_last_run_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_run_at = _parse_last_run_at(d.pop("last_run_at", UNSET))

        def _parse_next_run_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        next_run_at = _parse_next_run_at(d.pop("next_run_at", UNSET))

        paused = d.pop("paused", UNSET)

        def _parse_paused_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        paused_at = _parse_paused_at(d.pop("paused_at", UNSET))

        def _parse_poll_interval_ms(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        poll_interval_ms = _parse_poll_interval_ms(d.pop("poll_interval_ms", UNSET))

        def _parse_trigger_name(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        trigger_name = _parse_trigger_name(d.pop("trigger_name", UNSET))

        tenant_list_response_trigger_schedule_summary_items_item = cls(
            created_at=created_at,
            enabled=enabled,
            id=id,
            schedule_type=schedule_type,
            workflow_name=workflow_name,
            cron_expression=cron_expression,
            last_poll_at=last_poll_at,
            last_poll_error=last_poll_error,
            last_run_at=last_run_at,
            next_run_at=next_run_at,
            paused=paused,
            paused_at=paused_at,
            poll_interval_ms=poll_interval_ms,
            trigger_name=trigger_name,
        )

        tenant_list_response_trigger_schedule_summary_items_item.additional_properties = d
        return tenant_list_response_trigger_schedule_summary_items_item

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
