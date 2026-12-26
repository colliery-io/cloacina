from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="ListResponseAccountInfoItemsItem")


@_attrs_define
class ListResponseAccountInfoItemsItem:
    """The public view of a local account (never the password hash).

    Attributes:
        id (str): The id of the account, a UUID.
        role (str): The role of the account in the tenant.
        status (str): The status of the account. A new account is `active`.
        username (str): The username of the account.
    """

    id: str
    role: str
    status: str
    username: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        id = self.id

        role = self.role

        status = self.status

        username = self.username

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "role": role,
                "status": status,
                "username": username,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        id = d.pop("id")

        role = d.pop("role")

        status = d.pop("status")

        username = d.pop("username")

        list_response_account_info_items_item = cls(
            id=id,
            role=role,
            status=status,
            username=username,
        )

        list_response_account_info_items_item.additional_properties = d
        return list_response_account_info_items_item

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
