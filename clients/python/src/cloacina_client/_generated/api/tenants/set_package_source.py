from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.package_source_info import PackageSourceInfo
from ...models.set_package_source_request import SetPackageSourceRequest
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    name: str,
    *,
    body: SetPackageSourceRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/v1/tenants/{tenant_id}/package-sources/{name}".format(
            tenant_id=quote(str(tenant_id), safe=""),
            name=quote(str(name), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | PackageSourceInfo | None:
    if response.status_code == 200:
        response_200 = PackageSourceInfo.from_dict(response.json())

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

    if response.status_code == 503:
        response_503 = ErrorBody.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[ErrorBody | PackageSourceInfo]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    tenant_id: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: SetPackageSourceRequest,
) -> Response[ErrorBody | PackageSourceInfo]:
    """Set a package source of a tenant

     Sets the source of this name, or replaces each of its fields. The server encrypts a credential with
    its secrets key; a source with a URL alone needs no key. The next build of the tenant gets the
    sources.

    Args:
        tenant_id (str):
        name (str):
        body (SetPackageSourceRequest): Request body for `PUT /v1/tenants/{tenant_id}/package-
            sources/{name}`:
            set one source, or replace it. Each kind uses some of the fields:

            - `git_https`: `host` and `token`; `username` is optional
              (default `x-access-token`).
            - `git_ssh`: `host`, `private_key` and `known_hosts`.
            - `cargo_registry`: `url` (the index URL); `token` is optional.
            - `python_index`: `url`; `username` and `password` are optional.

            The server refuses a field that the kind does not use. The `Debug` output hides
            each credential.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | PackageSourceInfo]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        name=name,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    tenant_id: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: SetPackageSourceRequest,
) -> ErrorBody | PackageSourceInfo | None:
    """Set a package source of a tenant

     Sets the source of this name, or replaces each of its fields. The server encrypts a credential with
    its secrets key; a source with a URL alone needs no key. The next build of the tenant gets the
    sources.

    Args:
        tenant_id (str):
        name (str):
        body (SetPackageSourceRequest): Request body for `PUT /v1/tenants/{tenant_id}/package-
            sources/{name}`:
            set one source, or replace it. Each kind uses some of the fields:

            - `git_https`: `host` and `token`; `username` is optional
              (default `x-access-token`).
            - `git_ssh`: `host`, `private_key` and `known_hosts`.
            - `cargo_registry`: `url` (the index URL); `token` is optional.
            - `python_index`: `url`; `username` and `password` are optional.

            The server refuses a field that the kind does not use. The `Debug` output hides
            each credential.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | PackageSourceInfo
    """

    return sync_detailed(
        tenant_id=tenant_id,
        name=name,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    tenant_id: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: SetPackageSourceRequest,
) -> Response[ErrorBody | PackageSourceInfo]:
    """Set a package source of a tenant

     Sets the source of this name, or replaces each of its fields. The server encrypts a credential with
    its secrets key; a source with a URL alone needs no key. The next build of the tenant gets the
    sources.

    Args:
        tenant_id (str):
        name (str):
        body (SetPackageSourceRequest): Request body for `PUT /v1/tenants/{tenant_id}/package-
            sources/{name}`:
            set one source, or replace it. Each kind uses some of the fields:

            - `git_https`: `host` and `token`; `username` is optional
              (default `x-access-token`).
            - `git_ssh`: `host`, `private_key` and `known_hosts`.
            - `cargo_registry`: `url` (the index URL); `token` is optional.
            - `python_index`: `url`; `username` and `password` are optional.

            The server refuses a field that the kind does not use. The `Debug` output hides
            each credential.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | PackageSourceInfo]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        name=name,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    tenant_id: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: SetPackageSourceRequest,
) -> ErrorBody | PackageSourceInfo | None:
    """Set a package source of a tenant

     Sets the source of this name, or replaces each of its fields. The server encrypts a credential with
    its secrets key; a source with a URL alone needs no key. The next build of the tenant gets the
    sources.

    Args:
        tenant_id (str):
        name (str):
        body (SetPackageSourceRequest): Request body for `PUT /v1/tenants/{tenant_id}/package-
            sources/{name}`:
            set one source, or replace it. Each kind uses some of the fields:

            - `git_https`: `host` and `token`; `username` is optional
              (default `x-access-token`).
            - `git_ssh`: `host`, `private_key` and `known_hosts`.
            - `cargo_registry`: `url` (the index URL); `token` is optional.
            - `python_index`: `url`; `username` and `password` are optional.

            The server refuses a field that the kind does not use. The `Debug` output hides
            each credential.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | PackageSourceInfo
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            name=name,
            client=client,
            body=body,
        )
    ).parsed
