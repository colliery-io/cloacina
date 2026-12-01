from http import HTTPStatus
from typing import Any, cast
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...types import UNSET, Response, Unset


def _get_kwargs(
    recipient: str,
    *,
    token: str | Unset = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["token"] = token

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/ws/delivery/{recipient}".format(
            recipient=quote(str(recipient), safe=""),
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Any | ErrorBody | None:
    if response.status_code == 101:
        response_101 = cast(Any, None)
        return response_101

    if response.status_code == 400:
        response_400 = cast(Any, None)
        return response_400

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
) -> Response[Any | ErrorBody]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    recipient: str,
    *,
    client: AuthenticatedClient,
    token: str | Unset = UNSET,
) -> Response[Any | ErrorBody]:
    """Open a delivery stream

     Upgrades to a WebSocket that delivers the messages of one recipient: work for an agent
    (`agent:<id>`), the events of an execution (`exec_events:<id>`) or operations metrics
    (`ops_metrics:<scope>`). The kind of recipient decides the permission the key needs. Send the key as
    a bearer header, or a ticket in `?token=`. The frames are in the WebSocket Protocol reference.

    Args:
        recipient (str):
        token (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Any | ErrorBody]
    """

    kwargs = _get_kwargs(
        recipient=recipient,
        token=token,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    recipient: str,
    *,
    client: AuthenticatedClient,
    token: str | Unset = UNSET,
) -> Any | ErrorBody | None:
    """Open a delivery stream

     Upgrades to a WebSocket that delivers the messages of one recipient: work for an agent
    (`agent:<id>`), the events of an execution (`exec_events:<id>`) or operations metrics
    (`ops_metrics:<scope>`). The kind of recipient decides the permission the key needs. Send the key as
    a bearer header, or a ticket in `?token=`. The frames are in the WebSocket Protocol reference.

    Args:
        recipient (str):
        token (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Any | ErrorBody
    """

    return sync_detailed(
        recipient=recipient,
        client=client,
        token=token,
    ).parsed


async def asyncio_detailed(
    recipient: str,
    *,
    client: AuthenticatedClient,
    token: str | Unset = UNSET,
) -> Response[Any | ErrorBody]:
    """Open a delivery stream

     Upgrades to a WebSocket that delivers the messages of one recipient: work for an agent
    (`agent:<id>`), the events of an execution (`exec_events:<id>`) or operations metrics
    (`ops_metrics:<scope>`). The kind of recipient decides the permission the key needs. Send the key as
    a bearer header, or a ticket in `?token=`. The frames are in the WebSocket Protocol reference.

    Args:
        recipient (str):
        token (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Any | ErrorBody]
    """

    kwargs = _get_kwargs(
        recipient=recipient,
        token=token,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    recipient: str,
    *,
    client: AuthenticatedClient,
    token: str | Unset = UNSET,
) -> Any | ErrorBody | None:
    """Open a delivery stream

     Upgrades to a WebSocket that delivers the messages of one recipient: work for an agent
    (`agent:<id>`), the events of an execution (`exec_events:<id>`) or operations metrics
    (`ops_metrics:<scope>`). The kind of recipient decides the permission the key needs. Send the key as
    a bearer header, or a ticket in `?token=`. The frames are in the WebSocket Protocol reference.

    Args:
        recipient (str):
        token (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Any | ErrorBody
    """

    return (
        await asyncio_detailed(
            recipient=recipient,
            client=client,
            token=token,
        )
    ).parsed
