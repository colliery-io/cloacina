from http import HTTPStatus
from typing import Any
from urllib.parse import quote

import httpx

from ... import errors
from ...client import AuthenticatedClient, Client
from ...models.agent_providers_response import AgentProvidersResponse
from ...models.error_body import ErrorBody
from ...types import UNSET, Response, Unset


def _get_kwargs(
    digest: str,
    *,
    target_triple: str | Unset = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["target_triple"] = target_triple

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/v1/agent/providers/{digest}".format(
            digest=quote(str(digest), safe=""),
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: AuthenticatedClient | Client, response: httpx.Response
) -> AgentProvidersResponse | ErrorBody | None:
    if response.status_code == 200:
        response_200 = AgentProvidersResponse.from_dict(response.json())

        return response_200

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
) -> Response[AgentProvidersResponse | ErrorBody]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    digest: str,
    *,
    client: AuthenticatedClient,
    target_triple: str | Unset = UNSET,
) -> Response[AgentProvidersResponse | ErrorBody]:
    """Fetch constructor providers

     The constructor providers bundled with the package, so the agent can load its `constructor!` nodes.

    Args:
        digest (str):
        target_triple (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AgentProvidersResponse | ErrorBody]
    """

    kwargs = _get_kwargs(
        digest=digest,
        target_triple=target_triple,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    digest: str,
    *,
    client: AuthenticatedClient,
    target_triple: str | Unset = UNSET,
) -> AgentProvidersResponse | ErrorBody | None:
    """Fetch constructor providers

     The constructor providers bundled with the package, so the agent can load its `constructor!` nodes.

    Args:
        digest (str):
        target_triple (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AgentProvidersResponse | ErrorBody
    """

    return sync_detailed(
        digest=digest,
        client=client,
        target_triple=target_triple,
    ).parsed


async def asyncio_detailed(
    digest: str,
    *,
    client: AuthenticatedClient,
    target_triple: str | Unset = UNSET,
) -> Response[AgentProvidersResponse | ErrorBody]:
    """Fetch constructor providers

     The constructor providers bundled with the package, so the agent can load its `constructor!` nodes.

    Args:
        digest (str):
        target_triple (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AgentProvidersResponse | ErrorBody]
    """

    kwargs = _get_kwargs(
        digest=digest,
        target_triple=target_triple,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    digest: str,
    *,
    client: AuthenticatedClient,
    target_triple: str | Unset = UNSET,
) -> AgentProvidersResponse | ErrorBody | None:
    """Fetch constructor providers

     The constructor providers bundled with the package, so the agent can load its `constructor!` nodes.

    Args:
        digest (str):
        target_triple (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AgentProvidersResponse | ErrorBody
    """

    return (
        await asyncio_detailed(
            digest=digest,
            client=client,
            target_triple=target_triple,
        )
    ).parsed
