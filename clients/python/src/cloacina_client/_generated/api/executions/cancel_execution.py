from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.cancel_execution_response import CancelExecutionResponse
from ...models.error_body import ErrorBody
from ...types import Response


def _get_kwargs(
    tenant_id: str,
    exec_id: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tenants/{tenant_id}/executions/{exec_id}/cancel".format(
            tenant_id=quote(str(tenant_id), safe=""),
            exec_id=quote(str(exec_id), safe=""),
        ),
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> CancelExecutionResponse | ErrorBody | None:
    if response.status_code == 200:
        response_200 = CancelExecutionResponse.from_dict(response.json())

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

    if response.status_code == 500:
        response_500 = ErrorBody.from_dict(response.json())

        return response_500

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> Response[CancelExecutionResponse | ErrorBody]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    tenant_id: str,
    exec_id: str,
    *,
    client: AuthenticatedClient,
) -> Response[CancelExecutionResponse | ErrorBody]:
    """POST /tenants/:tenant_id/executions/:id/cancel — cancel a run
    (CLOACINA-T-1166).

     The run goes `Cancelled`, and each of its tasks that has not ended goes
    `Cancelled`: a waiting task never starts. A task that runs on an agent:
    the server stops its wait at once and tells the agent to stop the task;
    what the agent reports after changes nothing. A task that runs in the
    server's process runs to its end; its result changes nothing. A run that
    has ended is left as it is: the answer has `cancelled: false`.

    Args:
        tenant_id (str):
        exec_id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[CancelExecutionResponse | ErrorBody]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        exec_id=exec_id,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    tenant_id: str,
    exec_id: str,
    *,
    client: AuthenticatedClient,
) -> CancelExecutionResponse | ErrorBody | None:
    """POST /tenants/:tenant_id/executions/:id/cancel — cancel a run
    (CLOACINA-T-1166).

     The run goes `Cancelled`, and each of its tasks that has not ended goes
    `Cancelled`: a waiting task never starts. A task that runs on an agent:
    the server stops its wait at once and tells the agent to stop the task;
    what the agent reports after changes nothing. A task that runs in the
    server's process runs to its end; its result changes nothing. A run that
    has ended is left as it is: the answer has `cancelled: false`.

    Args:
        tenant_id (str):
        exec_id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        CancelExecutionResponse | ErrorBody
    """

    return sync_detailed(
        tenant_id=tenant_id,
        exec_id=exec_id,
        client=client,
    ).parsed


async def asyncio_detailed(
    tenant_id: str,
    exec_id: str,
    *,
    client: AuthenticatedClient,
) -> Response[CancelExecutionResponse | ErrorBody]:
    """POST /tenants/:tenant_id/executions/:id/cancel — cancel a run
    (CLOACINA-T-1166).

     The run goes `Cancelled`, and each of its tasks that has not ended goes
    `Cancelled`: a waiting task never starts. A task that runs on an agent:
    the server stops its wait at once and tells the agent to stop the task;
    what the agent reports after changes nothing. A task that runs in the
    server's process runs to its end; its result changes nothing. A run that
    has ended is left as it is: the answer has `cancelled: false`.

    Args:
        tenant_id (str):
        exec_id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[CancelExecutionResponse | ErrorBody]
    """

    kwargs = _get_kwargs(
        tenant_id=tenant_id,
        exec_id=exec_id,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    tenant_id: str,
    exec_id: str,
    *,
    client: AuthenticatedClient,
) -> CancelExecutionResponse | ErrorBody | None:
    """POST /tenants/:tenant_id/executions/:id/cancel — cancel a run
    (CLOACINA-T-1166).

     The run goes `Cancelled`, and each of its tasks that has not ended goes
    `Cancelled`: a waiting task never starts. A task that runs on an agent:
    the server stops its wait at once and tells the agent to stop the task;
    what the agent reports after changes nothing. A task that runs in the
    server's process runs to its end; its result changes nothing. A run that
    has ended is left as it is: the answer has `cancelled: false`.

    Args:
        tenant_id (str):
        exec_id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        CancelExecutionResponse | ErrorBody
    """

    return (
        await asyncio_detailed(
            tenant_id=tenant_id,
            exec_id=exec_id,
            client=client,
        )
    ).parsed
