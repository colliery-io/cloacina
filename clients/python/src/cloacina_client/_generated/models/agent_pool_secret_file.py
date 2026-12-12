from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define

from ..types import UNSET, Unset

T = TypeVar("T", bound="AgentPoolSecretFile")


@_attrs_define
class AgentPoolSecretFile:
    """One Kubernetes Secret that the pods of a pool mount as files: one file
    per key of the Secret.

        Attributes:
            secret (str): Name of the Secret in the tenant namespace.
            mount_path (None | str | Unset): Folder of the files, below `/var/run/cloacina/secrets`. Absent:
                `/var/run/cloacina/secrets/<secret>`.
    """

    secret: str
    mount_path: None | str | Unset = UNSET

    def to_dict(self) -> dict[str, Any]:
        secret = self.secret

        mount_path: None | str | Unset
        if isinstance(self.mount_path, Unset):
            mount_path = UNSET
        else:
            mount_path = self.mount_path

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "secret": secret,
            }
        )
        if mount_path is not UNSET:
            field_dict["mount_path"] = mount_path

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        secret = d.pop("secret")

        def _parse_mount_path(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        mount_path = _parse_mount_path(d.pop("mount_path", UNSET))

        agent_pool_secret_file = cls(
            secret=secret,
            mount_path=mount_path,
        )

        return agent_pool_secret_file
