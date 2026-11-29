from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.declared_surface import DeclaredSurface
from ...models.error_body import ErrorBody
from ...types import Response


def _get_kwargs(
    name: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/health/reactors/{name}/interface".format(
            name=quote(str(name), safe=""),
        ),
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> DeclaredSurface | ErrorBody | None:
    if response.status_code == 200:
        response_200 = DeclaredSurface.from_dict(response.json())

        return response_200

    if response.status_code == 401:
        response_401 = ErrorBody.from_dict(response.json())

        return response_401

    if response.status_code == 404:
        response_404 = ErrorBody.from_dict(response.json())

        return response_404

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[DeclaredSurface | ErrorBody]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
) -> Response[DeclaredSurface | ErrorBody]:
    """GET /v1/health/reactors/{name}/interface — the reactor's declared input
    interface (CLOACI-I-0128 T-0758): the per-source boundary slots an operator
    supplies to `fire_with`. Empty `slots` means undeclared/untyped (the reactor
    accepts free-form input). Read-only discovery so a UI can render a typed fire
    form; the same slots back the server-side validation in `fire_reactor`.

    Args:
        name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[DeclaredSurface | ErrorBody]
    """

    kwargs = _get_kwargs(
        name=name,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    name: str,
    *,
    client: AuthenticatedClient,
) -> DeclaredSurface | ErrorBody | None:
    """GET /v1/health/reactors/{name}/interface — the reactor's declared input
    interface (CLOACI-I-0128 T-0758): the per-source boundary slots an operator
    supplies to `fire_with`. Empty `slots` means undeclared/untyped (the reactor
    accepts free-form input). Read-only discovery so a UI can render a typed fire
    form; the same slots back the server-side validation in `fire_reactor`.

    Args:
        name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        DeclaredSurface | ErrorBody
    """

    return sync_detailed(
        name=name,
        client=client,
    ).parsed


async def asyncio_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
) -> Response[DeclaredSurface | ErrorBody]:
    """GET /v1/health/reactors/{name}/interface — the reactor's declared input
    interface (CLOACI-I-0128 T-0758): the per-source boundary slots an operator
    supplies to `fire_with`. Empty `slots` means undeclared/untyped (the reactor
    accepts free-form input). Read-only discovery so a UI can render a typed fire
    form; the same slots back the server-side validation in `fire_reactor`.

    Args:
        name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[DeclaredSurface | ErrorBody]
    """

    kwargs = _get_kwargs(
        name=name,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    name: str,
    *,
    client: AuthenticatedClient,
) -> DeclaredSurface | ErrorBody | None:
    """GET /v1/health/reactors/{name}/interface — the reactor's declared input
    interface (CLOACI-I-0128 T-0758): the per-source boundary slots an operator
    supplies to `fire_with`. Empty `slots` means undeclared/untyped (the reactor
    accepts free-form input). Read-only discovery so a UI can render a typed fire
    form; the same slots back the server-side validation in `fire_reactor`.

    Args:
        name (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        DeclaredSurface | ErrorBody
    """

    return (
        await asyncio_detailed(
            name=name,
            client=client,
        )
    ).parsed
