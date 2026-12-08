from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define

from ..types import UNSET, Unset

T = TypeVar("T", bound="UpdateTenantSettingsRequest")


@_attrs_define
class UpdateTenantSettingsRequest:
    """Request body for `PATCH /tenants/{tenant_id}/settings`. A field that the
    request does not give keeps its value.

        Attributes:
            refuse_dirty_packages (bool | None | Unset): Refuse at upload a package whose `[metadata] source` has
                `dirty = true`.
    """

    refuse_dirty_packages: bool | None | Unset = UNSET

    def to_dict(self) -> dict[str, Any]:
        refuse_dirty_packages: bool | None | Unset
        if isinstance(self.refuse_dirty_packages, Unset):
            refuse_dirty_packages = UNSET
        else:
            refuse_dirty_packages = self.refuse_dirty_packages

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if refuse_dirty_packages is not UNSET:
            field_dict["refuse_dirty_packages"] = refuse_dirty_packages

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)

        def _parse_refuse_dirty_packages(data: object) -> bool | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(bool | None | Unset, data)

        refuse_dirty_packages = _parse_refuse_dirty_packages(
            d.pop("refuse_dirty_packages", UNSET)
        )

        update_tenant_settings_request = cls(
            refuse_dirty_packages=refuse_dirty_packages,
        )

        return update_tenant_settings_request
