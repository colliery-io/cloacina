from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.task_attempt_error_detail import TaskAttemptErrorDetail
    from ..models.task_wait_reason import TaskWaitReason


T = TypeVar("T", bound="TaskExecutionDetail")


@_attrs_define
class TaskExecutionDetail:
    """One per-task row of an execution.

    Attributes:
        attempt (int): The number of the attempt that the row holds now, from 1.
        created_at (str): Creation time of the row (RFC 3339). Always present. It is a
            fallback "start" when `started_at` is null, because some runner
            configurations do not set it.
        id (str): Task execution UUID.
        max_attempts (int): The largest number of attempts that the task gets.
        status (str): The task's status: `NotStarted`, `Ready`, `Running`, `Completed`,
            `Failed`, `Skipped` or `Cancelled` in this release. `Cancelled`: a
            person cancelled the execution before the task ended. The set is
            open: a newer server can send another value, and a client shows it as
            it is.
        task_name (str): Task identifier within the workflow.
        updated_at (str): Time of the last update of the row (RFC 3339). Always present. It is a
            fallback "end".
        attempt_errors (list[TaskAttemptErrorDetail] | Unset): The error of each failed attempt, oldest first; empty
            when no attempt
            failed. The last entry of a failed task is the
            error in `last_error` and `error_details`.
        completed_at (None | str | Unset): RFC 3339 timestamp; `null` while the task runs.
        context_size_bytes (int | None | Unset): Serialized size in bytes of the context the task returned; `null`
            when the task has saved no context.
        error_details (None | str | Unset): Details of the task's end, when present: the traceback of a failed
            Python task, the reason of a skipped or abandoned task.
        last_error (None | str | Unset): The error message of the last failed attempt, when present.
        log_url (None | str | Unset): URL of this attempt's logs in the operator's log stack, when the
            server has a log URL template (`--task-log-url-template`).
        started_at (None | str | Unset): RFC 3339 timestamp; `null` until the task starts.
        sub_status (None | str | Unset): `sub_status` qualifier (e.g. deferral), when present.
        wait_reason (None | TaskWaitReason | Unset):
    """

    attempt: int
    created_at: str
    id: str
    max_attempts: int
    status: str
    task_name: str
    updated_at: str
    attempt_errors: list[TaskAttemptErrorDetail] | Unset = UNSET
    completed_at: None | str | Unset = UNSET
    context_size_bytes: int | None | Unset = UNSET
    error_details: None | str | Unset = UNSET
    last_error: None | str | Unset = UNSET
    log_url: None | str | Unset = UNSET
    started_at: None | str | Unset = UNSET
    sub_status: None | str | Unset = UNSET
    wait_reason: None | TaskWaitReason | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.task_wait_reason import TaskWaitReason

        attempt = self.attempt

        created_at = self.created_at

        id = self.id

        max_attempts = self.max_attempts

        status = self.status

        task_name = self.task_name

        updated_at = self.updated_at

        attempt_errors: list[dict[str, Any]] | Unset = UNSET
        if not isinstance(self.attempt_errors, Unset):
            attempt_errors = []
            for attempt_errors_item_data in self.attempt_errors:
                attempt_errors_item = attempt_errors_item_data.to_dict()
                attempt_errors.append(attempt_errors_item)

        completed_at: None | str | Unset
        if isinstance(self.completed_at, Unset):
            completed_at = UNSET
        else:
            completed_at = self.completed_at

        context_size_bytes: int | None | Unset
        if isinstance(self.context_size_bytes, Unset):
            context_size_bytes = UNSET
        else:
            context_size_bytes = self.context_size_bytes

        error_details: None | str | Unset
        if isinstance(self.error_details, Unset):
            error_details = UNSET
        else:
            error_details = self.error_details

        last_error: None | str | Unset
        if isinstance(self.last_error, Unset):
            last_error = UNSET
        else:
            last_error = self.last_error

        log_url: None | str | Unset
        if isinstance(self.log_url, Unset):
            log_url = UNSET
        else:
            log_url = self.log_url

        started_at: None | str | Unset
        if isinstance(self.started_at, Unset):
            started_at = UNSET
        else:
            started_at = self.started_at

        sub_status: None | str | Unset
        if isinstance(self.sub_status, Unset):
            sub_status = UNSET
        else:
            sub_status = self.sub_status

        wait_reason: dict[str, Any] | None | Unset
        if isinstance(self.wait_reason, Unset):
            wait_reason = UNSET
        elif isinstance(self.wait_reason, TaskWaitReason):
            wait_reason = self.wait_reason.to_dict()
        else:
            wait_reason = self.wait_reason

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "attempt": attempt,
                "created_at": created_at,
                "id": id,
                "max_attempts": max_attempts,
                "status": status,
                "task_name": task_name,
                "updated_at": updated_at,
            }
        )
        if attempt_errors is not UNSET:
            field_dict["attempt_errors"] = attempt_errors
        if completed_at is not UNSET:
            field_dict["completed_at"] = completed_at
        if context_size_bytes is not UNSET:
            field_dict["context_size_bytes"] = context_size_bytes
        if error_details is not UNSET:
            field_dict["error_details"] = error_details
        if last_error is not UNSET:
            field_dict["last_error"] = last_error
        if log_url is not UNSET:
            field_dict["log_url"] = log_url
        if started_at is not UNSET:
            field_dict["started_at"] = started_at
        if sub_status is not UNSET:
            field_dict["sub_status"] = sub_status
        if wait_reason is not UNSET:
            field_dict["wait_reason"] = wait_reason

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.task_attempt_error_detail import TaskAttemptErrorDetail
        from ..models.task_wait_reason import TaskWaitReason

        d = dict(src_dict)
        attempt = d.pop("attempt")

        created_at = d.pop("created_at")

        id = d.pop("id")

        max_attempts = d.pop("max_attempts")

        status = d.pop("status")

        task_name = d.pop("task_name")

        updated_at = d.pop("updated_at")

        _attempt_errors = d.pop("attempt_errors", UNSET)
        attempt_errors: list[TaskAttemptErrorDetail] | Unset = UNSET
        if _attempt_errors is not UNSET:
            attempt_errors = []
            for attempt_errors_item_data in _attempt_errors:
                attempt_errors_item = TaskAttemptErrorDetail.from_dict(
                    attempt_errors_item_data
                )

                attempt_errors.append(attempt_errors_item)

        def _parse_completed_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        completed_at = _parse_completed_at(d.pop("completed_at", UNSET))

        def _parse_context_size_bytes(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        context_size_bytes = _parse_context_size_bytes(
            d.pop("context_size_bytes", UNSET)
        )

        def _parse_error_details(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        error_details = _parse_error_details(d.pop("error_details", UNSET))

        def _parse_last_error(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_error = _parse_last_error(d.pop("last_error", UNSET))

        def _parse_log_url(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        log_url = _parse_log_url(d.pop("log_url", UNSET))

        def _parse_started_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        started_at = _parse_started_at(d.pop("started_at", UNSET))

        def _parse_sub_status(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        sub_status = _parse_sub_status(d.pop("sub_status", UNSET))

        def _parse_wait_reason(data: object) -> None | TaskWaitReason | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                wait_reason_type_0 = TaskWaitReason.from_dict(data)

                return wait_reason_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(None | TaskWaitReason | Unset, data)

        wait_reason = _parse_wait_reason(d.pop("wait_reason", UNSET))

        task_execution_detail = cls(
            attempt=attempt,
            created_at=created_at,
            id=id,
            max_attempts=max_attempts,
            status=status,
            task_name=task_name,
            updated_at=updated_at,
            attempt_errors=attempt_errors,
            completed_at=completed_at,
            context_size_bytes=context_size_bytes,
            error_details=error_details,
            last_error=last_error,
            log_url=log_url,
            started_at=started_at,
            sub_status=sub_status,
            wait_reason=wait_reason,
        )

        task_execution_detail.additional_properties = d
        return task_execution_detail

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
