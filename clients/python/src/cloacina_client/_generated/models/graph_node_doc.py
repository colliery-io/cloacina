from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..models.graph_node_kind import GraphNodeKind
from ..types import UNSET, Unset

T = TypeVar("T", bound="GraphNodeDoc")


@_attrs_define
class GraphNodeDoc:
    """The doc of one reactor or accumulator, split as a task doc is: `what`
    and `why`, each in markdown.

        Attributes:
            kind (GraphNodeKind): The kind of a documented graph node.
            name (str): The name of the reactor or accumulator.
            doc_what (None | str | Unset): The "what": a summary of the node. `None` when the doc has none.
            doc_why (None | str | Unset): The "why": the reason for the node. `None` when the doc has none.
    """

    kind: GraphNodeKind
    name: str
    doc_what: None | str | Unset = UNSET
    doc_why: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        kind = self.kind.value

        name = self.name

        doc_what: None | str | Unset
        if isinstance(self.doc_what, Unset):
            doc_what = UNSET
        else:
            doc_what = self.doc_what

        doc_why: None | str | Unset
        if isinstance(self.doc_why, Unset):
            doc_why = UNSET
        else:
            doc_why = self.doc_why

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "kind": kind,
                "name": name,
            }
        )
        if doc_what is not UNSET:
            field_dict["doc_what"] = doc_what
        if doc_why is not UNSET:
            field_dict["doc_why"] = doc_why

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        kind = GraphNodeKind(d.pop("kind"))

        name = d.pop("name")

        def _parse_doc_what(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        doc_what = _parse_doc_what(d.pop("doc_what", UNSET))

        def _parse_doc_why(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        doc_why = _parse_doc_why(d.pop("doc_why", UNSET))

        graph_node_doc = cls(
            kind=kind,
            name=name,
            doc_what=doc_what,
            doc_why=doc_why,
        )

        graph_node_doc.additional_properties = d
        return graph_node_doc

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
