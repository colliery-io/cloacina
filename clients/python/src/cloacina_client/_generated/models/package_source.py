from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="PackageSource")


@_attrs_define
class PackageSource:
    """Where a package version came from: `[metadata] source` of its
    `package.toml` (CLOACINA-T-1372). `cloacinactl package pack` writes it
    when it packs in a git checkout. Each field is optional.

        Attributes:
            commit (None | str | Unset): The commit that `cloacinactl package pack` packed the package from.
            dirty (bool | None | Unset): `true` when the working tree had changes with no commit.
            path (None | str | Unset): The package folder from the repository root; `.` is the root.
            repository (None | str | Unset): The remote URL of the repository, with no credentials.
    """

    commit: None | str | Unset = UNSET
    dirty: bool | None | Unset = UNSET
    path: None | str | Unset = UNSET
    repository: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        commit: None | str | Unset
        if isinstance(self.commit, Unset):
            commit = UNSET
        else:
            commit = self.commit

        dirty: bool | None | Unset
        if isinstance(self.dirty, Unset):
            dirty = UNSET
        else:
            dirty = self.dirty

        path: None | str | Unset
        if isinstance(self.path, Unset):
            path = UNSET
        else:
            path = self.path

        repository: None | str | Unset
        if isinstance(self.repository, Unset):
            repository = UNSET
        else:
            repository = self.repository

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if commit is not UNSET:
            field_dict["commit"] = commit
        if dirty is not UNSET:
            field_dict["dirty"] = dirty
        if path is not UNSET:
            field_dict["path"] = path
        if repository is not UNSET:
            field_dict["repository"] = repository

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)

        def _parse_commit(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        commit = _parse_commit(d.pop("commit", UNSET))

        def _parse_dirty(data: object) -> bool | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(bool | None | Unset, data)

        dirty = _parse_dirty(d.pop("dirty", UNSET))

        def _parse_path(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        path = _parse_path(d.pop("path", UNSET))

        def _parse_repository(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        repository = _parse_repository(d.pop("repository", UNSET))

        package_source = cls(
            commit=commit,
            dirty=dirty,
            path=path,
            repository=repository,
        )

        package_source.additional_properties = d
        return package_source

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
