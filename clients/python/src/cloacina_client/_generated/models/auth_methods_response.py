from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..models.login_method import LoginMethod
from ..types import UNSET, Unset

T = TypeVar("T", bound="AuthMethodsResponse")


@_attrs_define
class AuthMethodsResponse:
    """The answer of `GET /v1/auth/methods`.

    Attributes:
        methods (list[LoginMethod]): The sign-in methods that the connect page shows, in the order of
            the tabs. `sso` is not in the list when the server has no OIDC
            sign-in.
        default (LoginMethod | None | Unset):
    """

    methods: list[LoginMethod]
    default: LoginMethod | None | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        methods = []
        for methods_item_data in self.methods:
            methods_item = methods_item_data.value
            methods.append(methods_item)

        default: None | str | Unset
        if isinstance(self.default, Unset):
            default = UNSET
        elif isinstance(self.default, LoginMethod):
            default = self.default.value
        else:
            default = self.default

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "methods": methods,
            }
        )
        if default is not UNSET:
            field_dict["default"] = default

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        methods = []
        _methods = d.pop("methods")
        for methods_item_data in _methods:
            methods_item = LoginMethod(methods_item_data)

            methods.append(methods_item)

        def _parse_default(data: object) -> LoginMethod | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, str):
                    raise TypeError()
                default_type_0 = LoginMethod(data)

                return default_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(LoginMethod | None | Unset, data)

        default = _parse_default(d.pop("default", UNSET))

        auth_methods_response = cls(
            methods=methods,
            default=default,
        )

        auth_methods_response.additional_properties = d
        return auth_methods_response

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
