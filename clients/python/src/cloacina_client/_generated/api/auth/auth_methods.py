from http import HTTPStatus
from typing import Any

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.auth_methods_response import AuthMethodsResponse
from ...types import Response


def _get_kwargs() -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/auth/methods",
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> AuthMethodsResponse | None:
    if response.status_code == 200:
        response_200 = AuthMethodsResponse.from_dict(response.json())

        return response_200

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[AuthMethodsResponse]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient | Client,
) -> Response[AuthMethodsResponse]:
    """The sign-in methods of the UI

     The sign-in methods that the connect page of the UI shows, in the order of its tabs, and the tab
    that it opens on. The operator sets the list with `CLOACINA_UI_LOGIN_METHODS`. With no list, the
    answer is `password`, `key` and `sso`, and the page opens on `key`. `sso` is not in the answer when
    the server has no OIDC sign-in. The list does not turn off a sign-in route.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AuthMethodsResponse]
    """

    kwargs = _get_kwargs()

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient | Client,
) -> AuthMethodsResponse | None:
    """The sign-in methods of the UI

     The sign-in methods that the connect page of the UI shows, in the order of its tabs, and the tab
    that it opens on. The operator sets the list with `CLOACINA_UI_LOGIN_METHODS`. With no list, the
    answer is `password`, `key` and `sso`, and the page opens on `key`. `sso` is not in the answer when
    the server has no OIDC sign-in. The list does not turn off a sign-in route.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AuthMethodsResponse
    """

    return sync_detailed(
        client=client,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient | Client,
) -> Response[AuthMethodsResponse]:
    """The sign-in methods of the UI

     The sign-in methods that the connect page of the UI shows, in the order of its tabs, and the tab
    that it opens on. The operator sets the list with `CLOACINA_UI_LOGIN_METHODS`. With no list, the
    answer is `password`, `key` and `sso`, and the page opens on `key`. `sso` is not in the answer when
    the server has no OIDC sign-in. The list does not turn off a sign-in route.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AuthMethodsResponse]
    """

    kwargs = _get_kwargs()

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient | Client,
) -> AuthMethodsResponse | None:
    """The sign-in methods of the UI

     The sign-in methods that the connect page of the UI shows, in the order of its tabs, and the tab
    that it opens on. The operator sets the list with `CLOACINA_UI_LOGIN_METHODS`. With no list, the
    answer is `password`, `key` and `sso`, and the page opens on `key`. `sso` is not in the answer when
    the server has no OIDC sign-in. The list does not turn off a sign-in route.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AuthMethodsResponse
    """

    return (
        await asyncio_detailed(
            client=client,
        )
    ).parsed
