from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.tenant_declaration_info import TenantDeclarationInfo


T = TypeVar("T", bound="TenantsFileStatus")


@_attrs_define
class TenantsFileStatus:
    """The state of the tenants file, and what it declares.

    Attributes:
        configured (bool): True when this server runs with `--tenants-file`.
        outcome (str): `applied`: the server applied the last file with no error.
            `refused`: the last file is not valid, and the last good file stays
            in force. `failed`: the server applied the last file, but some
            tenants failed; the server tries them again at the next read.
            `none`: the server read no file.
        applied_at (None | str | Unset): When the server applied that file (RFC 3339).
        applied_digest (None | str | Unset): The digest of the last applied file. Absent: the server applied no
            file.
        declarations (list[TenantDeclarationInfo] | Unset): Each tenant and pool that a file declares or declared.
        errors (list[str] | Unset): The errors of a refused file, or the tenants that failed to apply.
        errors_digest (None | str | Unset): The digest of the file of `errors`.
        last_read_digest (None | str | Unset): The SHA-256 digest (hex) of the file at the last read of the server
            that answers.
        path (None | str | Unset): The path of the file on the server that answers. Absent when the
            server has no tenants file.
        poll_seconds (int | None | Unset): Seconds between two reads of the file.
    """

    configured: bool
    outcome: str
    applied_at: None | str | Unset = UNSET
    applied_digest: None | str | Unset = UNSET
    declarations: list[TenantDeclarationInfo] | Unset = UNSET
    errors: list[str] | Unset = UNSET
    errors_digest: None | str | Unset = UNSET
    last_read_digest: None | str | Unset = UNSET
    path: None | str | Unset = UNSET
    poll_seconds: int | None | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        configured = self.configured

        outcome = self.outcome

        applied_at: None | str | Unset
        if isinstance(self.applied_at, Unset):
            applied_at = UNSET
        else:
            applied_at = self.applied_at

        applied_digest: None | str | Unset
        if isinstance(self.applied_digest, Unset):
            applied_digest = UNSET
        else:
            applied_digest = self.applied_digest

        declarations: list[dict[str, Any]] | Unset = UNSET
        if not isinstance(self.declarations, Unset):
            declarations = []
            for declarations_item_data in self.declarations:
                declarations_item = declarations_item_data.to_dict()
                declarations.append(declarations_item)

        errors: list[str] | Unset = UNSET
        if not isinstance(self.errors, Unset):
            errors = self.errors

        errors_digest: None | str | Unset
        if isinstance(self.errors_digest, Unset):
            errors_digest = UNSET
        else:
            errors_digest = self.errors_digest

        last_read_digest: None | str | Unset
        if isinstance(self.last_read_digest, Unset):
            last_read_digest = UNSET
        else:
            last_read_digest = self.last_read_digest

        path: None | str | Unset
        if isinstance(self.path, Unset):
            path = UNSET
        else:
            path = self.path

        poll_seconds: int | None | Unset
        if isinstance(self.poll_seconds, Unset):
            poll_seconds = UNSET
        else:
            poll_seconds = self.poll_seconds

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "configured": configured,
                "outcome": outcome,
            }
        )
        if applied_at is not UNSET:
            field_dict["applied_at"] = applied_at
        if applied_digest is not UNSET:
            field_dict["applied_digest"] = applied_digest
        if declarations is not UNSET:
            field_dict["declarations"] = declarations
        if errors is not UNSET:
            field_dict["errors"] = errors
        if errors_digest is not UNSET:
            field_dict["errors_digest"] = errors_digest
        if last_read_digest is not UNSET:
            field_dict["last_read_digest"] = last_read_digest
        if path is not UNSET:
            field_dict["path"] = path
        if poll_seconds is not UNSET:
            field_dict["poll_seconds"] = poll_seconds

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.tenant_declaration_info import TenantDeclarationInfo

        d = dict(src_dict)
        configured = d.pop("configured")

        outcome = d.pop("outcome")

        def _parse_applied_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        applied_at = _parse_applied_at(d.pop("applied_at", UNSET))

        def _parse_applied_digest(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        applied_digest = _parse_applied_digest(d.pop("applied_digest", UNSET))

        _declarations = d.pop("declarations", UNSET)
        declarations: list[TenantDeclarationInfo] | Unset = UNSET
        if _declarations is not UNSET:
            declarations = []
            for declarations_item_data in _declarations:
                declarations_item = TenantDeclarationInfo.from_dict(
                    declarations_item_data
                )

                declarations.append(declarations_item)

        errors = cast(list[str], d.pop("errors", UNSET))

        def _parse_errors_digest(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        errors_digest = _parse_errors_digest(d.pop("errors_digest", UNSET))

        def _parse_last_read_digest(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_read_digest = _parse_last_read_digest(d.pop("last_read_digest", UNSET))

        def _parse_path(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        path = _parse_path(d.pop("path", UNSET))

        def _parse_poll_seconds(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        poll_seconds = _parse_poll_seconds(d.pop("poll_seconds", UNSET))

        tenants_file_status = cls(
            configured=configured,
            outcome=outcome,
            applied_at=applied_at,
            applied_digest=applied_digest,
            declarations=declarations,
            errors=errors,
            errors_digest=errors_digest,
            last_read_digest=last_read_digest,
            path=path,
            poll_seconds=poll_seconds,
        )

        tenants_file_status.additional_properties = d
        return tenants_file_status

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
