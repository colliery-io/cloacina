from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.tenant_list_response_execution_summary import (
    TenantListResponseExecutionSummary,
)
from ...types import UNSET, Response, Unset


def _get_kwargs(
    tenant_id: str,
    *,
    status: str | Unset = UNSET,
    workflow: str | Unset = UNSET,
    limit: int | Unset = UNSET,
    offset: int | Unset = UNSET,
    id_prefix: str | Unset = UNSET,
    since: str | Unset = UNSET,
    until: str | Unset = UNSET,
    waiting: bool | Unset = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["status"] = status

    params["workflow"] = workflow

    params["limit"] = limit

    params["offset"] = offset

    params["id_prefix"] = id_prefix

    params["since"] = since

    params["until"] = until

    params["waiting"] = waiting

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/tenants/{tenant_id}/executions".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TenantListResponseExecutionSummary | None:
    if response.status_code == 200:
        response_200 = TenantListResponseExecutionSummary.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = ErrorBody.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = ErrorBody.from_dict(response.json())

        return response_401

    if response.status_code == 403:
        response_403 = ErrorBody.from_dict(response.json())

        return response_403

    if response.status_code == 500:
        response_500 = ErrorBody.from_dict(response.json())

        return response_500

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[ErrorBody | TenantListResponseExecutionSummary]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    status: str | Unset = UNSET,
    workflow: str | Unset = UNSET,
    limit: int | Unset = UNSET,
    offset: int | Unset = UNSET,
    id_prefix: str | Unset = UNSET,
    since: str | Unset = UNSET,
    until: str | Unset = UNSET,
    waiting: bool | Unset = UNSET,
) -> Response[ErrorBody | TenantListResponseExecutionSummary]:
    """List executions

     Newest first. Filter with `status`, `workflow`, `id_prefix` (the first characters of the id),
    `since` and `until` (the start time) and `waiting`; page with `limit` and `offset`. `total` is the
    count of every execution of the filter. Each row has the task that failed first, with its error, and
    the task that has waited longest, with why it waits.

    Args:
        tenant_id (str):
        status (str | Unset):
        workflow (str | Unset):
        limit (int | Unset):
        offset (int | Unset):
        id_prefix (str | Unset):
        since (str | Unset):
        until (str | Unset):
        waiting (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantListResponseExecutionSummary]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        status=status,
        workflow=workflow,
        limit=limit,
        offset=offset,
        id_prefix=id_prefix,
        since=since,
        until=until,
        waiting=waiting,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    status: str | Unset = UNSET,
    workflow: str | Unset = UNSET,
    limit: int | Unset = UNSET,
    offset: int | Unset = UNSET,
    id_prefix: str | Unset = UNSET,
    since: str | Unset = UNSET,
    until: str | Unset = UNSET,
    waiting: bool | Unset = UNSET,
) -> ErrorBody | TenantListResponseExecutionSummary | None:
    """List executions

     Newest first. Filter with `status`, `workflow`, `id_prefix` (the first characters of the id),
    `since` and `until` (the start time) and `waiting`; page with `limit` and `offset`. `total` is the
    count of every execution of the filter. Each row has the task that failed first, with its error, and
    the task that has waited longest, with why it waits.

    Args:
        tenant_id (str):
        status (str | Unset):
        workflow (str | Unset):
        limit (int | Unset):
        offset (int | Unset):
        id_prefix (str | Unset):
        since (str | Unset):
        until (str | Unset):
        waiting (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantListResponseExecutionSummary
    """

    return sync_detailed(
        tenant_id=tenant_id,
        client=client,
        status=status,
        workflow=workflow,
        limit=limit,
        offset=offset,
        id_prefix=id_prefix,
        since=since,
        until=until,
        waiting=waiting,
    ).parsed


async def asyncio_detailed(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    status: str | Unset = UNSET,
    workflow: str | Unset = UNSET,
    limit: int | Unset = UNSET,
    offset: int | Unset = UNSET,
    id_prefix: str | Unset = UNSET,
    since: str | Unset = UNSET,
    until: str | Unset = UNSET,
    waiting: bool | Unset = UNSET,
) -> Response[ErrorBody | TenantListResponseExecutionSummary]:
    """List executions

     Newest first. Filter with `status`, `workflow`, `id_prefix` (the first characters of the id),
    `since` and `until` (the start time) and `waiting`; page with `limit` and `offset`. `total` is the
    count of every execution of the filter. Each row has the task that failed first, with its error, and
    the task that has waited longest, with why it waits.

    Args:
        tenant_id (str):
        status (str | Unset):
        workflow (str | Unset):
        limit (int | Unset):
        offset (int | Unset):
        id_prefix (str | Unset):
        since (str | Unset):
        until (str | Unset):
        waiting (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantListResponseExecutionSummary]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        status=status,
        workflow=workflow,
        limit=limit,
        offset=offset,
        id_prefix=id_prefix,
        since=since,
        until=until,
        waiting=waiting,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    status: str | Unset = UNSET,
    workflow: str | Unset = UNSET,
    limit: int | Unset = UNSET,
    offset: int | Unset = UNSET,
    id_prefix: str | Unset = UNSET,
    since: str | Unset = UNSET,
    until: str | Unset = UNSET,
    waiting: bool | Unset = UNSET,
) -> ErrorBody | TenantListResponseExecutionSummary | None:
    """List executions

     Newest first. Filter with `status`, `workflow`, `id_prefix` (the first characters of the id),
    `since` and `until` (the start time) and `waiting`; page with `limit` and `offset`. `total` is the
    count of every execution of the filter. Each row has the task that failed first, with its error, and
    the task that has waited longest, with why it waits.

    Args:
        tenant_id (str):
        status (str | Unset):
        workflow (str | Unset):
        limit (int | Unset):
        offset (int | Unset):
        id_prefix (str | Unset):
        since (str | Unset):
        until (str | Unset):
        waiting (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantListResponseExecutionSummary
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            status=status,
            workflow=workflow,
            limit=limit,
            offset=offset,
            id_prefix=id_prefix,
            since=since,
            until=until,
            waiting=waiting,
        )
    ).parsed
