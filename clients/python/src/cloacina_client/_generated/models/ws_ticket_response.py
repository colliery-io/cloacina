from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar

from attrs import define as _attrs_define
from attrs import field as _attrs_field

T = TypeVar("T", bound="WsTicketResponse")


@_attrs_define
class WsTicketResponse:
    """`POST /auth/ws-ticket` response: a single-use, short-lived ticket for the
    auth of a WebSocket upgrade. It keeps long-lived API keys out of URLs.

        Attributes:
            expires_in_seconds (int): How many seconds the ticket stays valid. The server gives 60.
            ticket (str): The single-use ticket. Give it as the `token` query parameter of the
                WebSocket upgrade.
    """

    expires_in_seconds: int
    ticket: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        expires_in_seconds = self.expires_in_seconds

        ticket = self.ticket

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "expires_in_seconds": expires_in_seconds,
                "ticket": ticket,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        expires_in_seconds = d.pop("expires_in_seconds")

        ticket = d.pop("ticket")

        ws_ticket_response = cls(
            expires_in_seconds=expires_in_seconds,
            ticket=ticket,
        )

        ws_ticket_response.additional_properties = d
        return ws_ticket_response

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
