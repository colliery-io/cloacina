from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.add_trusted_key_request import AddTrustedKeyRequest
from ...models.error_body import ErrorBody
from ...models.trusted_key_summary import TrustedKeySummary
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    *,
    body: AddTrustedKeyRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tenants/{tenant_id}/trusted-keys".format(
            tenant_id=quote(str(tenant_id), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | TrustedKeySummary | None:
    if response.status_code == 201:
        response_201 = TrustedKeySummary.from_dict(response.json())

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
) -> Response[ErrorBody | TrustedKeySummary]:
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
    body: AddTrustedKeyRequest,
) -> Response[ErrorBody | TrustedKeySummary]:
    """Trust a signing key

     Adds an Ed25519 public key to the keys the tenant trusts to sign packages.

    Args:
        tenant_id (str):
        body (AddTrustedKeyRequest): Request body for `POST /v1/tenants/{tenant_id}/trusted-keys`.

            Give the key in exactly one of the two forms.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TrustedKeySummary]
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
    body: AddTrustedKeyRequest,
) -> ErrorBody | TrustedKeySummary | None:
    """Trust a signing key

     Adds an Ed25519 public key to the keys the tenant trusts to sign packages.

    Args:
        tenant_id (str):
        body (AddTrustedKeyRequest): Request body for `POST /v1/tenants/{tenant_id}/trusted-keys`.

            Give the key in exactly one of the two forms.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TrustedKeySummary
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
    body: AddTrustedKeyRequest,
) -> Response[ErrorBody | TrustedKeySummary]:
    """Trust a signing key

     Adds an Ed25519 public key to the keys the tenant trusts to sign packages.

    Args:
        tenant_id (str):
        body (AddTrustedKeyRequest): Request body for `POST /v1/tenants/{tenant_id}/trusted-keys`.

            Give the key in exactly one of the two forms.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | TrustedKeySummary]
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
    body: AddTrustedKeyRequest,
) -> ErrorBody | TrustedKeySummary | None:
    """Trust a signing key

     Adds an Ed25519 public key to the keys the tenant trusts to sign packages.

    Args:
        tenant_id (str):
        body (AddTrustedKeyRequest): Request body for `POST /v1/tenants/{tenant_id}/trusted-keys`.

            Give the key in exactly one of the two forms.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | TrustedKeySummary
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            client=client,
            body=body,
        )
    ).parsed
