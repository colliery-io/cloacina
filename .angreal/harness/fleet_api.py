"""The number of agents of a tenant, through the fleet routes of the API."""

from __future__ import annotations

from .api import Api


def fleet_counts(api: Api, tenant: str) -> tuple[int | None, int | None]:
    """The desired and the actual number of agents, or None for each when the
    API does not say."""
    status, body = api.request("GET", f"/v1/tenants/{tenant}/fleet", expect=None)
    if status != 200 or not isinstance(body, dict):
        return None, None
    return body.get("desired_count", 0), body.get("actual_count", 0)


def set_desired(api: Api, tenant: str, target: int) -> int:
    """Move the desired number to `target`: the API adds or removes one agent
    for each call. Stops when the API refuses, for example at the tenant's
    limit. Returns how many agents it added."""
    desired, _ = fleet_counts(api, tenant)
    added = 0
    while desired is not None and desired < target:
        if api.request("POST", f"/v1/tenants/{tenant}/fleet/provision", expect=None)[0] not in (200, 201):
            break
        desired += 1
        added += 1
    while desired is not None and desired > target:
        api.request("POST", f"/v1/tenants/{tenant}/fleet/deprovision", expect=None)
        desired -= 1
    return added
