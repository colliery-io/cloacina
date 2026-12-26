from http import HTTPStatus
from typing import Any

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.oidc_membership import OidcMembership
from ...types import Response


def _get_kwargs() -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/auth/memberships",
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | list[OidcMembership] | None:
    if response.status_code == 200:
        response_200 = []
        _response_200 = response.json()
        for response_200_item_data in _response_200:
            response_200_item = OidcMembership.from_dict(response_200_item_data)

            response_200.append(response_200_item)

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
) -> Response[ErrorBody | list[OidcMembership]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
) -> Response[ErrorBody | list[OidcMembership]]:
    """The tenant memberships of a login

     Replaces each key of the caller's OIDC login with a new short-lived key, one for each tenant that
    the allowlist maps the identity to now. A tenant added after the sign-in gets a key. A tenant that
    the allowlist removed gets none, and its key is revoked. The deadline of the login session does not
    move.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | list[OidcMembership]]
    """

    kwargs = _get_kwargs()

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
) -> ErrorBody | list[OidcMembership] | None:
    """The tenant memberships of a login

     Replaces each key of the caller's OIDC login with a new short-lived key, one for each tenant that
    the allowlist maps the identity to now. A tenant added after the sign-in gets a key. A tenant that
    the allowlist removed gets none, and its key is revoked. The deadline of the login session does not
    move.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | list[OidcMembership]
    """

    return sync_detailed(
        client=client,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
) -> Response[ErrorBody | list[OidcMembership]]:
    """The tenant memberships of a login

     Replaces each key of the caller's OIDC login with a new short-lived key, one for each tenant that
    the allowlist maps the identity to now. A tenant added after the sign-in gets a key. A tenant that
    the allowlist removed gets none, and its key is revoked. The deadline of the login session does not
    move.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | list[OidcMembership]]
    """

    kwargs = _get_kwargs()

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
) -> ErrorBody | list[OidcMembership] | None:
    """The tenant memberships of a login

     Replaces each key of the caller's OIDC login with a new short-lived key, one for each tenant that
    the allowlist maps the identity to now. A tenant added after the sign-in gets a key. A tenant that
    the allowlist removed gets none, and its key is revoked. The deadline of the login session does not
    move.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | list[OidcMembership]
    """

    return (
        await asyncio_detailed(
            client=client,
        )
    ).parsed
