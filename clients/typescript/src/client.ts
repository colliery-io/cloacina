/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

import createClient, { type Client as FetchClient } from "openapi-fetch";
import type { components, paths } from "../generated/types.js";

/** All wire schemas from the OpenAPI document. */
export type schemas = components["schemas"];

export type ErrorBody = schemas["ErrorBody"];

/** Query string for execution listing (status/workflow filters + paging). */
export type ListExecutionsQuery = NonNullable<
  paths["/v1/tenants/{tenant_id}/executions"]["get"]["parameters"]["query"]
>;

/** Query string for trigger listing (paging). */
export type ListTriggersQuery = NonNullable<
  paths["/v1/tenants/{tenant_id}/triggers"]["get"]["parameters"]["query"]
>;

/** Query string for workflow-instance listing (paging) — CLOACI-T-0894. */
export type ListInstancesQuery = NonNullable<
  paths["/v1/tenants/{tenant_id}/workflows/{name}/instances"]["get"]["parameters"]["query"]
>;

/** Query string for the backfill list (paging) — CLOACINA-T-1020. */
export type ListBackfillsQuery = NonNullable<
  paths["/v1/tenants/{tenant_id}/workflows/{name}/backfills"]["get"]["parameters"]["query"]
>;

// ---- audit record (CLOACINA-T-1024) ----

/** Query string for the audit record: filters, page size and cursor. */
export type ListAuditQuery = NonNullable<
  paths["/v1/audit"]["get"]["parameters"]["query"]
>;

/** A page of audit rows, newest first, with the cursor of the next page. */
export type AuditListResponse = schemas["AuditListResponse"];

/** One audit row: who did what, when, in which tenant. */
export type AuditEvent = schemas["AuditEventInfo"];

// ---- secrets (CLOACI-I-0133 / T-0862) ----
//
// Aliases of the generated wire schemas, kept under the names the UI already
// imports. Metadata-only: a read NEVER carries a value.

/** Metadata view of a secret — names + timestamps only, never a value. */
export type SecretMetadata = schemas["SecretMetadataResponse"];

/** Create body: name + the `{field: value}` map (values are write-only). */
export type CreateSecretBody = schemas["CreateSecretRequest"];

/** Rotate body: the new `{field: value}` map (values are write-only). */
export type RotateSecretBody = schemas["RotateSecretRequest"];

/** `{items, total}` envelope for the secret metadata list. */
export type SecretListResponse = schemas["ListResponse_SecretMetadataResponse"];

// ---- trusted keys of package signing ----

/** One trusted key of a tenant: id, fingerprint, name, and whether it is revoked. */
export type TrustedKey = schemas["TrustedKeySummary"];

/** Add body: the public key as PEM or as hex (exactly one), and an optional name. */
export type AddTrustedKeyBody = schemas["AddTrustedKeyRequest"];

/** `{items, total}` envelope for the trusted key list. */
export type TrustedKeyListResponse = schemas["ListResponse_TrustedKeySummary"];

/** Error thrown by the ergonomic helpers when the server returns non-2xx. */
export class CloacinaApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, body: ErrorBody | undefined) {
    super(body?.error ?? `HTTP ${status}`);
    this.name = "CloacinaApiError";
    this.status = status;
    this.code = body?.code ?? "unknown";
  }
}

export interface CloacinaClientOptions {
  /** Server base URL, e.g. `http://localhost:8080`. */
  baseUrl: string;
  /**
   * API key, sent as `Authorization: Bearer <key>` on every request.
   *
   * Auth note (v1, deliberate): the API key in a browser context is the
   * accepted auth story for first-party admin UIs only. Browser-grade auth
   * (sessions/OIDC) is a future-initiative concern — do not embed keys in
   * pages served to untrusted users.
   */
  apiKey?: string;
  /** Default tenant for the tenant-scoped helpers. */
  tenant?: string;
  /** Custom fetch implementation (defaults to global fetch). */
  fetch?: typeof globalThis.fetch;
}

function unwrap<T>(result: {
  data?: T;
  error?: ErrorBody;
  response: Response;
}): T {
  if (result.error !== undefined || !result.response.ok) {
    throw new CloacinaApiError(result.response.status, result.error);
  }
  return result.data as T;
}

/**
 * Ergonomic client for the cloacina-server REST API.
 *
 * The typed low-level client (`openapi-fetch`) is exposed as `.api` for
 * anything the helpers don't cover; helpers exist for every documented
 * endpoint and throw {@link CloacinaApiError} on non-2xx responses.
 */
export class CloacinaClient {
  /** Typed low-level client — `client.api.GET("/v1/tenants", ...)`. */
  readonly api: FetchClient<paths>;
  readonly baseUrl: string;
  readonly tenant?: string;
  readonly #apiKey?: string;

  constructor(options: CloacinaClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.tenant = options.tenant;
    this.#apiKey = options.apiKey;
    this.api = createClient<paths>({
      baseUrl: this.baseUrl,
      fetch: options.fetch,
    });
    if (options.apiKey !== undefined) {
      const key = options.apiKey;
      this.api.use({
        onRequest({ request }) {
          request.headers.set("authorization", `Bearer ${key}`);
          return request;
        },
      });
    }
  }

  /** Scoped copy of this client with a different default tenant. */
  withTenant(tenant: string): CloacinaClient {
    return new CloacinaClient({
      baseUrl: this.baseUrl,
      apiKey: this.#apiKey,
      tenant,
    });
  }

  #tenant(override?: string): string {
    const t = override ?? this.tenant;
    if (t === undefined) {
      throw new Error(
        "tenant required: pass one to the call or set `tenant` on the client",
      );
    }
    return t;
  }

  // ---- operational ----

  async health(): Promise<unknown> {
    return unwrap(await this.api.GET("/health"));
  }

  async ready(): Promise<Response> {
    // /ready intentionally returns 503 when not ready; expose the raw
    // response so callers can branch on status without exceptions.
    const { response } = await this.api.GET("/ready");
    return response;
  }

  // ---- keys ----

  async createKey(
    body: schemas["CreateKeyRequest"],
  ): Promise<schemas["KeyCreatedResponse"]> {
    return unwrap(await this.api.POST("/v1/auth/keys", { body }));
  }

  async listKeys(): Promise<schemas["ListResponse_KeyInfo"]> {
    return unwrap(await this.api.GET("/v1/auth/keys"));
  }

  async revokeKey(keyId: string): Promise<schemas["KeyRevokedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/auth/keys/{key_id}", {
        params: { path: { key_id: keyId } },
      }),
    );
  }

  async createTenantKey(
    body: schemas["CreateKeyRequest"],
    tenant?: string,
  ): Promise<schemas["KeyCreatedResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/keys", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body,
      }),
    );
  }

  /** CLOACI-T-0784: list the connected tenant's own keys (tenant-admin). */
  async listTenantKeys(tenant?: string): Promise<schemas["ListResponse_KeyInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/keys", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /** CLOACI-T-0784: revoke one of the connected tenant's own keys (tenant-admin). */
  async revokeTenantKey(
    keyId: string,
    tenant?: string,
  ): Promise<schemas["KeyRevokedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/keys/{key_id}", {
        params: { path: { tenant_id: this.#tenant(tenant), key_id: keyId } },
      }),
    );
  }

  /** Set (0 to 10) or clear (`null`) the highest priority a key of the
   * tenant may set (CLOACINA-T-1123). */
  async updateTenantKey(
    keyId: string,
    maxPriority: number | null,
    tenant?: string,
  ): Promise<schemas["KeyInfo"]> {
    return unwrap(
      await this.api.PATCH("/v1/tenants/{tenant_id}/keys/{key_id}", {
        params: { path: { tenant_id: this.#tenant(tenant), key_id: keyId } },
        body: { max_priority: maxPriority },
      }),
    );
  }

  /** Mint a single-use, short-lived WebSocket ticket. */
  async createWsTicket(): Promise<schemas["WsTicketResponse"]> {
    return unwrap(await this.api.POST("/v1/auth/ws-ticket"));
  }

  // ---- session / local auth (CLOACI-T-0796/0794) ----

  /** Self-managed username/password login — returns a minted bearer key. */
  async localLogin(
    body: schemas["LocalLoginRequest"],
  ): Promise<schemas["LocalLoginResponse"]> {
    return unwrap(await this.api.POST("/v1/auth/local/login", { body }));
  }

  /** The sign-in methods of the UI connect page, in the order of its tabs. Needs no key. */
  async authMethods(): Promise<schemas["AuthMethodsResponse"]> {
    return unwrap(await this.api.GET("/v1/auth/methods"));
  }

  /** Silently re-mint the current short-TTL key before it expires. */
  async refresh(): Promise<schemas["LocalLoginResponse"]> {
    return unwrap(await this.api.POST("/v1/auth/refresh"));
  }

  /** Re-mint the keys of the caller's OIDC login: one for each tenant it maps to now. */
  async memberships(): Promise<schemas["OidcMembership"][]> {
    return unwrap(await this.api.POST("/v1/auth/memberships"));
  }

  /** Revoke the current key and end its login (each tenant's key of an OIDC login). */
  async logout(): Promise<schemas["LogoutResponse"]> {
    return unwrap(await this.api.POST("/v1/auth/logout"));
  }

  /** The current key's tenant + role + admin flag — used to gate UI controls. */
  async whoami(): Promise<schemas["WhoamiResponse"]> {
    return unwrap(await this.api.GET("/v1/auth/whoami"));
  }

  // ---- local accounts: tenant-admin management (CLOACI-T-0797) ----

  async listAccounts(
    tenant?: string,
  ): Promise<schemas["ListResponse_AccountInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/accounts", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  async createAccount(
    body: schemas["CreateAccountRequest"],
    tenant?: string,
  ): Promise<schemas["AccountInfo"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/accounts", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body,
      }),
    );
  }

  async disableAccount(
    accountId: string,
    tenant?: string,
  ): Promise<schemas["AccountActionResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/accounts/{account_id}", {
        params: {
          path: { tenant_id: this.#tenant(tenant), account_id: accountId },
        },
      }),
    );
  }

  async resetAccountPassword(
    accountId: string,
    body: schemas["ResetPasswordRequest"],
    tenant?: string,
  ): Promise<schemas["AccountActionResponse"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/accounts/{account_id}/password",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), account_id: accountId },
          },
          body,
        },
      ),
    );
  }

  // ---- secrets (CLOACI-I-0133 / T-0862) ----
  //
  // Reads return metadata ONLY — never a plaintext or ciphertext value.

  /** List secret metadata for the tenant. Never returns values. */
  async listSecrets(tenant?: string): Promise<SecretListResponse> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/secrets", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /** One secret's metadata. Never returns a value. */
  async getSecret(name: string, tenant?: string): Promise<SecretMetadata> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/secrets/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  /** Create a secret from a `{field: value}` map. Returns metadata only. */
  async createSecret(
    body: CreateSecretBody,
    tenant?: string,
  ): Promise<SecretMetadata> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/secrets", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body,
      }),
    );
  }

  /** Rotate a secret's values in place. Returns metadata only. */
  async rotateSecret(
    name: string,
    body: RotateSecretBody,
    tenant?: string,
  ): Promise<SecretMetadata> {
    return unwrap(
      await this.api.PUT("/v1/tenants/{tenant_id}/secrets/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
        body,
      }),
    );
  }

  /** Delete a secret. */
  async deleteSecret(
    name: string,
    tenant?: string,
  ): Promise<schemas["SecretDeletedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/secrets/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  // ---- trusted keys of package signing ----
  //
  // The keys a tenant trusts. A tenant admin manages its own tenant's keys;
  // a platform admin names the tenant.

  /** List the tenant's trusted keys. A revoked key stays in the list. */
  async listTrustedKeys(tenant?: string): Promise<TrustedKeyListResponse> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/trusted-keys", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /** Add an Ed25519 public key (PEM, or the raw key as hex) to the tenant's trusted keys. */
  async addTrustedKey(
    body: AddTrustedKeyBody,
    tenant?: string,
  ): Promise<TrustedKey> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/trusted-keys", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body,
      }),
    );
  }

  /** Revoke a trusted key of the tenant, by its id. */
  async revokeTrustedKey(
    keyId: string,
    tenant?: string,
  ): Promise<schemas["TrustedKeyRevokedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/trusted-keys/{key_id}", {
        params: { path: { tenant_id: this.#tenant(tenant), key_id: keyId } },
      }),
    );
  }

  // ---- tenants ----

  async createTenant(
    body: schemas["CreateTenantRequest"],
  ): Promise<schemas["TenantCreatedResponse"]> {
    return unwrap(await this.api.POST("/v1/tenants", { body }));
  }

  async listTenants(): Promise<schemas["ListResponse_TenantSummary"]> {
    return unwrap(await this.api.GET("/v1/tenants"));
  }

  async removeTenant(
    schemaName: string,
  ): Promise<schemas["TenantRemovedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{schema_name}", {
        params: { path: { schema_name: schemaName } },
      }),
    );
  }

  // ---- audit record (CLOACINA-T-1024) ----

  /**
   * Audit rows of every tenant and of platform actions, newest first
   * (platform admin key). `query.tenant` narrows to one tenant. Pass a
   * page's `next_cursor` as `query.cursor` to read the next page.
   */
  async listAudit(query?: ListAuditQuery): Promise<AuditListResponse> {
    return unwrap(
      await this.api.GET("/v1/audit", {
        params: { query: query as never },
      }),
    );
  }

  /** Audit rows of one tenant, newest first (tenant admin key). */
  async listTenantAudit(
    query?: Omit<ListAuditQuery, "tenant">,
    tenant?: string,
  ): Promise<AuditListResponse> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/audit", {
        params: {
          path: { tenant_id: this.#tenant(tenant) },
          query: query as never,
        },
      }),
    );
  }

  // ---- workflows ----

  /**
   * Upload a `.cloacina` package (multipart). `pkg` may be a Blob/File or
   * raw bytes.
   *
   * `signature` is the detached signature of the package: the JSON text of
   * the `.sig` file that `cloacinactl package pack --sign` writes (Ed25519
   * over the SHA-256 of the package). It is sent as the `signature` field. A
   * server that requires signed packages refuses an upload without it
   * (`signature_required`).
   */
  async uploadWorkflow(
    pkg: Blob | Uint8Array,
    tenant?: string,
    signature?: string,
  ): Promise<schemas["WorkflowUploadedResponse"]> {
    const blob =
      pkg instanceof Blob
        ? pkg
        : new Blob([pkg as unknown as BlobPart], {
            type: "application/octet-stream",
          });
    const form = new FormData();
    form.set("file", blob, "package.cloacina");
    if (signature !== undefined) {
      form.set("signature", signature);
    }
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/workflows", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        // openapi-fetch serializes plain objects as JSON; hand it FormData
        // through bodySerializer so the browser/undici sets the multipart
        // boundary itself.
        body: form as never,
        bodySerializer: (b: unknown) => b as FormData,
      }),
    );
  }

  async listWorkflows(
    tenant?: string,
  ): Promise<schemas["TenantListResponse_WorkflowSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  async getWorkflow(
    name: string,
    tenant?: string,
  ): Promise<schemas["WorkflowDetail"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  async deleteWorkflow(
    name: string,
    version: string,
    tenant?: string,
  ): Promise<schemas["WorkflowDeletedResponse"]> {
    return unwrap(
      await this.api.DELETE(
        "/v1/tenants/{tenant_id}/workflows/{name}/{version}",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name, version },
          },
        },
      ),
    );
  }

  /**
   * Every stored version of a package, newest upload first
   * (CLOACINA-T-1018). `name` is the package name. Rejects with a 404 when
   * the package has no version.
   */
  async listWorkflowVersions(
    name: string,
    tenant?: string,
  ): Promise<schemas["TenantListResponse_WorkflowVersionSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows/{name}/versions", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  /**
   * The workflow detail of one version of a package, in service or not
   * (CLOACINA-T-1576). Rejects with a 404 for an unknown version.
   */
  async getWorkflowVersion(
    name: string,
    version: string,
    tenant?: string,
  ): Promise<schemas["WorkflowDetail"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name, version },
          },
        },
      ),
    );
  }

  /**
   * Make an earlier built version of a package the active one, with no
   * rebuild (CLOACINA-T-1018). Rejects with a 404 for an unknown version and
   * a 409 for a version with no successful build.
   */
  async activateWorkflowVersion(
    name: string,
    version: string,
    tenant?: string,
  ): Promise<schemas["WorkflowVersionActivatedResponse"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name, version },
          },
        },
      ),
    );
  }

  // ---- triggers ----

  async listTriggers(
    query?: ListTriggersQuery,
    tenant?: string,
  ): Promise<schemas["TenantListResponse_TriggerScheduleSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/triggers", {
        params: {
          path: { tenant_id: this.#tenant(tenant) },
          query: query as never,
        },
      }),
    );
  }

  /**
   * One schedule and its recent executions. `name` is a schedule id, which no
   * other schedule shares, or a trigger name or workflow name.
   */
  async getTrigger(
    name: string,
    tenant?: string,
  ): Promise<schemas["TriggerDetailResponse"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/triggers/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  // ---- workflow instances (CLOACI-T-0894) ----

  /**
   * Create a named, param-bound instance of a workflow. Omit `cron` on the
   * body to create an unscheduled binding that never fires on its own.
   */
  async createInstance(
    workflow: string,
    body: schemas["CreateInstanceRequest"],
    tenant?: string,
  ): Promise<schemas["WorkflowInstanceSummary"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/instances",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name: workflow },
          },
          body,
        },
      ),
    );
  }

  async listInstances(
    workflow: string,
    query?: ListInstancesQuery,
    tenant?: string,
  ): Promise<schemas["TenantListResponse_WorkflowInstanceSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows/{name}/instances", {
        params: {
          path: { tenant_id: this.#tenant(tenant), name: workflow },
          query: query as never,
        },
      }),
    );
  }

  async getInstance(
    workflow: string,
    instance: string,
    tenant?: string,
  ): Promise<schemas["WorkflowInstanceSummary"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        {
          params: {
            path: {
              tenant_id: this.#tenant(tenant),
              name: workflow,
              instance,
            },
          },
        },
      ),
    );
  }

  async deleteInstance(
    workflow: string,
    instance: string,
    tenant?: string,
  ): Promise<schemas["DeleteInstanceResponse"]> {
    return unwrap(
      await this.api.DELETE(
        "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        {
          params: {
            path: {
              tenant_id: this.#tenant(tenant),
              name: workflow,
              instance,
            },
          },
        },
      ),
    );
  }

  // ---- backfills (CLOACINA-T-1020) ----

  /**
   * Create a backfill of a workflow: one run for each fire time of the cron
   * expression from `start` to `end`, oldest first, with its own limit on
   * active runs.
   */
  async createBackfill(
    workflow: string,
    body: schemas["CreateBackfillRequest"],
    tenant?: string,
  ): Promise<schemas["BackfillSummary"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name: workflow },
          },
          body,
        },
      ),
    );
  }

  /** The backfills of a workflow, newest first, each with its progress. */
  async listBackfills(
    workflow: string,
    query?: ListBackfillsQuery,
    tenant?: string,
  ): Promise<schemas["TenantListResponse_BackfillSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows/{name}/backfills", {
        params: {
          path: { tenant_id: this.#tenant(tenant), name: workflow },
          query: query as never,
        },
      }),
    );
  }

  /** One backfill, with its progress and its failed intervals. */
  async getBackfill(
    workflow: string,
    id: string,
    tenant?: string,
  ): Promise<schemas["BackfillDetail"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name: workflow, id },
          },
        },
      ),
    );
  }

  /**
   * Stop a backfill: no new interval gets a run, active runs end on their
   * own.
   */
  async cancelBackfill(
    workflow: string,
    id: string,
    tenant?: string,
  ): Promise<schemas["BackfillSummary"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name: workflow, id },
          },
        },
      ),
    );
  }

  /** Create a new backfill from the failed intervals of backfill `id`. */
  async retryBackfill(
    workflow: string,
    id: string,
    body: schemas["RetryBackfillRequest"] = {},
    tenant?: string,
  ): Promise<schemas["BackfillSummary"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), name: workflow, id },
          },
          body,
        },
      ),
    );
  }

  // ---- executions ----

  async executeWorkflow(
    name: string,
    body: schemas["ExecuteRequest"] = {},
    tenant?: string,
  ): Promise<schemas["ExecuteResponse"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/workflows/{name}/execute",
        {
          params: { path: { tenant_id: this.#tenant(tenant), name } },
          body,
        },
      ),
    );
  }

  async listExecutions(
    query?: ListExecutionsQuery,
    tenant?: string,
  ): Promise<schemas["TenantListResponse_ExecutionSummary"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/executions", {
        params: {
          path: { tenant_id: this.#tenant(tenant) },
          query: query as never,
        },
      }),
    );
  }

  /**
   * Async iterator over execution pages — keeps fetching `limit`-sized
   * pages until a short page arrives.
   */
  async *iterateExecutions(
    query: Omit<ListExecutionsQuery, "offset"> = {},
    tenant?: string,
  ): AsyncGenerator<schemas["ExecutionSummary"], void, void> {
    const limit = query.limit ?? 100;
    let offset = 0;
    for (;;) {
      const page = await this.listExecutions(
        { ...query, limit, offset },
        tenant,
      );
      for (const item of page.items) {
        yield item;
      }
      if (page.items.length < limit) {
        return;
      }
      offset += limit;
    }
  }

  async getExecution(
    execId: string,
    tenant?: string,
  ): Promise<schemas["ExecutionDetail"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/executions/{exec_id}", {
        params: { path: { tenant_id: this.#tenant(tenant), exec_id: execId } },
      }),
    );
  }

  /**
   * Cancel a run: its waiting tasks never start and its running tasks are
   * told to stop. A run that has ended is left as it is (`cancelled: false`).
   */
  async cancelExecution(
    execId: string,
    tenant?: string,
  ): Promise<schemas["CancelExecutionResponse"]> {
    return unwrap(
      await this.api.POST(
        "/v1/tenants/{tenant_id}/executions/{exec_id}/cancel",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), exec_id: execId },
          },
        },
      ),
    );
  }

  async getExecutionEvents(
    execId: string,
    tenant?: string,
  ): Promise<schemas["ExecutionEventsResponse"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/executions/{exec_id}/events",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), exec_id: execId },
          },
        },
      ),
    );
  }

  async getExecutionTasks(
    tenant: string,
    execId: string,
  ): Promise<schemas["ExecutionTasksResponse"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks",
        {
          params: {
            path: { tenant_id: this.#tenant(tenant), exec_id: execId },
          },
        },
      ),
    );
  }

  /**
   * The end of what each attempt of a task wrote on stdout and stderr
   * (CLOACINA-T-1091), in attempt order. Pass `attempt` for one attempt.
   * Empty for a task whose output was not kept.
   */
  async getTaskOutput(
    execId: string,
    taskId: string,
    options: { attempt?: number; tenant?: string } = {},
  ): Promise<schemas["TaskOutputResponse"]> {
    return unwrap(
      await this.api.GET(
        "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output",
        {
          params: {
            path: {
              tenant_id: this.#tenant(options.tenant),
              exec_id: execId,
              task_id: taskId,
            },
            query:
              options.attempt === undefined
                ? {}
                : { attempt: options.attempt },
          },
        },
      ),
    );
  }

  /**
   * The context values of an execution and the context that each task
   * returned (CLOACINA-T-1507). The server redacts secret values and gives
   * no values for a context over its cap.
   */
  async getExecutionContext(
    execId: string,
    options: { tenant?: string } = {},
  ): Promise<schemas["ExecutionContextResponse"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/executions/{exec_id}/context", {
        params: {
          path: { tenant_id: this.#tenant(options.tenant), exec_id: execId },
        },
      }),
    );
  }

  // ---- fleet & compiler ----

  async listAgents(): Promise<schemas["ListResponse_AgentInfo"]> {
    return unwrap(await this.api.GET("/v1/agents"));
  }

  async compilerStatus(): Promise<schemas["CompilerStatus"]> {
    return unwrap(await this.api.GET("/v1/compiler/status"));
  }

  /**
   * The state of the tenants file of the server, and each tenant and pool it
   * declares (platform admin key, CLOACINA-T-1515).
   */
  async tenantsFileStatus(): Promise<schemas["TenantsFileStatus"]> {
    return unwrap(await this.api.GET("/v1/tenants-file"));
  }

  /**
   * The packages of every tenant that need a new publish after a plugin
   * interface change (platform admin key).
   */
  async listPackagesNeedingNewBuild(): Promise<
    schemas["ListResponse_PackageNeedingNewBuild"]
  > {
    return unwrap(await this.api.GET("/v1/packages/needs-new-build"));
  }

  // ---- agent pools ----

  /** List the tenant's agent pools. Every tenant has `default`. */
  async listPools(
    tenant?: string,
  ): Promise<schemas["ListResponse_AgentPoolInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/pools", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /** Get one agent pool. */
  async getPool(
    pool: string,
    tenant?: string,
  ): Promise<schemas["AgentPoolInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/pools/{pool}", {
        params: { path: { tenant_id: this.#tenant(tenant), pool } },
      }),
    );
  }

  /**
   * Create an agent pool, or replace its settings as a whole. Needs a
   * platform-admin key.
   */
  async putPool(
    pool: string,
    settings: schemas["AgentPoolSettings"],
    tenant?: string,
  ): Promise<schemas["AgentPoolInfo"]> {
    return unwrap(
      await this.api.PUT("/v1/tenants/{tenant_id}/pools/{pool}", {
        params: { path: { tenant_id: this.#tenant(tenant), pool } },
        body: settings,
      }),
    );
  }

  /**
   * Remove an agent pool (for `default`: clear its settings). The server
   * answers 409 while the pool has agents. Needs a platform-admin key.
   */
  async deletePool(pool: string, tenant?: string): Promise<void> {
    unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/pools/{pool}", {
        params: { path: { tenant_id: this.#tenant(tenant), pool } },
      }),
    );
  }

  // ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----

  /** The tenant's fleet size: the desired count, the live count and the limit. */
  async getFleet(tenant?: string): Promise<schemas["FleetScaleInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/fleet", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Raise the tenant's desired agent count by one. The server answers 409
   * (`at_capacity`) when the count is at the limit. Needs a tenant admin key.
   */
  async provisionAgent(tenant?: string): Promise<schemas["FleetScaleInfo"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/fleet/provision", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Lower the tenant's desired agent count by one; it does not go below
   * zero. Needs a tenant admin key.
   */
  async deprovisionAgent(tenant?: string): Promise<schemas["FleetScaleInfo"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/fleet/deprovision", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * The tenant's agent limit: the default, the tenant's exception if one is
   * set, and the limit that applies.
   */
  async getTenantLimit(
    tenant?: string,
  ): Promise<schemas["TenantAgentLimitInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/limits", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Set the tenant's agent limit, an exception to the default. Needs a
   * platform admin key.
   */
  async setTenantLimit(
    maxAgents: number,
    tenant?: string,
  ): Promise<schemas["TenantAgentLimitInfo"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/limits", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body: { max_agents: maxAgents },
      }),
    );
  }

  /**
   * Clear the tenant's agent limit; the default applies again. Needs a
   * platform admin key.
   */
  async clearTenantLimit(
    tenant?: string,
  ): Promise<schemas["TenantAgentLimitInfo"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/limits", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * The best priority that the work of the tenant can have, 0 to 10. 0 is no
   * limit.
   */
  async getTenantPriorityLimit(
    tenant?: string,
  ): Promise<schemas["TenantPriorityLimitInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/limits/priority", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Set the best priority that the work of the tenant can have, 0 to 10.
   * Needs a platform admin key.
   */
  async setTenantPriorityLimit(
    maxPriority: number,
    tenant?: string,
  ): Promise<schemas["TenantPriorityLimitInfo"]> {
    return unwrap(
      await this.api.PUT("/v1/tenants/{tenant_id}/limits/priority", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body: { max_priority: maxPriority },
      }),
    );
  }

  /**
   * Clear the priority limit of the tenant. Needs a platform admin key.
   */
  async clearTenantPriorityLimit(
    tenant?: string,
  ): Promise<schemas["TenantPriorityLimitInfo"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/limits/priority", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  // ---- tenant settings ----

  /**
   * The settings of the tenant. Needs the tenant's admin key or a platform
   * admin key.
   */
  async getTenantSettings(
    tenant?: string,
  ): Promise<schemas["TenantSettingsInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/settings", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Set the settings that `update` gives; the others keep their value.
   * Needs the tenant's admin key or a platform admin key.
   */
  async updateTenantSettings(
    update: schemas["UpdateTenantSettingsRequest"],
    tenant?: string,
  ): Promise<schemas["TenantSettingsInfo"]> {
    return unwrap(
      await this.api.PATCH("/v1/tenants/{tenant_id}/settings", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
        body: update,
      }),
    );
  }

  // ---- package sources (CLOACINA-T-1483) ----

  /**
   * The package sources of the tenant, with no credential. Needs the
   * tenant's admin key or a platform admin key.
   */
  async listPackageSources(
    tenant?: string,
  ): Promise<schemas["ListResponse_PackageSourceInfo"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/package-sources", {
        params: { path: { tenant_id: this.#tenant(tenant) } },
      }),
    );
  }

  /**
   * Set the package source `name` of the tenant, or replace each of its
   * fields. The answer holds no credential. Needs the tenant's admin key or a
   * platform admin key.
   */
  async setPackageSource(
    name: string,
    source: schemas["SetPackageSourceRequest"],
    tenant?: string,
  ): Promise<schemas["PackageSourceInfo"]> {
    return unwrap(
      await this.api.PUT("/v1/tenants/{tenant_id}/package-sources/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
        body: source,
      }),
    );
  }

  /**
   * Remove the package source `name` of the tenant. Needs the tenant's admin
   * key or a platform admin key.
   */
  async deletePackageSource(
    name: string,
    tenant?: string,
  ): Promise<schemas["PackageSourceDeletedResponse"]> {
    return unwrap(
      await this.api.DELETE("/v1/tenants/{tenant_id}/package-sources/{name}", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  // ---- computation-graph health ----

  async listAccumulators(): Promise<schemas["ListResponse_AccumulatorStatus"]> {
    return unwrap(await this.api.GET("/v1/health/accumulators"));
  }

  async listReactors(): Promise<schemas["ListResponse_ReactorStatus"]> {
    return unwrap(await this.api.GET("/v1/health/reactors"));
  }

  async listGraphs(): Promise<schemas["ListResponse_GraphStatus"]> {
    return unwrap(await this.api.GET("/v1/health/graphs"));
  }

  async getGraph(name: string): Promise<schemas["GraphStatus"]> {
    return unwrap(
      await this.api.GET("/v1/health/graphs/{name}", {
        params: { path: { name } },
      }),
    );
  }

  // ---- reactor operator controls (CLOACI-T-0772) ----

  async fireReactor(
    name: string,
    body: schemas["FireReactorRequest"],
  ): Promise<schemas["FireReactorResponse"]> {
    return unwrap(
      await this.api.POST("/v1/health/reactors/{name}/fire", {
        params: { path: { name } },
        body,
      }),
    );
  }

  async listReactorFires(name: string): Promise<schemas["ListResponse_ReactorFire"]> {
    return unwrap(
      await this.api.GET("/v1/health/reactors/{name}/fires", {
        params: { path: { name } },
      }),
    );
  }

  async reactorFireTimeseries(name: string): Promise<schemas["ReactorFireTimeseries"]> {
    return unwrap(
      await this.api.GET("/v1/health/reactors/{name}/fires/timeseries", {
        params: { path: { name } },
      }),
    );
  }

  async reactorInterface(name: string): Promise<schemas["DeclaredSurface"]> {
    return unwrap(
      await this.api.GET("/v1/health/reactors/{name}/interface", {
        params: { path: { name } },
      }),
    );
  }

  async accumulatorInterface(name: string): Promise<schemas["DeclaredSurface"]> {
    return unwrap(
      await this.api.GET("/v1/health/accumulators/{name}/interface", {
        params: { path: { name } },
      }),
    );
  }

  async injectAccumulator(
    name: string,
    body: schemas["InjectAccumulatorRequest"],
  ): Promise<schemas["InjectAccumulatorResponse"]> {
    return unwrap(
      await this.api.POST("/v1/health/accumulators/{name}/inject", {
        params: { path: { name } },
        body,
      }),
    );
  }

  // ---- workflow & trigger pause/resume + source (CLOACI-T-0772) ----

  async pauseWorkflow(name: string, tenant?: string): Promise<schemas["WorkflowPauseResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/workflows/{name}/pause", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  async resumeWorkflow(name: string, tenant?: string): Promise<schemas["WorkflowPauseResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/workflows/{name}/resume", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  async getWorkflowSource(name: string, tenant?: string): Promise<schemas["WorkflowSourceResponse"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/workflows/{name}/source", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  async pauseTrigger(name: string, tenant?: string): Promise<schemas["TriggerPauseResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/triggers/{name}/pause", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  /** Manually fire a trigger — fans out to every subscribed workflow (CLOACI-T-0777). */
  async fireTrigger(
    name: string,
    body: schemas["FireTriggerRequest"] = {},
    tenant?: string,
  ): Promise<schemas["FireTriggerResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/triggers/{name}/fire", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
        body,
      }),
    );
  }

  /** A trigger's declared pass-through interface — the union of its subscribers'
   *  declared params (CLOACI-T-0777); drives the typed fire form. */
  async triggerInterface(name: string, tenant?: string): Promise<schemas["DeclaredSurface"]> {
    return unwrap(
      await this.api.GET("/v1/tenants/{tenant_id}/triggers/{name}/interface", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }

  async resumeTrigger(name: string, tenant?: string): Promise<schemas["TriggerPauseResponse"]> {
    return unwrap(
      await this.api.POST("/v1/tenants/{tenant_id}/triggers/{name}/resume", {
        params: { path: { tenant_id: this.#tenant(tenant), name } },
      }),
    );
  }
}
