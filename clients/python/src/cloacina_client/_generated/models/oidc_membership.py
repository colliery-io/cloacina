from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="OidcMembership")


@_attrs_define
class OidcMembership:
    """One tenant membership of an OIDC login: a key for one tenant that the
    identity maps to. The callback and `/v1/auth/memberships` answer a list
    of them.

        Attributes:
            key (str): The plaintext key. The server shows it only this once.
            role (str): The role of the key.
            tenant (str): The tenant of the key.
    """

    key: str
    role: str
    tenant: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        key = self.key

        role = self.role

        tenant = self.tenant

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "key": key,
                "role": role,
                "tenant": tenant,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        key = d.pop("key")

        role = d.pop("role")

        tenant = d.pop("tenant")

        oidc_membership = cls(
            key=key,
            role=role,
            tenant=tenant,
        )

        oidc_membership.additional_properties = d
        return oidc_membership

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
