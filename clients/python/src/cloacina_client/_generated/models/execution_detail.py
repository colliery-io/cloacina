from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any, Self, TypeVar, cast

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

if TYPE_CHECKING:
    from ..models.execution_package import ExecutionPackage
    from ..models.execution_trigger import ExecutionTrigger
    from ..models.priority_grant import PriorityGrant


T = TypeVar("T", bound="ExecutionDetail")


@_attrs_define
class ExecutionDetail:
    """`GET /tenants/{tenant_id}/executions/{id}` response.

    Attributes:
        execution_id (str): The UUID of the execution.
        status (str): The status of the execution, for example `Running` or `Completed`.
        tenant_id (str): The tenant of the execution.
        packages (list[ExecutionPackage] | Unset): The package versions the execution runs on, with the source of each
            (CLOACINA-T-1372). Empty for an execution that is not of a package,
            or from before version pins.
        priority (None | PriorityGrant | Unset):
        trigger (ExecutionTrigger | None | Unset):
        trigger_origin (None | str | Unset): What started the execution, as in a row of the executions list.
            `"manual"`: an operator started it with the REST execute endpoint, or
            fired a trigger by hand. `null`: a cron schedule, a trigger or a
            reactor started it, or code did.
    """

    execution_id: str
    status: str
    tenant_id: str
    packages: list[ExecutionPackage] | Unset = UNSET
    priority: None | PriorityGrant | Unset = UNSET
    trigger: ExecutionTrigger | None | Unset = UNSET
    trigger_origin: None | str | Unset = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.execution_trigger import ExecutionTrigger
        from ..models.priority_grant import PriorityGrant

        execution_id = self.execution_id

        status = self.status

        tenant_id = self.tenant_id

        packages: list[dict[str, Any]] | Unset = UNSET
        if not isinstance(self.packages, Unset):
            packages = []
            for packages_item_data in self.packages:
                packages_item = packages_item_data.to_dict()
                packages.append(packages_item)

        priority: dict[str, Any] | None | Unset
        if isinstance(self.priority, Unset):
            priority = UNSET
        elif isinstance(self.priority, PriorityGrant):
            priority = self.priority.to_dict()
        else:
            priority = self.priority

        trigger: dict[str, Any] | None | Unset
        if isinstance(self.trigger, Unset):
            trigger = UNSET
        elif isinstance(self.trigger, ExecutionTrigger):
            trigger = self.trigger.to_dict()
        else:
            trigger = self.trigger

        trigger_origin: None | str | Unset
        if isinstance(self.trigger_origin, Unset):
            trigger_origin = UNSET
        else:
            trigger_origin = self.trigger_origin

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "execution_id": execution_id,
                "status": status,
                "tenant_id": tenant_id,
            }
        )
        if packages is not UNSET:
            field_dict["packages"] = packages
        if priority is not UNSET:
            field_dict["priority"] = priority
        if trigger is not UNSET:
            field_dict["trigger"] = trigger
        if trigger_origin is not UNSET:
            field_dict["trigger_origin"] = trigger_origin

        return field_dict

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any]) -> Self:
        from ..models.execution_package import ExecutionPackage
        from ..models.execution_trigger import ExecutionTrigger
        from ..models.priority_grant import PriorityGrant

        d = dict(src_dict)
        execution_id = d.pop("execution_id")

        status = d.pop("status")

        tenant_id = d.pop("tenant_id")

        _packages = d.pop("packages", UNSET)
        packages: list[ExecutionPackage] | Unset = UNSET
        if _packages is not UNSET:
            packages = []
            for packages_item_data in _packages:
                packages_item = ExecutionPackage.from_dict(packages_item_data)

                packages.append(packages_item)

        def _parse_priority(data: object) -> None | PriorityGrant | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                priority_type_0 = PriorityGrant.from_dict(data)

                return priority_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(None | PriorityGrant | Unset, data)

        priority = _parse_priority(d.pop("priority", UNSET))

        def _parse_trigger(data: object) -> ExecutionTrigger | None | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                trigger_type_0 = ExecutionTrigger.from_dict(data)

                return trigger_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(ExecutionTrigger | None | Unset, data)

        trigger = _parse_trigger(d.pop("trigger", UNSET))

        def _parse_trigger_origin(data: object) -> None | str | Unset:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(None | str | Unset, data)

        trigger_origin = _parse_trigger_origin(d.pop("trigger_origin", UNSET))

        execution_detail = cls(
            execution_id=execution_id,
            status=status,
            tenant_id=tenant_id,
            packages=packages,
            priority=priority,
            trigger=trigger,
            trigger_origin=trigger_origin,
        )

        execution_detail.additional_properties = d
        return execution_detail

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
