from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.create_key_request import CreateKeyRequest
from ...models.error_body import ErrorBody
from ...models.key_created_response import KeyCreatedResponse
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    *,
    body: CreateKeyRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tenants/{tenant_id}/keys".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | KeyCreatedResponse | None:
    if response.status_code == 201:
        response_201 = KeyCreatedResponse.from_dict(response.json())

        return response_201

    if response.status_code == 400:
        response_400 = ErrorBody.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = ErrorBody.from_dict(response.json())

        return response_401

    if response.status_code == 403:
        response_403 = ErrorBody.from_dict(response.json())

        return response_403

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
) -> Response[ErrorBody | KeyCreatedResponse]:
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
    body: CreateKeyRequest,
) -> Response[ErrorBody | KeyCreatedResponse]:
    """POST /tenants/:tenant_id/keys — create a key scoped to a tenant.
    Needs `keys.manage` in the tenant: a tenant admin, or the platform admin.
    The role is one of `read`, `write`, `admin`, `agent` and must be given.

    Args:
        tenant_id (str):
        body (CreateKeyRequest): Request body for `POST /auth/keys` and `POST
            /tenants/{tenant_id}/keys`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | KeyCreatedResponse]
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
    body: CreateKeyRequest,
) -> ErrorBody | KeyCreatedResponse | None:
    """POST /tenants/:tenant_id/keys — create a key scoped to a tenant.
    Needs `keys.manage` in the tenant: a tenant admin, or the platform admin.
    The role is one of `read`, `write`, `admin`, `agent` and must be given.

    Args:
        tenant_id (str):
        body (CreateKeyRequest): Request body for `POST /auth/keys` and `POST
            /tenants/{tenant_id}/keys`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | KeyCreatedResponse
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
    body: CreateKeyRequest,
) -> Response[ErrorBody | KeyCreatedResponse]:
    """POST /tenants/:tenant_id/keys — create a key scoped to a tenant.
    Needs `keys.manage` in the tenant: a tenant admin, or the platform admin.
    The role is one of `read`, `write`, `admin`, `agent` and must be given.

    Args:
        tenant_id (str):
        body (CreateKeyRequest): Request body for `POST /auth/keys` and `POST
            /tenants/{tenant_id}/keys`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | KeyCreatedResponse]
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
    body: CreateKeyRequest,
) -> ErrorBody | KeyCreatedResponse | None:
    """POST /tenants/:tenant_id/keys — create a key scoped to a tenant.
    Needs `keys.manage` in the tenant: a tenant admin, or the platform admin.
    The role is one of `read`, `write`, `admin`, `agent` and must be given.

    Args:
        tenant_id (str):
        body (CreateKeyRequest): Request body for `POST /auth/keys` and `POST
            /tenants/{tenant_id}/keys`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | KeyCreatedResponse
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            body=body,
        )
    ).parsed
