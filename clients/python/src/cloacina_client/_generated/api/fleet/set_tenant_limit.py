from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.set_agent_limit_request import SetAgentLimitRequest
from ...models.tenant_agent_limit_info import TenantAgentLimitInfo
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    *,
    body: SetAgentLimitRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tenants/{tenant_id}/limits".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TenantAgentLimitInfo | None:
    if response.status_code == 200:
        response_200 = TenantAgentLimitInfo.from_dict(response.json())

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

    if response.status_code == 409:
        response_409 = ErrorBody.from_dict(response.json())

        return response_409

    if response.status_code == 413:
        response_413 = ErrorBody.from_dict(response.json())

        return response_413

    if response.status_code == 500:
        response_500 = ErrorBody.from_dict(response.json())

        return response_500

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[ErrorBody | TenantAgentLimitInfo]:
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
    body: SetAgentLimitRequest,
) -> Response[ErrorBody | TenantAgentLimitInfo]:
    """Set the agent limit of a tenant

     Sets an exception to the default limit for this tenant.

    Args:
        tenant_id (str):
        body (SetAgentLimitRequest): Set (or replace) the exception to the agent limit of a
            tenant. Only a
            platform admin key can do this.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantAgentLimitInfo]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    body: SetAgentLimitRequest,
) -> ErrorBody | TenantAgentLimitInfo | None:
    """Set the agent limit of a tenant

     Sets an exception to the default limit for this tenant.

    Args:
        tenant_id (str):
        body (SetAgentLimitRequest): Set (or replace) the exception to the agent limit of a
            tenant. Only a
            platform admin key can do this.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantAgentLimitInfo
    """

    return sync_detailed(
        tenant_id=tenant_id,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    body: SetAgentLimitRequest,
) -> Response[ErrorBody | TenantAgentLimitInfo]:
    """Set the agent limit of a tenant

     Sets an exception to the default limit for this tenant.

    Args:
        tenant_id (str):
        body (SetAgentLimitRequest): Set (or replace) the exception to the agent limit of a
            tenant. Only a
            platform admin key can do this.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantAgentLimitInfo]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    tenant_id: str,
    *,
    client: AuthenticatedClient,
    body: SetAgentLimitRequest,
) -> ErrorBody | TenantAgentLimitInfo | None:
    """Set the agent limit of a tenant

     Sets an exception to the default limit for this tenant.

    Args:
        tenant_id (str):
        body (SetAgentLimitRequest): Set (or replace) the exception to the agent limit of a
            tenant. Only a
            platform admin key can do this.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantAgentLimitInfo
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            body=body,
        )
    ).parsed
