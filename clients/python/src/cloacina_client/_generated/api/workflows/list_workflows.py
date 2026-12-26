from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.tenant_list_response_workflow_summary import (
    TenantListResponseWorkflowSummary,
)
from ...types import UNSET, Response, Unset


def _get_kwargs(
    tenant_id: str,
    *,
    include_unbuilt: bool | Unset = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["include_unbuilt"] = include_unbuilt

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/tenants/{tenant_id}/workflows".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TenantListResponseWorkflowSummary | None:
    if response.status_code == 200:
        response_200 = TenantListResponseWorkflowSummary.from_dict(response.json())

        return response_200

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
) -> Response[ErrorBody | TenantListResponseWorkflowSummary]:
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
    include_unbuilt: bool | Unset = UNSET,
) -> Response[ErrorBody | TenantListResponseWorkflowSummary]:
    """List the workflows of a tenant

     The packages of the tenant that are in service: built and loaded. With `include_unbuilt=true` the
    list also has the packages with no version in service, each with its `build_status`.

    Args:
        tenant_id (str):
        include_unbuilt (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantListResponseWorkflowSummary]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        include_unbuilt=include_unbuilt,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    include_unbuilt: bool | Unset = UNSET,
) -> ErrorBody | TenantListResponseWorkflowSummary | None:
    """List the workflows of a tenant

     The packages of the tenant that are in service: built and loaded. With `include_unbuilt=true` the
    list also has the packages with no version in service, each with its `build_status`.

    Args:
        tenant_id (str):
        include_unbuilt (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantListResponseWorkflowSummary
    """

    return sync_detailed(
        tenant_id=tenant_id,
        client=client,
        include_unbuilt=include_unbuilt,
    ).parsed


async def asyncio_detailed(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    include_unbuilt: bool | Unset = UNSET,
) -> Response[ErrorBody | TenantListResponseWorkflowSummary]:
    """List the workflows of a tenant

     The packages of the tenant that are in service: built and loaded. With `include_unbuilt=true` the
    list also has the packages with no version in service, each with its `build_status`.

    Args:
        tenant_id (str):
        include_unbuilt (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantListResponseWorkflowSummary]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        include_unbuilt=include_unbuilt,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    include_unbuilt: bool | Unset = UNSET,
) -> ErrorBody | TenantListResponseWorkflowSummary | None:
    """List the workflows of a tenant

     The packages of the tenant that are in service: built and loaded. With `include_unbuilt=true` the
    list also has the packages with no version in service, each with its `build_status`.

    Args:
        tenant_id (str):
        include_unbuilt (bool | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantListResponseWorkflowSummary
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            include_unbuilt=include_unbuilt,
        )
    ).parsed
