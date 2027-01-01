from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.inject_accumulator_request import InjectAccumulatorRequest
from ...models.inject_accumulator_response import InjectAccumulatorResponse
from ...types import Response


def _get_kwargs(
    name: str,
    *,
    body: InjectAccumulatorRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/health/accumulators/{name}/inject".format(
            name=quote(str(name), safe=""),
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> ErrorBody | InjectAccumulatorResponse | None:
    if response.status_code == 200:
        response_200 = InjectAccumulatorResponse.from_dict(response.json())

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

    if response.status_code == 404:
        response_404 = ErrorBody.from_dict(response.json())

        return response_404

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
) -> Response[ErrorBody | InjectAccumulatorResponse]:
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
    body: InjectAccumulatorRequest,
) -> Response[ErrorBody | InjectAccumulatorResponse]:
    """Push an event into an accumulator

     One typed JSON event; the server encodes it to the wire format of the accumulator. The policy of the
    accumulator decides who may push.

    Args:
        name (str):
        body (InjectAccumulatorRequest): Request body for `POST
            /v1/health/accumulators/{name}/inject`. It pushes
            one typed event into a running accumulator. It is the REST route for
            operators that matches the WS accumulator-push path. The server serializes
            the JSON `event` to the boundary wire encoding. Thus an operator never
            makes raw `Vec<u8>`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | InjectAccumulatorResponse]
    """

    kwargs = _get_kwargs(
        name=name,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    name: str,
    *,
    client: AuthenticatedClient,
    body: InjectAccumulatorRequest,
) -> ErrorBody | InjectAccumulatorResponse | None:
    """Push an event into an accumulator

     One typed JSON event; the server encodes it to the wire format of the accumulator. The policy of the
    accumulator decides who may push.

    Args:
        name (str):
        body (InjectAccumulatorRequest): Request body for `POST
            /v1/health/accumulators/{name}/inject`. It pushes
            one typed event into a running accumulator. It is the REST route for
            operators that matches the WS accumulator-push path. The server serializes
            the JSON `event` to the boundary wire encoding. Thus an operator never
            makes raw `Vec<u8>`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | InjectAccumulatorResponse
    """

    return sync_detailed(
        name=name,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
    body: InjectAccumulatorRequest,
) -> Response[ErrorBody | InjectAccumulatorResponse]:
    """Push an event into an accumulator

     One typed JSON event; the server encodes it to the wire format of the accumulator. The policy of the
    accumulator decides who may push.

    Args:
        name (str):
        body (InjectAccumulatorRequest): Request body for `POST
            /v1/health/accumulators/{name}/inject`. It pushes
            one typed event into a running accumulator. It is the REST route for
            operators that matches the WS accumulator-push path. The server serializes
            the JSON `event` to the boundary wire encoding. Thus an operator never
            makes raw `Vec<u8>`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | InjectAccumulatorResponse]
    """

    kwargs = _get_kwargs(
        name=name,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    name: str,
    *,
    client: AuthenticatedClient,
    body: InjectAccumulatorRequest,
) -> ErrorBody | InjectAccumulatorResponse | None:
    """Push an event into an accumulator

     One typed JSON event; the server encodes it to the wire format of the accumulator. The policy of the
    accumulator decides who may push.

    Args:
        name (str):
        body (InjectAccumulatorRequest): Request body for `POST
            /v1/health/accumulators/{name}/inject`. It pushes
            one typed event into a running accumulator. It is the REST route for
            operators that matches the WS accumulator-push path. The server serializes
            the JSON `event` to the boundary wire encoding. Thus an operator never
            makes raw `Vec<u8>`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | InjectAccumulatorResponse
    """

    return (
        await asyncio_detailed(
            name=name,
            client=client,
            body=body,
        )
    ).parsed
