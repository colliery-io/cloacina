from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.error_body import ErrorBody
from ...models.fire_trigger_request import FireTriggerRequest
from ...models.fire_trigger_response import FireTriggerResponse
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    name: str,
    *,
    body: FireTriggerRequest,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tenants/{tenant_id}/triggers/{name}/fire".format(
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
) -> ErrorBody | FireTriggerResponse | None:
    if response.status_code == 200:
        response_200 = FireTriggerResponse.from_dict(response.json())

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
) -> Response[ErrorBody | FireTriggerResponse]:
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
    body: FireTriggerRequest,
) -> Response[ErrorBody | FireTriggerResponse]:
    """Fire a trigger

     Runs every workflow subscribed to the trigger once. The optional `event` goes into the context of
    each run, with the trigger metadata. The runs are marked `manual`. A paused workflow does not run:
    `skipped_paused` names it. `not_started` names each other workflow that did not start, with the
    reason. A fire that starts no workflow is an error.

    Args:
        tenant_id (str):
        name (str):
        body (FireTriggerRequest): `POST /tenants/{tenant_id}/triggers/{name}/fire` request.
            Push an event to a trigger by hand. The trigger fans it out to each
            subscribed workflow.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | FireTriggerResponse]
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
    body: FireTriggerRequest,
) -> ErrorBody | FireTriggerResponse | None:
    """Fire a trigger

     Runs every workflow subscribed to the trigger once. The optional `event` goes into the context of
    each run, with the trigger metadata. The runs are marked `manual`. A paused workflow does not run:
    `skipped_paused` names it. `not_started` names each other workflow that did not start, with the
    reason. A fire that starts no workflow is an error.

    Args:
        tenant_id (str):
        name (str):
        body (FireTriggerRequest): `POST /tenants/{tenant_id}/triggers/{name}/fire` request.
            Push an event to a trigger by hand. The trigger fans it out to each
            subscribed workflow.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | FireTriggerResponse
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
    body: FireTriggerRequest,
) -> Response[ErrorBody | FireTriggerResponse]:
    """Fire a trigger

     Runs every workflow subscribed to the trigger once. The optional `event` goes into the context of
    each run, with the trigger metadata. The runs are marked `manual`. A paused workflow does not run:
    `skipped_paused` names it. `not_started` names each other workflow that did not start, with the
    reason. A fire that starts no workflow is an error.

    Args:
        tenant_id (str):
        name (str):
        body (FireTriggerRequest): `POST /tenants/{tenant_id}/triggers/{name}/fire` request.
            Push an event to a trigger by hand. The trigger fans it out to each
            subscribed workflow.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ErrorBody | FireTriggerResponse]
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
    body: FireTriggerRequest,
) -> ErrorBody | FireTriggerResponse | None:
    """Fire a trigger

     Runs every workflow subscribed to the trigger once. The optional `event` goes into the context of
    each run, with the trigger metadata. The runs are marked `manual`. A paused workflow does not run:
    `skipped_paused` names it. `not_started` names each other workflow that did not start, with the
    reason. A fire that starts no workflow is an error.

    Args:
        tenant_id (str):
        name (str):
        body (FireTriggerRequest): `POST /tenants/{tenant_id}/triggers/{name}/fire` request.
            Push an event to a trigger by hand. The trigger fans it out to each
            subscribed workflow.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ErrorBody | FireTriggerResponse
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            name=name,
            client=client,
            body=body,
        )
    ).parsed
