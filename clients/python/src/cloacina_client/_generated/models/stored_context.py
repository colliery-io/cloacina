from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="StoredContext")


@_attrs_define
class StoredContext:
    """One stored context.

    Attributes:
        redacted (list[str]): The JSON pointer (RFC 6901) of each value that the server replaced
            with a `$redacted` marker.
        size_bytes (int): The size of the stored context in bytes.
        truncated (bool): `true` when the answer does not give the values: the context is
            larger than `max_context_bytes`, or the answer reached
            `max_total_bytes`.
        value (Any | Unset): The values of the context, a JSON object. The server puts
            `{"$redacted": "<reason>"}` in place of each value that it does not
            give. `null` when `truncated` is `true`.
    """

    redacted: list[str]
    size_bytes: int
    truncated: bool
    value: Any | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        redacted = self.redacted

        size_bytes = self.size_bytes

        truncated = self.truncated

        value = self.value

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "redacted": redacted,
                "size_bytes": size_bytes,
                "truncated": truncated,
            }
        )
        if value is not UNSET:
            field_dict["value"] = value

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        redacted = cast(list[str], d.pop("redacted"))

        size_bytes = d.pop("size_bytes")

        truncated = d.pop("truncated")

        value = d.pop("value", UNSET)

        stored_context = cls(
            redacted=redacted,
            size_bytes=size_bytes,
            truncated=truncated,
            value=value,
        )

        stored_context.additional_properties = d
        return stored_context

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
