# Copyright 2025-2026 Colliery Software
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""Ergonomics shim over the generated client (sync + async variants)."""

from __future__ import annotations

import json
from collections.abc import AsyncIterator, Iterator
from typing import Any

from ._generated import AuthenticatedClient
from ._generated.api.audit import list_audit, list_tenant_audit
from ._generated.api.auth import (
    auth_methods,
    create_account,
    create_ws_ticket,
    disable_account,
    list_accounts,
    local_login,
    logout,
    memberships,
    refresh,
    reset_password,
    whoami,
)
from ._generated.api.backfills import (
    cancel_backfill,
    create_backfill,
    get_backfill,
    list_backfills,
    retry_backfill,
)
from ._generated.api.compiler import compiler_status
from ._generated.api.executions import (
    cancel_execution,
    execute_workflow,
    get_execution,
    get_execution_context,
    get_execution_events,
    get_execution_tasks,
    get_task_output,
    list_executions,
)
from ._generated.api.fleet import (
    clear_tenant_limit,
    delete_pool,
    deprovision,
    get_fleet,
    get_pool,
    get_tenant_limit,
    list_agents,
    list_pools,
    provision,
    put_pool,
    set_tenant_limit,
)
from ._generated.api.graphs import (
    fire_reactor,
    get_accumulator_interface,
    get_graph,
    get_reactor_interface,
    inject_accumulator,
    list_accumulators,
    list_graphs,
    list_reactor_fires,
    list_reactors,
    reactor_fire_timeseries,
)
from ._generated.api.instances import (
    create_instance,
    delete_instance,
    get_instance,
    list_instances,
)
from ._generated.api.keys import (
    create_key,
    create_tenant_key,
    list_keys,
    list_tenant_keys,
    revoke_key,
    revoke_tenant_key,
    update_tenant_key,
)
from ._generated.api.health import health, ready
from ._generated.api.secrets import (
    create_secret,
    delete_secret,
    get_secret,
    list_secrets,
    rotate_secret,
)
from ._generated.api.tenants import (
    clear_tenant_priority_limit,
    create_tenant,
    delete_package_source,
    get_tenant_priority_limit,
    get_tenant_settings,
    get_tenants_file,
    list_package_sources,
    list_tenants,
    remove_tenant,
    set_package_source,
    set_tenant_priority_limit,
    update_tenant_settings,
)
from ._generated.api.triggers import (
    fire_trigger,
    get_trigger,
    get_trigger_interface,
    list_triggers,
    pause_trigger,
    resume_trigger,
)
from ._generated.api.trusted_keys import (
    add_trusted_key,
    list_trusted_keys,
    revoke_trusted_key,
)
from ._generated.api.workflows import (
    activate_workflow_version,
    delete_workflow,
    get_workflow,
    get_workflow_source,
    get_workflow_version,
    list_packages_needing_new_build,
    list_workflow_versions,
    list_workflows,
    pause_workflow,
    resume_workflow,
    upload_workflow,
)
from ._generated.models import (
    AddTrustedKeyRequest,
    AgentPoolSettings,
    CreateAccountRequest,
    CreateBackfillRequest,
    CreateInstanceRequest,
    CreateKeyRequest,
    CreateSecretRequest,
    CreateSecretRequestFields,
    CreateTenantRequest,
    ErrorBody,
    ExecuteRequest,
    KeyRole,
    LocalLoginRequest,
    PackageSourceKind,
    PackageUploadForm,
    ResetPasswordRequest,
    RetryBackfillRequest,
    RotateSecretRequest,
    RotateSecretRequestFields,
    SetAgentLimitRequest,
    SetPackageSourceRequest,
    SetTenantPriorityLimitRequest,
    UpdateKeyRequest,
    UpdateTenantSettingsRequest,
)
from ._generated.types import UNSET, File, Response, Unset


class CloacinaApiError(Exception):
    """Non-2xx response from cloacina-server.

    Attributes:
        status: HTTP status code.
        code: machine-readable error code from the canonical body.
        message: human-readable message.
    """

    def __init__(self, status: int, body: Any) -> None:
        if isinstance(body, ErrorBody):
            self.code = body.code
            self.message = body.error
        else:
            self.code = "unknown"
            self.message = str(body)
        self.status = status
        super().__init__(f"HTTP {status} [{self.code}]: {self.message}")


def _settings_update(
    refuse_dirty_packages: bool | None,
) -> UpdateTenantSettingsRequest:
    """The body of `PATCH .../settings`: a setting that is `None` is not sent."""
    return UpdateTenantSettingsRequest(
        refuse_dirty_packages=UNSET
        if refuse_dirty_packages is None
        else refuse_dirty_packages
    )


def _package_source(
    kind: str,
    host: str | None,
    url: str | None,
    token: str | None,
    username: str | None,
    password: str | None,
    private_key: str | None,
    known_hosts: str | None,
) -> SetPackageSourceRequest:
    """The body of `PUT .../package-sources/{name}` (CLOACINA-T-1483): a field
    that is `None` is not sent."""

    def field(value: str | None) -> str | Unset:
        return UNSET if value is None else value

    return SetPackageSourceRequest(
        kind=PackageSourceKind(kind),
        host=field(host),
        url=field(url),
        token=field(token),
        username=field(username),
        password=field(password),
        private_key=field(private_key),
        known_hosts=field(known_hosts),
    )


def _unwrap(response: Response[Any]) -> Any:
    status = int(response.status_code)
    if 200 <= status < 300:
        return response.parsed
    body = response.parsed
    if body is None:
        try:
            body = json.loads(response.content)
        except Exception:  # noqa: BLE001 — raw bytes fallback
            body = response.content
        if isinstance(body, dict) and "error" in body and "code" in body:
            body = ErrorBody(error=body["error"], code=body["code"])
    raise CloacinaApiError(status, body)


def _context(context: dict[str, Any] | None) -> Any | Unset:
    return UNSET if context is None else context


class _Base:
    """Shared construction for the sync/async shims."""

    def __init__(
        self,
        server: str,
        *,
        api_key: str,
        tenant: str | None = None,
        timeout: float = 30.0,
    ) -> None:
        self.server = server.rstrip("/")
        self.tenant = tenant
        self._gen = AuthenticatedClient(
            base_url=self.server,
            token=api_key,
            timeout=__import__("httpx").Timeout(timeout),
        )

    @property
    def generated(self) -> AuthenticatedClient:
        """The underlying generated client, for anything the shim lacks."""
        return self._gen

    def tenant_segment(self, override: str | None = None) -> str:
        """Tenant for tenant-scoped routes — explicit, default, or `public`."""
        return override or self.tenant or "public"


def _raw_json(response: Response[Any]) -> Any:
    """2xx body as JSON for endpoints the spec documents without a schema
    (`/health`)."""
    _unwrap(response)  # raises on non-2xx
    return json.loads(response.content)


class Client(_Base):
    """Synchronous cloacina-server client."""

    # ---- operational ----

    def health(self) -> Any:
        return _raw_json(health.sync_detailed(client=self._gen))

    def ready(self) -> tuple[int, Any]:
        """Raw readiness state — 503 is a meaningful answer, not an error."""
        response = ready.sync_detailed(client=self._gen)
        return int(response.status_code), json.loads(response.content)

    # ---- keys ----

    def create_key(self, name: str, role: str = "read"):
        body = CreateKeyRequest(name=name, role=KeyRole(role))
        return _unwrap(create_key.sync_detailed(client=self._gen, body=body))

    def list_keys(self):
        return _unwrap(list_keys.sync_detailed(client=self._gen))

    def revoke_key(self, key_id: str):
        return _unwrap(revoke_key.sync_detailed(key_id, client=self._gen))

    def create_tenant_key(self, name: str, role: str = "read", tenant: str | None = None):
        body = CreateKeyRequest(name=name, role=KeyRole(role))
        return _unwrap(
            create_tenant_key.sync_detailed(
                self.tenant_segment(tenant), client=self._gen, body=body
            )
        )

    def list_tenant_keys(self, tenant: str | None = None):
        """List the connected tenant's own keys (tenant-admin, CLOACI-T-0784)."""
        return _unwrap(
            list_tenant_keys.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def revoke_tenant_key(self, key_id: str, tenant: str | None = None):
        """Revoke one of the connected tenant's own keys (tenant-admin, CLOACI-T-0784)."""
        return _unwrap(
            revoke_tenant_key.sync_detailed(
                self.tenant_segment(tenant), key_id, client=self._gen
            )
        )

    def update_tenant_key(
        self, key_id: str, max_priority: int | None, tenant: str | None = None
    ):
        """Set (0 to 10) or clear (`None`) the highest priority a key of the
        tenant may set (tenant-admin, CLOACINA-T-1123)."""
        body = UpdateKeyRequest(max_priority=max_priority)
        return _unwrap(
            update_tenant_key.sync_detailed(
                self.tenant_segment(tenant), key_id, client=self._gen, body=body
            )
        )

    def create_ws_ticket(self):
        return _unwrap(create_ws_ticket.sync_detailed(client=self._gen))

    # ---- session / local auth (CLOACI-T-0794/0796/0803) ----

    def local_login(self, username: str, password: str, tenant: str | None = None):
        """Username/password login — returns a minted bearer key."""
        body = LocalLoginRequest(
            username=username,
            password=password,
            tenant=tenant if tenant is not None else UNSET,
        )
        return _unwrap(local_login.sync_detailed(client=self._gen, body=body))

    def auth_methods(self):
        """The sign-in methods of the UI connect page, in the order of its tabs."""
        return _unwrap(auth_methods.sync_detailed(client=self._gen))

    def refresh(self):
        """Silently re-mint the current short-TTL key before it expires."""
        return _unwrap(refresh.sync_detailed(client=self._gen))

    def memberships(self):
        """Re-mint the keys of the caller's OIDC login: one for each tenant it maps to now."""
        return _unwrap(memberships.sync_detailed(client=self._gen))

    def logout(self):
        """Revoke the current key and end its login (each tenant's key of an OIDC login)."""
        return _unwrap(logout.sync_detailed(client=self._gen))

    def whoami(self):
        """The current key's tenant + role + admin flag."""
        return _unwrap(whoami.sync_detailed(client=self._gen))

    # ---- local accounts: tenant-admin management (CLOACI-T-0797) ----

    def list_accounts(self, tenant: str | None = None):
        return _unwrap(
            list_accounts.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def create_account(
        self, username: str, password: str, role: str = "read", tenant: str | None = None
    ):
        body = CreateAccountRequest(username=username, password=password, role=role)
        return _unwrap(
            create_account.sync_detailed(
                self.tenant_segment(tenant), client=self._gen, body=body
            )
        )

    def disable_account(self, account_id: str, tenant: str | None = None):
        return _unwrap(
            disable_account.sync_detailed(
                self.tenant_segment(tenant), account_id, client=self._gen
            )
        )

    def reset_password(self, account_id: str, password: str, tenant: str | None = None):
        body = ResetPasswordRequest(password=password)
        return _unwrap(
            reset_password.sync_detailed(
                self.tenant_segment(tenant), account_id, client=self._gen, body=body
            )
        )

    # ---- tenants ----

    def create_tenant(
        self,
        name: str,
        *,
        description: str | None = None,
        password: str | None = None,
    ):
        body = CreateTenantRequest(
            name=name,
            description=description if description is not None else UNSET,
            password=password if password is not None else UNSET,
        )
        return _unwrap(create_tenant.sync_detailed(client=self._gen, body=body))

    def list_tenants(self):
        return _unwrap(list_tenants.sync_detailed(client=self._gen))

    def remove_tenant(self, schema_name: str):
        return _unwrap(remove_tenant.sync_detailed(schema_name, client=self._gen))

    # ---- audit record (CLOACINA-T-1024) ----

    def list_audit(
        self,
        *,
        tenant: str | None = None,
        action: str | None = None,
        actor: str | None = None,
        since: str | None = None,
        until: str | None = None,
        limit: int | None = None,
        cursor: int | None = None,
    ):
        """Audit rows of every tenant and of platform actions, newest first
        (platform admin key). ``tenant`` narrows to one tenant. Pass a page's
        ``next_cursor`` as ``cursor`` to read the next page."""
        return _unwrap(
            list_audit.sync_detailed(
                client=self._gen,
                tenant=tenant if tenant is not None else UNSET,
                action=action if action is not None else UNSET,
                actor=actor if actor is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                cursor=cursor if cursor is not None else UNSET,
            )
        )

    def list_tenant_audit(
        self,
        *,
        action: str | None = None,
        actor: str | None = None,
        since: str | None = None,
        until: str | None = None,
        limit: int | None = None,
        cursor: int | None = None,
        tenant: str | None = None,
    ):
        """Audit rows of one tenant, newest first (tenant admin key).
        ``tenant`` picks the tenant of the path; default is the client's."""
        return _unwrap(
            list_tenant_audit.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                action=action if action is not None else UNSET,
                actor=actor if actor is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                cursor=cursor if cursor is not None else UNSET,
            )
        )

    # ---- secrets (CLOACI-I-0133 / T-0862) ----
    #
    # Reads return metadata only — never a plaintext or ciphertext value.

    def list_secrets(self, tenant: str | None = None):
        """List the tenant's secret metadata (names + timestamps, no values)."""
        return _unwrap(
            list_secrets.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def create_secret(
        self, name: str, fields: dict[str, str], tenant: str | None = None
    ):
        """Create a secret from a `{field: value}` map. Returns metadata only."""
        body = CreateSecretRequest(
            name=name, fields=CreateSecretRequestFields.from_dict(fields)
        )
        return _unwrap(
            create_secret.sync_detailed(
                self.tenant_segment(tenant), client=self._gen, body=body
            )
        )

    def get_secret(self, name: str, tenant: str | None = None):
        """One secret's metadata. Never returns a value."""
        return _unwrap(
            get_secret.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    def rotate_secret(
        self, name: str, fields: dict[str, str], tenant: str | None = None
    ):
        """Rotate a secret's field map in place. Returns metadata only."""
        body = RotateSecretRequest(fields=RotateSecretRequestFields.from_dict(fields))
        return _unwrap(
            rotate_secret.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen, body=body
            )
        )

    def delete_secret(self, name: str, tenant: str | None = None):
        """Delete a secret."""
        return _unwrap(
            delete_secret.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    # ---- trusted keys of package signing ----
    #
    # The keys a tenant trusts. A tenant admin manages its own tenant's keys;
    # a platform admin names the tenant.

    def list_trusted_keys(self, tenant: str | None = None):
        """List the tenant's trusted keys. A revoked key stays in the list."""
        return _unwrap(
            list_trusted_keys.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def add_trusted_key(
        self,
        *,
        public_key_pem: str | None = None,
        public_key: str | None = None,
        name: str | None = None,
        tenant: str | None = None,
    ):
        """Add an Ed25519 public key to the tenant's trusted keys.

        Give the key as PEM (`public_key_pem`) or as the raw 32 bytes in
        hexadecimal (`public_key`): exactly one of the two.
        """
        body = AddTrustedKeyRequest(
            name=UNSET if name is None else name,
            public_key=UNSET if public_key is None else public_key,
            public_key_pem=UNSET if public_key_pem is None else public_key_pem,
        )
        return _unwrap(
            add_trusted_key.sync_detailed(
                self.tenant_segment(tenant), client=self._gen, body=body
            )
        )

    def revoke_trusted_key(self, key_id: str, tenant: str | None = None):
        """Revoke a trusted key of the tenant, by its id."""
        return _unwrap(
            revoke_trusted_key.sync_detailed(
                self.tenant_segment(tenant), key_id, client=self._gen
            )
        )

    # ---- workflows ----

    def upload_workflow(
        self,
        package: bytes,
        tenant: str | None = None,
        signature: str | None = None,
    ):
        """Upload a ``.cloacina`` package.

        ``signature`` is the detached signature of the package: the JSON text
        of the ``.sig`` file that ``cloacinactl package pack --sign`` writes
        (Ed25519 over the SHA-256 of the package). It is sent as the
        ``signature`` field of the upload. A server that requires signed
        packages refuses an upload without it (``signature_required``).
        """
        import io

        body = PackageUploadForm(
            file=File(payload=io.BytesIO(package), file_name="package.cloacina")
        )
        if signature is not None:
            body.signature = signature
        return _unwrap(
            upload_workflow.sync_detailed(
                self.tenant_segment(tenant), client=self._gen, body=body
            )
        )

    def list_workflows(self, tenant: str | None = None):
        return _unwrap(
            list_workflows.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def get_workflow(self, name: str, tenant: str | None = None):
        return _unwrap(
            get_workflow.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    def delete_workflow(self, name: str, version: str, tenant: str | None = None):
        return _unwrap(
            delete_workflow.sync_detailed(
                self.tenant_segment(tenant), name, version, client=self._gen
            )
        )

    def list_workflow_versions(self, name: str, tenant: str | None = None):
        """Every stored version of a package, newest upload first.

        ``name`` is the package name. Raises a 404 ``CloacinaApiError`` when
        the package has no version.
        """
        return _unwrap(
            list_workflow_versions.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    def get_workflow_version(
        self, name: str, version: str, tenant: str | None = None
    ):
        """The workflow detail of one version of a package, in service or not.

        Raises a 404 ``CloacinaApiError`` for an unknown version.
        """
        return _unwrap(
            get_workflow_version.sync_detailed(
                self.tenant_segment(tenant), name, version, client=self._gen
            )
        )

    def activate_workflow_version(
        self, name: str, version: str, tenant: str | None = None
    ):
        """Make an earlier built version of a package the active one.

        No rebuild. Raises a 404 ``CloacinaApiError`` for an unknown version
        and a 409 for a version with no successful build.
        """
        return _unwrap(
            activate_workflow_version.sync_detailed(
                self.tenant_segment(tenant), name, version, client=self._gen
            )
        )

    # ---- triggers ----

    def list_triggers(
        self,
        *,
        limit: int | None = None,
        offset: int | None = None,
        tenant: str | None = None,
    ):
        return _unwrap(
            list_triggers.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                limit=limit if limit is not None else UNSET,
                offset=offset if offset is not None else UNSET,
            )
        )

    def get_trigger(self, name: str, tenant: str | None = None):
        """One schedule and its recent executions. ``name`` is a schedule id,
        which no other schedule shares, or a trigger name or workflow name."""
        return _unwrap(
            get_trigger.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    # ---- workflow instances (CLOACI-T-0894) ----

    def create_instance(
        self,
        workflow: str,
        instance_name: str,
        *,
        params: dict | None = None,
        cron: str | None = None,
        timezone: str | None = None,
        enabled: bool | None = None,
        tenant: str | None = None,
    ):
        """Create a named, param-bound instance of ``workflow``.

        Omit ``cron`` to create an unscheduled binding that never fires on its
        own — a durable set of bound params you can inspect and delete.
        """
        body = CreateInstanceRequest(
            instance_name=instance_name,
            params=params if params is not None else UNSET,
            cron=cron if cron is not None else UNSET,
            timezone=timezone if timezone is not None else UNSET,
            enabled=enabled if enabled is not None else UNSET,
        )
        return _unwrap(
            create_instance.sync_detailed(
                self.tenant_segment(tenant),
                workflow,
                client=self._gen,
                body=body,
            )
        )

    def list_instances(
        self,
        workflow: str,
        *,
        limit: int | None = None,
        offset: int | None = None,
        tenant: str | None = None,
    ):
        return _unwrap(
            list_instances.sync_detailed(
                self.tenant_segment(tenant),
                workflow,
                client=self._gen,
                limit=limit if limit is not None else UNSET,
                offset=offset if offset is not None else UNSET,
            )
        )

    def get_instance(self, workflow: str, instance: str, tenant: str | None = None):
        return _unwrap(
            get_instance.sync_detailed(
                self.tenant_segment(tenant), workflow, instance, client=self._gen
            )
        )

    def delete_instance(self, workflow: str, instance: str, tenant: str | None = None):
        return _unwrap(
            delete_instance.sync_detailed(
                self.tenant_segment(tenant), workflow, instance, client=self._gen
            )
        )

    # ---- backfills (CLOACINA-T-1020) ----

    def create_backfill(
        self,
        workflow: str,
        start: str,
        end: str,
        *,
        cron: str | None = None,
        timezone: str | None = None,
        max_active_runs: int | None = None,
        params: dict | None = None,
        tenant: str | None = None,
    ):
        """Create a backfill of ``workflow``.

        One run for each fire time of the cron expression from ``start`` to
        ``end`` (RFC 3339 timestamps, both included), oldest first, with its
        own limit on active runs. Omit ``cron`` to use the cron schedule of
        the workflow, when it has exactly one.
        """
        body = CreateBackfillRequest(
            start=start,
            end=end,
            cron=cron if cron is not None else UNSET,
            timezone=timezone if timezone is not None else UNSET,
            max_active_runs=max_active_runs if max_active_runs is not None else UNSET,
            params=params if params is not None else UNSET,
        )
        return _unwrap(
            create_backfill.sync_detailed(
                self.tenant_segment(tenant),
                workflow,
                client=self._gen,
                body=body,
            )
        )

    def list_backfills(
        self,
        workflow: str,
        *,
        limit: int | None = None,
        offset: int | None = None,
        tenant: str | None = None,
    ):
        """The backfills of ``workflow``, newest first, each with its progress."""
        return _unwrap(
            list_backfills.sync_detailed(
                self.tenant_segment(tenant),
                workflow,
                client=self._gen,
                limit=limit if limit is not None else UNSET,
                offset=offset if offset is not None else UNSET,
            )
        )

    def get_backfill(self, workflow: str, backfill_id: str, tenant: str | None = None):
        """One backfill, with its progress and its failed intervals."""
        return _unwrap(
            get_backfill.sync_detailed(
                self.tenant_segment(tenant), workflow, backfill_id, client=self._gen
            )
        )

    def cancel_backfill(
        self, workflow: str, backfill_id: str, tenant: str | None = None
    ):
        """Stop a backfill: no new interval gets a run, active runs end on
        their own."""
        return _unwrap(
            cancel_backfill.sync_detailed(
                self.tenant_segment(tenant), workflow, backfill_id, client=self._gen
            )
        )

    def retry_backfill(
        self,
        workflow: str,
        backfill_id: str,
        *,
        max_active_runs: int | None = None,
        tenant: str | None = None,
    ):
        """Create a new backfill from the failed intervals of ``backfill_id``."""
        body = RetryBackfillRequest(
            max_active_runs=max_active_runs if max_active_runs is not None else UNSET,
        )
        return _unwrap(
            retry_backfill.sync_detailed(
                self.tenant_segment(tenant),
                workflow,
                backfill_id,
                client=self._gen,
                body=body,
            )
        )

    # ---- executions ----

    def execute_workflow(
        self,
        name: str,
        context: dict[str, Any] | None = None,
        tenant: str | None = None,
    ):
        body = ExecuteRequest(context=_context(context))
        return _unwrap(
            execute_workflow.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen, body=body
            )
        )

    def list_executions(
        self,
        *,
        status: str | None = None,
        workflow: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
        id_prefix: str | None = None,
        since: str | None = None,
        until: str | None = None,
        waiting: bool | None = None,
        tenant: str | None = None,
    ):
        return _unwrap(
            list_executions.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                status=status if status is not None else UNSET,
                workflow=workflow if workflow is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                offset=offset if offset is not None else UNSET,
                id_prefix=id_prefix if id_prefix is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                waiting=waiting if waiting is not None else UNSET,
            )
        )

    def iterate_executions(
        self,
        *,
        status: str | None = None,
        workflow: str | None = None,
        page_size: int = 100,
        tenant: str | None = None,
    ) -> Iterator[Any]:
        """Yield executions page by page until a short page arrives."""
        offset = 0
        while True:
            page = self.list_executions(
                status=status,
                workflow=workflow,
                limit=page_size,
                offset=offset,
                tenant=tenant,
            )
            yield from page.items
            if len(page.items) < page_size:
                return
            offset += page_size

    def get_execution(self, exec_id: str, tenant: str | None = None):
        return _unwrap(
            get_execution.sync_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    def cancel_execution(self, exec_id: str, tenant: str | None = None):
        """Cancel a run: its waiting tasks never start and its running tasks
        are told to stop. A run that has ended is left as it is
        (``cancelled`` is ``False``)."""
        return _unwrap(
            cancel_execution.sync_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    def get_execution_events(self, exec_id: str, tenant: str | None = None):
        return _unwrap(
            get_execution_events.sync_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    def get_execution_tasks(self, tenant_id: str, exec_id: str):
        return _unwrap(
            get_execution_tasks.sync_detailed(tenant_id, exec_id, client=self._gen)
        )

    def get_task_output(
        self,
        exec_id: str,
        task_id: str,
        attempt: int | None = None,
        tenant: str | None = None,
    ):
        """The end of what each attempt of a task wrote on stdout and stderr
        (CLOACINA-T-1091), in attempt order; with ``attempt``, of that
        attempt only. Empty for a task whose output was not kept."""
        return _unwrap(
            get_task_output.sync_detailed(
                self.tenant_segment(tenant),
                exec_id,
                task_id,
                client=self._gen,
                attempt=UNSET if attempt is None else attempt,
            )
        )

    def get_execution_context(self, exec_id: str, tenant: str | None = None):
        """The context values of an execution and the context that each
        task returned (CLOACINA-T-1507). The server redacts secret values
        and gives no values for a context over its cap."""
        return _unwrap(
            get_execution_context.sync_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    # ---- computation-graph health ----

    def list_accumulators(self):
        return _unwrap(list_accumulators.sync_detailed(client=self._gen))

    def list_graphs(self):
        return _unwrap(list_graphs.sync_detailed(client=self._gen))

    def get_graph(self, name: str):
        return _unwrap(get_graph.sync_detailed(name, client=self._gen))

    def list_reactors(self):
        return _unwrap(list_reactors.sync_detailed(client=self._gen))

    # ---- reactor operator controls (CLOACI-T-0772) ----

    def fire_reactor(self, name: str, body):
        return _unwrap(fire_reactor.sync_detailed(name, client=self._gen, body=body))

    def list_reactor_fires(self, name: str):
        return _unwrap(list_reactor_fires.sync_detailed(name, client=self._gen))

    def reactor_fire_timeseries(self, name: str):
        return _unwrap(reactor_fire_timeseries.sync_detailed(name, client=self._gen))

    def get_reactor_interface(self, name: str):
        return _unwrap(get_reactor_interface.sync_detailed(name, client=self._gen))

    def get_accumulator_interface(self, name: str):
        return _unwrap(get_accumulator_interface.sync_detailed(name, client=self._gen))

    def inject_accumulator(self, name: str, body):
        return _unwrap(inject_accumulator.sync_detailed(name, client=self._gen, body=body))

    # ---- workflow & trigger pause/resume + source (CLOACI-T-0772) ----

    def pause_workflow(self, name: str, tenant: str | None = None):
        return _unwrap(
            pause_workflow.sync_detailed(self.tenant_segment(tenant), name, client=self._gen)
        )

    def resume_workflow(self, name: str, tenant: str | None = None):
        return _unwrap(
            resume_workflow.sync_detailed(self.tenant_segment(tenant), name, client=self._gen)
        )

    def get_workflow_source(self, name: str, tenant: str | None = None):
        return _unwrap(
            get_workflow_source.sync_detailed(self.tenant_segment(tenant), name, client=self._gen)
        )

    def pause_trigger(self, name: str, tenant: str | None = None):
        return _unwrap(
            pause_trigger.sync_detailed(self.tenant_segment(tenant), name, client=self._gen)
        )

    def resume_trigger(self, name: str, tenant: str | None = None):
        return _unwrap(
            resume_trigger.sync_detailed(self.tenant_segment(tenant), name, client=self._gen)
        )

    def fire_trigger(self, name: str, body, tenant: str | None = None):
        """Manually fire a trigger — fans out to every subscribed workflow."""
        return _unwrap(
            fire_trigger.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen, body=body
            )
        )

    def get_trigger_interface(self, name: str, tenant: str | None = None):
        """A trigger's declared pass-through interface (union of subscribers' params)."""
        return _unwrap(
            get_trigger_interface.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    # ---- agents ----

    def list_agents(self):
        return _unwrap(list_agents.sync_detailed(client=self._gen))

    # ---- agent pools ----

    def list_pools(self, tenant: str | None = None):
        """List the tenant's agent pools. Every tenant has `default`."""
        return _unwrap(
            list_pools.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def get_pool(self, pool: str, tenant: str | None = None):
        """Get one agent pool."""
        return _unwrap(
            get_pool.sync_detailed(self.tenant_segment(tenant), pool, client=self._gen)
        )

    def put_pool(
        self, pool: str, settings: dict[str, Any], tenant: str | None = None
    ):
        """Create an agent pool, or replace its settings as a whole.

        `settings` is the settings object as a dict. Needs a platform-admin key.
        """
        return _unwrap(
            put_pool.sync_detailed(
                self.tenant_segment(tenant),
                pool,
                client=self._gen,
                body=AgentPoolSettings.from_dict(settings),
            )
        )

    def delete_pool(self, pool: str, tenant: str | None = None) -> None:
        """Remove an agent pool (for `default`: clear its settings).

        The server answers 409 while the pool has agents. Needs a
        platform-admin key.
        """
        _unwrap(
            delete_pool.sync_detailed(
                self.tenant_segment(tenant), pool, client=self._gen
            )
        )

    # ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----

    def get_fleet(self, tenant: str | None = None):
        """The tenant's fleet size: the desired count, the live count and the limit."""
        return _unwrap(
            get_fleet.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def provision_agent(self, tenant: str | None = None):
        """Raise the tenant's desired agent count by one.

        The server answers 409 (`at_capacity`) when the count is at the
        limit. Needs a tenant admin key.
        """
        return _unwrap(
            provision.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def deprovision_agent(self, tenant: str | None = None):
        """Lower the tenant's desired agent count by one; not below zero.

        Needs a tenant admin key.
        """
        return _unwrap(
            deprovision.sync_detailed(self.tenant_segment(tenant), client=self._gen)
        )

    def get_tenant_limit(self, tenant: str | None = None):
        """The tenant's agent limit: the default, the exception and the limit that applies."""
        return _unwrap(
            get_tenant_limit.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def set_tenant_limit(self, max_agents: int, tenant: str | None = None):
        """Set the tenant's agent limit, an exception to the default.

        Needs a platform admin key.
        """
        return _unwrap(
            set_tenant_limit.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=SetAgentLimitRequest(max_agents=max_agents),
            )
        )

    def clear_tenant_limit(self, tenant: str | None = None):
        """Clear the tenant's agent limit; the default applies again.

        Needs a platform admin key.
        """
        return _unwrap(
            clear_tenant_limit.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def get_tenant_priority_limit(self, tenant: str | None = None):
        """The best priority that the work of the tenant can have; 0 is no limit."""
        return _unwrap(
            get_tenant_priority_limit.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def set_tenant_priority_limit(self, max_priority: int, tenant: str | None = None):
        """Set the best priority that the work of the tenant can have, 0 to 10.

        Needs a platform admin key.
        """
        return _unwrap(
            set_tenant_priority_limit.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=SetTenantPriorityLimitRequest(max_priority=max_priority),
            )
        )

    def clear_tenant_priority_limit(self, tenant: str | None = None):
        """Clear the priority limit of the tenant.

        Needs a platform admin key.
        """
        return _unwrap(
            clear_tenant_priority_limit.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    # ---- tenant settings ----

    def get_tenant_settings(self, tenant: str | None = None):
        """The settings of the tenant.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            get_tenant_settings.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def update_tenant_settings(
        self,
        refuse_dirty_packages: bool | None = None,
        tenant: str | None = None,
    ):
        """Set the settings that are given; the others keep their value.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            update_tenant_settings.sync_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=_settings_update(refuse_dirty_packages),
            )
        )

    # ---- package sources ----

    def list_package_sources(self, tenant: str | None = None):
        """The package sources of the tenant, with no credential (CLOACINA-T-1483).

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            list_package_sources.sync_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    def set_package_source(
        self,
        name: str,
        kind: str,
        host: str | None = None,
        url: str | None = None,
        token: str | None = None,
        username: str | None = None,
        password: str | None = None,
        private_key: str | None = None,
        known_hosts: str | None = None,
        tenant: str | None = None,
    ):
        """Set the package source `name` of the tenant, or replace each of its fields.

        `kind` is `git_https`, `git_ssh`, `cargo_registry` or `python_index`.
        The answer holds no credential. Needs the tenant's admin key or a
        platform admin key.
        """
        return _unwrap(
            set_package_source.sync_detailed(
                self.tenant_segment(tenant),
                name,
                client=self._gen,
                body=_package_source(
                    kind, host, url, token, username, password, private_key, known_hosts
                ),
            )
        )

    def delete_package_source(self, name: str, tenant: str | None = None):
        """Remove the package source `name` of the tenant.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            delete_package_source.sync_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    # ---- compiler ----

    def compiler_status(self):
        return _unwrap(compiler_status.sync_detailed(client=self._gen))

    def tenants_file_status(self):
        """The state of the tenants file of the server, and each tenant and pool it
        declares (platform admin key, CLOACINA-T-1515)."""
        return _unwrap(get_tenants_file.sync_detailed(client=self._gen))

    def list_packages_needing_new_build(self):
        """The packages of every tenant that need a new publish (platform admin)."""
        return _unwrap(list_packages_needing_new_build.sync_detailed(client=self._gen))


class AsyncClient(_Base):
    """Asynchronous cloacina-server client (httpx + websockets)."""

    # ---- operational ----

    async def health(self) -> Any:
        return _raw_json(await health.asyncio_detailed(client=self._gen))

    # ---- keys ----

    async def create_key(self, name: str, role: str = "read"):
        body = CreateKeyRequest(name=name, role=KeyRole(role))
        return _unwrap(await create_key.asyncio_detailed(client=self._gen, body=body))

    async def list_keys(self):
        return _unwrap(await list_keys.asyncio_detailed(client=self._gen))

    async def revoke_key(self, key_id: str):
        return _unwrap(await revoke_key.asyncio_detailed(key_id, client=self._gen))

    async def create_ws_ticket(self):
        return _unwrap(await create_ws_ticket.asyncio_detailed(client=self._gen))

    # ---- tenants ----

    async def list_tenants(self):
        return _unwrap(await list_tenants.asyncio_detailed(client=self._gen))

    # ---- audit record (CLOACINA-T-1024) ----

    async def list_audit(
        self,
        *,
        tenant: str | None = None,
        action: str | None = None,
        actor: str | None = None,
        since: str | None = None,
        until: str | None = None,
        limit: int | None = None,
        cursor: int | None = None,
    ):
        """Audit rows of every tenant and of platform actions, newest first
        (platform admin key). ``tenant`` narrows to one tenant. Pass a page's
        ``next_cursor`` as ``cursor`` to read the next page."""
        return _unwrap(
            await list_audit.asyncio_detailed(
                client=self._gen,
                tenant=tenant if tenant is not None else UNSET,
                action=action if action is not None else UNSET,
                actor=actor if actor is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                cursor=cursor if cursor is not None else UNSET,
            )
        )

    async def list_tenant_audit(
        self,
        *,
        action: str | None = None,
        actor: str | None = None,
        since: str | None = None,
        until: str | None = None,
        limit: int | None = None,
        cursor: int | None = None,
        tenant: str | None = None,
    ):
        """Audit rows of one tenant, newest first (tenant admin key).
        ``tenant`` picks the tenant of the path; default is the client's."""
        return _unwrap(
            await list_tenant_audit.asyncio_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                action=action if action is not None else UNSET,
                actor=actor if actor is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                cursor=cursor if cursor is not None else UNSET,
            )
        )

    # ---- executions ----

    async def execute_workflow(
        self,
        name: str,
        context: dict[str, Any] | None = None,
        tenant: str | None = None,
    ):
        body = ExecuteRequest(context=_context(context))
        return _unwrap(
            await execute_workflow.asyncio_detailed(
                self.tenant_segment(tenant), name, client=self._gen, body=body
            )
        )

    async def list_executions(
        self,
        *,
        status: str | None = None,
        workflow: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
        id_prefix: str | None = None,
        since: str | None = None,
        until: str | None = None,
        waiting: bool | None = None,
        tenant: str | None = None,
    ):
        return _unwrap(
            await list_executions.asyncio_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                status=status if status is not None else UNSET,
                workflow=workflow if workflow is not None else UNSET,
                limit=limit if limit is not None else UNSET,
                offset=offset if offset is not None else UNSET,
                id_prefix=id_prefix if id_prefix is not None else UNSET,
                since=since if since is not None else UNSET,
                until=until if until is not None else UNSET,
                waiting=waiting if waiting is not None else UNSET,
            )
        )

    async def iterate_executions(
        self,
        *,
        status: str | None = None,
        workflow: str | None = None,
        page_size: int = 100,
        tenant: str | None = None,
    ) -> AsyncIterator[Any]:
        """Async pagination — yields executions until a short page arrives."""
        offset = 0
        while True:
            page = await self.list_executions(
                status=status,
                workflow=workflow,
                limit=page_size,
                offset=offset,
                tenant=tenant,
            )
            for item in page.items:
                yield item
            if len(page.items) < page_size:
                return
            offset += page_size

    async def get_execution(self, exec_id: str, tenant: str | None = None):
        return _unwrap(
            await get_execution.asyncio_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    async def cancel_execution(self, exec_id: str, tenant: str | None = None):
        """Cancel a run; see the sync client's ``cancel_execution``."""
        return _unwrap(
            await cancel_execution.asyncio_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    async def get_execution_events(self, exec_id: str, tenant: str | None = None):
        return _unwrap(
            await get_execution_events.asyncio_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    async def get_execution_tasks(self, tenant_id: str, exec_id: str):
        return _unwrap(
            await get_execution_tasks.asyncio_detailed(
                tenant_id, exec_id, client=self._gen
            )
        )

    async def get_task_output(
        self,
        exec_id: str,
        task_id: str,
        attempt: int | None = None,
        tenant: str | None = None,
    ):
        """The end of what each attempt of a task wrote on stdout and stderr
        (CLOACINA-T-1091), in attempt order; with ``attempt``, of that
        attempt only. Empty for a task whose output was not kept."""
        return _unwrap(
            await get_task_output.asyncio_detailed(
                self.tenant_segment(tenant),
                exec_id,
                task_id,
                client=self._gen,
                attempt=UNSET if attempt is None else attempt,
            )
        )

    async def get_execution_context(self, exec_id: str, tenant: str | None = None):
        """The context values of an execution and the context that each
        task returned (CLOACINA-T-1507). The server redacts secret values
        and gives no values for a context over its cap."""
        return _unwrap(
            await get_execution_context.asyncio_detailed(
                self.tenant_segment(tenant), exec_id, client=self._gen
            )
        )

    # ---- computation-graph health ----

    async def list_reactors(self):
        return _unwrap(await list_reactors.asyncio_detailed(client=self._gen))

    # ---- agents ----

    async def list_agents(self):
        return _unwrap(await list_agents.asyncio_detailed(client=self._gen))

    # ---- agent pools ----

    async def list_pools(self, tenant: str | None = None):
        """List the tenant's agent pools. Every tenant has `default`."""
        return _unwrap(
            await list_pools.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def get_pool(self, pool: str, tenant: str | None = None):
        """Get one agent pool."""
        return _unwrap(
            await get_pool.asyncio_detailed(
                self.tenant_segment(tenant), pool, client=self._gen
            )
        )

    async def put_pool(
        self, pool: str, settings: dict[str, Any], tenant: str | None = None
    ):
        """Create an agent pool, or replace its settings as a whole.

        `settings` is the settings object as a dict. Needs a platform-admin key.
        """
        return _unwrap(
            await put_pool.asyncio_detailed(
                self.tenant_segment(tenant),
                pool,
                client=self._gen,
                body=AgentPoolSettings.from_dict(settings),
            )
        )

    async def delete_pool(self, pool: str, tenant: str | None = None) -> None:
        """Remove an agent pool (for `default`: clear its settings).

        The server answers 409 while the pool has agents. Needs a
        platform-admin key.
        """
        _unwrap(
            await delete_pool.asyncio_detailed(
                self.tenant_segment(tenant), pool, client=self._gen
            )
        )

    # ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----

    async def get_fleet(self, tenant: str | None = None):
        """The tenant's fleet size: the desired count, the live count and the limit."""
        return _unwrap(
            await get_fleet.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def provision_agent(self, tenant: str | None = None):
        """Raise the tenant's desired agent count by one.

        The server answers 409 (`at_capacity`) when the count is at the
        limit. Needs a tenant admin key.
        """
        return _unwrap(
            await provision.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def deprovision_agent(self, tenant: str | None = None):
        """Lower the tenant's desired agent count by one; not below zero.

        Needs a tenant admin key.
        """
        return _unwrap(
            await deprovision.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def get_tenant_limit(self, tenant: str | None = None):
        """The tenant's agent limit: the default, the exception and the limit that applies."""
        return _unwrap(
            await get_tenant_limit.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def set_tenant_limit(self, max_agents: int, tenant: str | None = None):
        """Set the tenant's agent limit, an exception to the default.

        Needs a platform admin key.
        """
        return _unwrap(
            await set_tenant_limit.asyncio_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=SetAgentLimitRequest(max_agents=max_agents),
            )
        )

    async def clear_tenant_limit(self, tenant: str | None = None):
        """Clear the tenant's agent limit; the default applies again.

        Needs a platform admin key.
        """
        return _unwrap(
            await clear_tenant_limit.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def get_tenant_priority_limit(self, tenant: str | None = None):
        """The best priority that the work of the tenant can have; 0 is no limit."""
        return _unwrap(
            await get_tenant_priority_limit.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def set_tenant_priority_limit(self, max_priority: int, tenant: str | None = None):
        """Set the best priority that the work of the tenant can have, 0 to 10.

        Needs a platform admin key.
        """
        return _unwrap(
            await set_tenant_priority_limit.asyncio_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=SetTenantPriorityLimitRequest(max_priority=max_priority),
            )
        )

    async def clear_tenant_priority_limit(self, tenant: str | None = None):
        """Clear the priority limit of the tenant.

        Needs a platform admin key.
        """
        return _unwrap(
            await clear_tenant_priority_limit.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    # ---- tenant settings ----

    async def get_tenant_settings(self, tenant: str | None = None):
        """The settings of the tenant.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            await get_tenant_settings.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def update_tenant_settings(
        self,
        refuse_dirty_packages: bool | None = None,
        tenant: str | None = None,
    ):
        """Set the settings that are given; the others keep their value.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            await update_tenant_settings.asyncio_detailed(
                self.tenant_segment(tenant),
                client=self._gen,
                body=_settings_update(refuse_dirty_packages),
            )
        )

    # ---- package sources ----

    async def list_package_sources(self, tenant: str | None = None):
        """The package sources of the tenant, with no credential (CLOACINA-T-1483).

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            await list_package_sources.asyncio_detailed(
                self.tenant_segment(tenant), client=self._gen
            )
        )

    async def set_package_source(
        self,
        name: str,
        kind: str,
        host: str | None = None,
        url: str | None = None,
        token: str | None = None,
        username: str | None = None,
        password: str | None = None,
        private_key: str | None = None,
        known_hosts: str | None = None,
        tenant: str | None = None,
    ):
        """Set the package source `name` of the tenant, or replace each of its fields.

        `kind` is `git_https`, `git_ssh`, `cargo_registry` or `python_index`.
        The answer holds no credential. Needs the tenant's admin key or a
        platform admin key.
        """
        return _unwrap(
            await set_package_source.asyncio_detailed(
                self.tenant_segment(tenant),
                name,
                client=self._gen,
                body=_package_source(
                    kind, host, url, token, username, password, private_key, known_hosts
                ),
            )
        )

    async def delete_package_source(self, name: str, tenant: str | None = None):
        """Remove the package source `name` of the tenant.

        Needs the tenant's admin key or a platform admin key.
        """
        return _unwrap(
            await delete_package_source.asyncio_detailed(
                self.tenant_segment(tenant), name, client=self._gen
            )
        )

    # ---- compiler ----

    async def compiler_status(self):
        return _unwrap(await compiler_status.asyncio_detailed(client=self._gen))

    async def tenants_file_status(self):
        """The state of the tenants file of the server, and each tenant and pool it
        declares (platform admin key, CLOACINA-T-1515)."""
        return _unwrap(await get_tenants_file.asyncio_detailed(client=self._gen))

    async def list_packages_needing_new_build(self):
        """The packages of every tenant that need a new publish (platform admin)."""
        return _unwrap(
            await list_packages_needing_new_build.asyncio_detailed(client=self._gen)
        )

    # ---- WebSocket (substrate delivery) ----

    def subscribe_delivery(self, recipient: str, **options: Any):
        """At-least-once delivery stream — see :mod:`cloacina_client._ws`."""
        from . import _ws

        return _ws.subscribe_delivery(self, recipient, **options)

    def follow_execution_events(self, execution_id: str, **options: Any):
        """Stream one execution's JSON events (recipient
        ``exec_events:<execution_id>`` — the same stream
        ``cloacinactl execution follow`` renders)."""
        from . import _ws

        return _ws.follow_execution_events(self, execution_id, **options)
