from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="ListResponseSecretMetadataResponseItemsItem")


@_attrs_define
class ListResponseSecretMetadataResponseItemsItem:
    """Metadata view of a secret: the ONLY shape that a read returns. It carries
    names and timestamps, and **never** a plaintext or ciphertext value.

        Attributes:
            created_at (str): RFC 3339 timestamp.
            field_names (list[str]): The declared field names (no values).
            id (str): Secret UUID.
            name (str): The name of the secret.
            updated_at (str): RFC 3339 timestamp.
            k8s_secret (None | str | Unset): `kubernetes` only: the name of the Kubernetes Secret in the tenant
                namespace.
            kind (str | Unset): Where the value is (CLOACINA-T-1518). `stored`: the tenant secret
                store, which this API writes. `kubernetes`: a workflow secret of the
                tenants file, a Kubernetes Secret that the agent reads from its
                mount. An answer of an older server has no field: `stored`.
            packages (list[str] | None | Unset): `kubernetes` only: the packages whose tasks get the secret.
    """

    created_at: str
    field_names: list[str]
    id: str
    name: str
    updated_at: str
    k8s_secret: None | str | Unset = UNSET
    kind: str | Unset = UNSET
    packages: list[str] | None | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        created_at = self.created_at

        field_names = self.field_names

        id = self.id

        name = self.name

        updated_at = self.updated_at

        k8s_secret: None | str | Unset
        if isinstance(self.k8s_secret, Unset):
            k8s_secret = UNSET
        else:
            k8s_secret = self.k8s_secret

        kind = self.kind

        packages: list[str] | None | Unset
        if isinstance(self.packages, Unset):
            packages = UNSET
        elif isinstance(self.packages, list):
            packages = self.packages

        else:
            packages = self.packages

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "created_at": created_at,
                "field_names": field_names,
                "id": id,
                "name": name,
                "updated_at": updated_at,
            }
        )
        if k8s_secret is not UNSET:
            field_dict["k8s_secret"] = k8s_secret
        if kind is not UNSET:
            field_dict["kind"] = kind
        if packages is not UNSET:
            field_dict["packages"] = packages

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        created_at = d.pop("created_at")

        field_names = cast(list[str], d.pop("field_names"))

        id = d.pop("id")

        name = d.pop("name")

        updated_at = d.pop("updated_at")

        def _parse_k8s_secret(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        k8s_secret = _parse_k8s_secret(d.pop("k8s_secret", UNSET))

        kind = d.pop("kind", UNSET)

        def _parse_packages(data: object) -> list[str] | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, list):
                    raise TypeError()
                packages_type_0 = cast(list[str], data)

                return packages_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(list[str] | None | Unset, data)

        packages = _parse_packages(d.pop("packages", UNSET))

        list_response_secret_metadata_response_items_item = cls(
            created_at=created_at,
            field_names=field_names,
            id=id,
            name=name,
            updated_at=updated_at,
            k8s_secret=k8s_secret,
            kind=kind,
            packages=packages,
        )

        list_response_secret_metadata_response_items_item.additional_properties = d
        return list_response_secret_metadata_response_items_item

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
