from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.compiler_tenant_queue import CompilerTenantQueue


T = TypeVar("T", bound="CompilerStatus")


@_attrs_define
class CompilerStatus:
    """State of the builds, from the build queue in the database. The compiler
    reports the same rows on its own `/v1/status`. The server reads the rows
    directly, so it makes no HTTP call to the compiler.

        Attributes:
            building (int): Packages currently building, of all tenants.
            pending (int): Packages that wait for a compiler, of all tenants.
            status (str): A summary of the queue. `"building"`: a build runs now.
                `"backlogged"`: packages wait, but none builds, so the compiler can be
                down. `"idle"`: nothing waits; the queue alone cannot show if the
                compiler is alive.
            last_failure_at (None | str | Unset): RFC 3339 timestamp of the most recent failed build, if any.
            last_success_at (None | str | Unset): RFC 3339 timestamp of the most recent successful build, if any.
            seconds_since_heartbeat (int | None | Unset): Seconds since the compiler last claimed a build (its heartbeat in
                the
                database). It has a meaning only while a build runs.
            tenants (list[CompilerTenantQueue] | Unset): The tenants with a package that waits or builds, with the counts of
                each (CLOACINA-T-1612). `public` is the tenant of the default schema.
                A compiler builds the packages of one tenant, so a tenant that stays
                here with `pending` has no compiler. Empty when nothing waits or
                builds, and from an older server.
    """

    building: int
    pending: int
    status: str
    last_failure_at: None | str | Unset = UNSET
    last_success_at: None | str | Unset = UNSET
    seconds_since_heartbeat: int | None | Unset = UNSET
    tenants: list[CompilerTenantQueue] | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        building = self.building

        pending = self.pending

        status = self.status

        last_failure_at: None | str | Unset
        if isinstance(self.last_failure_at, Unset):
            last_failure_at = UNSET
        else:
            last_failure_at = self.last_failure_at

        last_success_at: None | str | Unset
        if isinstance(self.last_success_at, Unset):
            last_success_at = UNSET
        else:
            last_success_at = self.last_success_at

        seconds_since_heartbeat: int | None | Unset
        if isinstance(self.seconds_since_heartbeat, Unset):
            seconds_since_heartbeat = UNSET
        else:
            seconds_since_heartbeat = self.seconds_since_heartbeat

        tenants: list[dict[str, Any]] | Unset = UNSET
        if not isinstance(self.tenants, Unset):
            tenants = []
            for tenants_item_data in self.tenants:
                tenants_item = tenants_item_data.to_dict()
                tenants.append(tenants_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "building": building,
                "pending": pending,
                "status": status,
            }
        )
        if last_failure_at is not UNSET:
            field_dict["last_failure_at"] = last_failure_at
        if last_success_at is not UNSET:
            field_dict["last_success_at"] = last_success_at
        if seconds_since_heartbeat is not UNSET:
            field_dict["seconds_since_heartbeat"] = seconds_since_heartbeat
        if tenants is not UNSET:
            field_dict["tenants"] = tenants

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.compiler_tenant_queue import CompilerTenantQueue

        d = dict(src_dict)
        building = d.pop("building")

        pending = d.pop("pending")

        status = d.pop("status")

        def _parse_last_failure_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_failure_at = _parse_last_failure_at(d.pop("last_failure_at", UNSET))

        def _parse_last_success_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_success_at = _parse_last_success_at(d.pop("last_success_at", UNSET))

        def _parse_seconds_since_heartbeat(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        seconds_since_heartbeat = _parse_seconds_since_heartbeat(
            d.pop("seconds_since_heartbeat", UNSET)
        )

        _tenants = d.pop("tenants", UNSET)
        tenants: list[CompilerTenantQueue] | Unset = UNSET
        if _tenants is not UNSET:
            tenants = []
            for tenants_item_data in _tenants:
                tenants_item = CompilerTenantQueue.from_dict(tenants_item_data)

                tenants.append(tenants_item)

        compiler_status = cls(
            building=building,
            pending=pending,
            status=status,
            last_failure_at=last_failure_at,
            last_success_at=last_success_at,
            seconds_since_heartbeat=seconds_since_heartbeat,
            tenants=tenants,
        )

        compiler_status.additional_properties = d
        return compiler_status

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
