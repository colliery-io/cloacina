from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="ListResponseReactorStatusItemsItem")


@_attrs_define
class ListResponseReactorStatusItemsItem:
    """One row in `GET /v1/health/reactors`. This view starts from the reactor.
    A reactor stands alone: a graph binds to a reactor, not the reverse. Thus a
    reactor with no bound graph shows here, but not in `GET /v1/health/graphs`.

        Attributes:
            accumulators (list[str]): Accumulators this reactor consumes (its inputs).
            health (Any): Reactor health snapshot; `{"state": "running" | "stopped"}` when no
                detailed health is available. Free-form JSON, like `GraphStatus`.

                For a reactor on an agent, the server also gives four more states.
                `unassigned`: the reactor has no owner. `starting`: the owner has not
                reported yet. `failed`: the owner cannot run it. `stale`: the last
                report is older than 90 seconds. With `failed`, `error` has the
                reason, `failures` the number of failures in a row and `next_try_at`
                the time of the next try.
            name (str): The name of the reactor.
            paused (bool): Pause state of the reactor.
            bound_graphs (list[str] | Unset): Graphs bound to this reactor; empty when the reactor has no graph yet.
            epoch (int | None | Unset): The epoch of the reactor: it rises by one each time the server gives
                the reactor to an agent. `null` when the reactor runs in the server
                process.
            fires (int | Unset): Total fires since load (the live fire counter of the reactor).
            input_strategy (None | str | Unset): Input strategy: `"latest"` | `"sequential"`.
            last_fired_at (None | str | Unset): RFC 3339 timestamp of the last fire; `null` if it has not fired yet.
            owner_agent_id (None | str | Unset): The agent that runs the reactor now: its owner. `null` when the
                reactor has no owner (its health is then `unassigned`), and when the
                reactor runs in the server process.
            reaction_mode (None | str | Unset): Firing criteria: `"when_any"` | `"when_all"`.
            reported_at (None | str | Unset): RFC 3339 time at which the server stored the last report of the
                owner. `null` when the owner has sent none, and when the reactor runs
                in the server process. A report older than 90 seconds is stale: the
                health is then `{"state": "stale", "reported_at", "last"}`, where
                `last` is the health of that report.
    """

    accumulators: list[str]
    health: Any
    name: str
    paused: bool
    bound_graphs: list[str] | Unset = UNSET
    epoch: int | None | Unset = UNSET
    fires: int | Unset = UNSET
    input_strategy: None | str | Unset = UNSET
    last_fired_at: None | str | Unset = UNSET
    owner_agent_id: None | str | Unset = UNSET
    reaction_mode: None | str | Unset = UNSET
    reported_at: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        accumulators = self.accumulators

        health = self.health

        name = self.name

        paused = self.paused

        bound_graphs: list[str] | Unset = UNSET
        if not isinstance(self.bound_graphs, Unset):
            bound_graphs = self.bound_graphs

        epoch: int | None | Unset
        if isinstance(self.epoch, Unset):
            epoch = UNSET
        else:
            epoch = self.epoch

        fires = self.fires

        input_strategy: None | str | Unset
        if isinstance(self.input_strategy, Unset):
            input_strategy = UNSET
        else:
            input_strategy = self.input_strategy

        last_fired_at: None | str | Unset
        if isinstance(self.last_fired_at, Unset):
            last_fired_at = UNSET
        else:
            last_fired_at = self.last_fired_at

        owner_agent_id: None | str | Unset
        if isinstance(self.owner_agent_id, Unset):
            owner_agent_id = UNSET
        else:
            owner_agent_id = self.owner_agent_id

        reaction_mode: None | str | Unset
        if isinstance(self.reaction_mode, Unset):
            reaction_mode = UNSET
        else:
            reaction_mode = self.reaction_mode

        reported_at: None | str | Unset
        if isinstance(self.reported_at, Unset):
            reported_at = UNSET
        else:
            reported_at = self.reported_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "accumulators": accumulators,
                "health": health,
                "name": name,
                "paused": paused,
            }
        )
        if bound_graphs is not UNSET:
            field_dict["bound_graphs"] = bound_graphs
        if epoch is not UNSET:
            field_dict["epoch"] = epoch
        if fires is not UNSET:
            field_dict["fires"] = fires
        if input_strategy is not UNSET:
            field_dict["input_strategy"] = input_strategy
        if last_fired_at is not UNSET:
            field_dict["last_fired_at"] = last_fired_at
        if owner_agent_id is not UNSET:
            field_dict["owner_agent_id"] = owner_agent_id
        if reaction_mode is not UNSET:
            field_dict["reaction_mode"] = reaction_mode
        if reported_at is not UNSET:
            field_dict["reported_at"] = reported_at

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        d = dict(src_dict)
        accumulators = cast(list[str], d.pop("accumulators"))

        health = d.pop("health")

        name = d.pop("name")

        paused = d.pop("paused")

        bound_graphs = cast(list[str], d.pop("bound_graphs", UNSET))

        def _parse_epoch(data: object) -> int | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(int | None | Unset, data)

        epoch = _parse_epoch(d.pop("epoch", UNSET))

        fires = d.pop("fires", UNSET)

        def _parse_input_strategy(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        input_strategy = _parse_input_strategy(d.pop("input_strategy", UNSET))

        def _parse_last_fired_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        last_fired_at = _parse_last_fired_at(d.pop("last_fired_at", UNSET))

        def _parse_owner_agent_id(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        owner_agent_id = _parse_owner_agent_id(d.pop("owner_agent_id", UNSET))

        def _parse_reaction_mode(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        reaction_mode = _parse_reaction_mode(d.pop("reaction_mode", UNSET))

        def _parse_reported_at(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        reported_at = _parse_reported_at(d.pop("reported_at", UNSET))

        list_response_reactor_status_items_item = cls(
            accumulators=accumulators,
            health=health,
            name=name,
            paused=paused,
            bound_graphs=bound_graphs,
            epoch=epoch,
            fires=fires,
            input_strategy=input_strategy,
            last_fired_at=last_fired_at,
            owner_agent_id=owner_agent_id,
            reaction_mode=reaction_mode,
            reported_at=reported_at,
        )

        list_response_reactor_status_items_item.additional_properties = d
        return list_response_reactor_status_items_item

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
