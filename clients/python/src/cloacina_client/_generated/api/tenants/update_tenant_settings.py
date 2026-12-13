from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.tenant_settings_info import TenantSettingsInfo
from ...models.update_tenant_settings_request import UpdateTenantSettingsRequest
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    *,
    body: UpdateTenantSettingsRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "patch",
        "url": "/v1/tenants/{tenant_id}/settings".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TenantSettingsInfo | None:
    if response.status_code == 200:
        response_200 = TenantSettingsInfo.from_dict(response.json())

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
) -> Response[ErrorBody | TenantSettingsInfo]:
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
    body: UpdateTenantSettingsRequest,
) -> Response[ErrorBody | TenantSettingsInfo]:
    """Set the settings of a tenant

     Sets each setting that the body gives. A setting that the body does not give keeps its value.

    Args:
        tenant_id (str):
        body (UpdateTenantSettingsRequest): Request body for `PATCH
            /tenants/{tenant_id}/settings`. A field that the
            request does not give keeps its value.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantSettingsInfo]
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
    body: UpdateTenantSettingsRequest,
) -> ErrorBody | TenantSettingsInfo | None:
    """Set the settings of a tenant

     Sets each setting that the body gives. A setting that the body does not give keeps its value.

    Args:
        tenant_id (str):
        body (UpdateTenantSettingsRequest): Request body for `PATCH
            /tenants/{tenant_id}/settings`. A field that the
            request does not give keeps its value.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantSettingsInfo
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
    body: UpdateTenantSettingsRequest,
) -> Response[ErrorBody | TenantSettingsInfo]:
    """Set the settings of a tenant

     Sets each setting that the body gives. A setting that the body does not give keeps its value.

    Args:
        tenant_id (str):
        body (UpdateTenantSettingsRequest): Request body for `PATCH
            /tenants/{tenant_id}/settings`. A field that the
            request does not give keeps its value.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TenantSettingsInfo]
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
    body: UpdateTenantSettingsRequest,
) -> ErrorBody | TenantSettingsInfo | None:
    """Set the settings of a tenant

     Sets each setting that the body gives. A setting that the body does not give keeps its value.

    Args:
        tenant_id (str):
        body (UpdateTenantSettingsRequest): Request body for `PATCH
            /tenants/{tenant_id}/settings`. A field that the
            request does not give keeps its value.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TenantSettingsInfo
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            body=body,
        )
    ).parsed
