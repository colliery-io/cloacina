from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.tenant_removed_response import TenantRemovedResponse
from ...types import Response


def _get_kwargs(
    schema_name: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "delete",
        "url": "/v1/tenants/{schema_name}".format(
            schema_name=quote(str(schema_name), safe=""),
        ),
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TenantRemovedResponse | None:
    if response.status_code == 200:
        response_200 = TenantRemovedResponse.from_dict(response.json())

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

    if response.status_code == 500:
        response_500 = ErrorBody.from_dict(response.json())

        return response_500

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[ErrorBody | TenantRemovedResponse]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    schema_name: str,
    *,
    client: AuthenticatedClient,
) -> Response[ErrorBody | TenantRemovedResponse]:
    """Remove a tenant

     Tears down the tenant step by step. Each step is idempotent: after a failure, call it again to
    continue.

    Args:
        schema_name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantRemovedResponse]
    """

    kwargs = _get_kwargs(
        schema_name=schema_name,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    schema_name: str,
    *,
    client: AuthenticatedClient,
) -> ErrorBody | TenantRemovedResponse | None:
    """Remove a tenant

     Tears down the tenant step by step. Each step is idempotent: after a failure, call it again to
    continue.

    Args:
        schema_name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantRemovedResponse
    """

    return sync_detailed(
        schema_name=schema_name,
        client=client,
    ).parsed


async def asyncio_detailed(
    schema_name: str,
    *,
    client: AuthenticatedClient,
) -> Response[ErrorBody | TenantRemovedResponse]:
    """Remove a tenant

     Tears down the tenant step by step. Each step is idempotent: after a failure, call it again to
    continue.

    Args:
        schema_name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantRemovedResponse]
    """

    kwargs = _get_kwargs(
        schema_name=schema_name,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    schema_name: str,
    *,
    client: AuthenticatedClient,
) -> ErrorBody | TenantRemovedResponse | None:
    """Remove a tenant

     Tears down the tenant step by step. Each step is idempotent: after a failure, call it again to
    continue.

    Args:
        schema_name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantRemovedResponse
    """

    return (
        await asyncio_detailed(
            schema_name=schema_name,
            client=client,
        )
    ).parsed
