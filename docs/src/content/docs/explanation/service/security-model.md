---
title: "Security Model"
description: "Trust by deployment mode, the server's permissions, roles and route table, identity providers (API keys, local accounts, OIDC SSO), signature verification, the compiler threat model, and the limits of multi-tenant isolation."
sidebar:
  order: 35
---

Cloacina's trust model is set by how it runs, not by configuration. Embedded and on the daemon, the workflows are the operator's own code. On the server, tenants and package authors are not trusted. This page says what each mode protects against, what it does not, and why.

## Trust by deployment mode

### Embedded library (in-process)

The `cloacina` crate linked into a Rust binary inherits that binary's trust boundary. There is no auth layer, no signature verification and no tenant isolation: the workflows are the host application's code, and an attacker who can replace a workflow can also replace the binary. What Cloacina owns here is correctness and durability: restarts, deferred tasks, atomic completes, claims and heartbeats.

### Local daemon (`cloacinactl daemon`)

The daemon adds packages loaded from a watch directory, but is still single-operator: the operator owns the host, the directory and the libraries. Its only external surface is a Unix-domain health socket, `~/.cloacina/daemon.sock`. It checks the plugin ABI of each library at load, and asks for no auth and checks no signatures.

### Server (`cloacina-server` + `cloacina-compiler`)

The server is the only mode with a low-trust posture. It assumes that several tenants share one Postgres instance, that operators sign in at different privilege levels, and that package authors and their code are not trusted.

### Tenant code and the server process

On a server, tenant code runs only on the tenant's agents and in the tenant's compiler. The server process holds the admin database URL, the key that wraps every tenant's secrets, the bootstrap key, the OIDC client secret and, with the Kubernetes actuator, a service account that can create namespaces, Secrets, Deployments and Jobs. So it runs no tenant code:

- **Packages load from their metadata document.** The tenant's compiler describes each package in a child process and stores the document (see [The describe step](#the-compiler-threat-model)). The server registers the package's tasks, workflow, cron schedules, reactors and graph from it, and opens no tenant library and imports no tenant Python module. A package with no document waits for its compiler (`not_loaded_reason`), or does not load until it is built again (`describe_error`).
- **Every task, poll and reactor runs on an agent** of the tenant (see [poll triggers](../execution-agent-fleet/#poll-triggers-on-agents) and [reactors](../execution-agent-fleet/#reactors-on-agents) on the fleet page). A reactor, its accumulators and the graphs bound to it run in one worker process on an agent. The server keeps the owner agent of each reactor and stores its checkpoints; nothing of a reactor loads in the server. Cron schedules are data. `public` is a tenant like the others.
- **The server refuses no package for its reactive code.** A stream accumulator on a native provider, a native reactor member, a Python stream accumulator and a polling accumulator load, because they run on the agent.
- **What an agent sends for a reactor is tenant input.** The server stores a checkpoint, a report and metrics only from the owner agent of the reactor at the current epoch, on the delivery WebSocket of that agent's own key. It takes only the reactor metrics that the graph code records, and adds the label `tenant` from the socket.

The single-trust setting (`--single-trust`, `CLOACINA_SINGLE_TRUST`, chart `server.singleTrust`) turns this off, for a server whose every tenant is trusted as much as the server itself. The server then opens each package's library and imports its Python module in its own process, as the daemon does, and `--default-executor default` runs tasks there. Every tenant's code then reaches what the server process holds. The server logs a warning at start when the setting is on, and without it refuses to start with `--default-executor default`. With single trust, a task still reads only the secrets its package declares, but its code shares the process and the key-encryption key, so that rule does not hold against code that reads the process memory.

## Server auth model

### API keys and the key cache

Every authenticated route under `/v1/*` needs an `Authorization: Bearer <key>` header. The server hashes the key (SHA-256), looks it up in an LRU cache (256 entries, 30-second TTL), and on a miss validates it against the database. The request then carries the key's role and tenant.

The cache is small and short-lived on purpose: it saves a database read per request at high throughput, and the 30-second TTL bounds how long a revoked key can keep working. A revocation clears the whole cache, not just the revoked entry, at the cost of a brief revalidation spike.

#### How fast a revocation reaches every replica

The cache is per replica. Each way a key is revoked (a key delete, logout, refresh, tenant delete, and the fleet actuator's revoke of agent keys) sends a Postgres notice, `cloacina_api_keys_revoked`. Every server clears its whole cache when a notice arrives, and again each time its listener connects. So:

> On the replica that handled the revocation, the key fails at once. On every other replica it fails as soon as the notice arrives. A replica whose listener is down refuses it after at most **30 seconds** (the TTL).

A notice that cannot be sent does not fail a revoke: the key is revoked in the database, and other replicas refuse it within the TTL. Only tenant delete answers `500` then, and a second delete sends it again. An expiry needs no notice: each cache drops an entry whose `expires_at` has passed.

Why a TTL and a notice:

- The TTL bound is short and fixed. It does not grow with load, the number of replicas or clock skew: each replica measures it from the moment it cached the entry.
- Checking every request against the database would put the database on the busiest path of the server.
- A notice alone would fail open: if the channel broke, revocations would stop spreading with no bound. So the notice comes in addition to the TTL, never in place of it.

After a confirmed compromise, for a hard cut-off that does not depend on the notice, wait 30 seconds or restart the replicas.

#### Key expiry

A key can have an expiry (`expires_at`); after it the key is refused on every route. A key a person creates has none unless its creator gives one, and the bootstrap key has none. Login keys expire after the session TTL. The Kubernetes actuator's agent keys expire; the actuator rotates the key of the tenant, and each running agent renews its own with no restart. Hand-started agents need a new key before theirs expires. See [Manage API Keys](../../../how-to/service/manage-api-keys/#keys-that-expire).

A renewed key counts as the key that the agent started with: both hold the agent's id. The server renews only a key that the actuator made, only in its rotation window, and only for an agent that the key holds. A revoke of a key revokes each key renewed from it, so a stolen key does not outlive its revoke through a renewal.

The old key stays valid after a rotation until it expires. When the pods roll onto a new key instead (see [Execution-Agent Fleet](../execution-agent-fleet/)), the actuator revokes the old one only after the rollout: on the first reconcile after which every pool runs the new pod template, is available, and has no pod of the old template left.

### Roles and the platform admin flag

A key carries two pieces of authority: a **role** inside one tenant, and the **platform admin flag** (`is_admin`).

- A **role** is a named set of permissions. There are four, fixed in the server:
  - `read`: list and inspect.
  - `write`: `read`, plus upload packages, run workflows, operate triggers, fire and pause reactors, inject into accumulators.
  - `admin`: `write`, plus the keys, local accounts, secrets, audit record and fleet size of its tenant.
  - `agent`: act as an agent (`cloacina-agent`), and nothing else. It cannot read the tenant's workflows, executions or events.
- The **platform admin flag** passes every tenant check and every platform route: create and delete tenants, the global key routes, agent limits, agent pools. It grants every permission except `agent.act`. The bootstrap key has the flag; another is made only with `POST /v1/auth/keys` and `"platform_admin": true`. The server refuses to revoke the last live platform admin key.

A role string that is not one of the four holds no permission. `agent` is for API keys only. `is_admin = false` with role `admin` is the key of a tenant's operator; keep `is_admin = true` for the team that runs the platform.

### A key with no tenant

"No tenant" is not "admin". The all-tenant view comes from the `is_admin` flag only. The bootstrap key has no tenant and the flag; a key of `public` carries the tenant `public`. A key with no tenant and no flag is made only by an OIDC mapping rule for the tenant `_`: it has its session and no tenant's data, whatever its role ([What a `_` rule grants](../../../how-to/service/configure-oidc-sso/#what-a-_-rule-grants)). No route makes a key of role `agent` with no tenant. On the delivery WebSocket only an `is_admin` key connects with no tenant and receives the all-tenant operations snapshot.

### Authorization: permissions, roles and the route table

Authorization is one middleware in `cloacina-server`. The embedded library and the daemon have no such layer because they have no multi-tenant surface.

- **A permission** is one kind of action on one kind of resource, such as `workflows.read` or `keys.manage`.
- **Every route has one row** in a table in the code. The row names the scope, the permission the route needs, the credential it accepts and the audit row it writes.
- **The scope** is one of: `public` (no key), `platform` (the platform admin flag), `tenant in the path` (the key belongs to the tenant named by `{tenant_id}`, or has the flag), `caller's key` (the handler reads the tenant from the key).
- **The matcher** `evaluate(principal, scope, permission) -> Permit | Deny` runs on every request after authentication. It tests the scope, then whether the key's role holds the permission.

The WebSocket routes have rows like the REST routes, and the upgrade goes through the same middleware with a bearer key or a single-use ticket; no REST route accepts a ticket. Each command on a reactor socket is checked and audited when it arrives.

**A route with no row stops the server.** At start the server compares the routes it registered with the table, both ways. A route with no row, a row with no route, or a state-changing route whose row names no audit action is an error, and the server exits before it listens.

**The middleware writes the audit row** of a state-changing route after the handler answers, under the action its row names. A handler adds the target and the facts of the action; it cannot leave the row out. A refusal of the authorization on an audited route writes a row with the outcome `denied`. A refusal of the handler does so too when the route administers something: a key, a trusted key, an account, a secret, a limit, a pool, a setting, a package source or a tenant. A `denied` row holds the template of the route and known IDs, not the path of the caller.

A key's tenant is set at creation and cannot change; cross-tenant access needs a separate key. A principal also carries a [priority](../../priority/) limit. The permissions of each role and the row of each route are in [Authorization: Routes and Roles](../../../reference/authorization/).

### Authenticating: identity providers

The matcher always evaluates a bearer key. There are three ways to get one:

1. **API keys**, created by an admin and shown once, at creation.
2. **Local accounts**, for a deployment with no identity provider: username and password accounts per tenant, hashed with argon2id. `POST /v1/auth/local/login` mints a short-lived key.
3. **OIDC single sign-on**: the authorization-code flow with PKCE. The callback checks the ID token, maps the identity to `{tenant, role}` memberships through the operator's allowlist (`CLOACINA_OIDC_MAP`), and mints one key per membership. An identity that matches no rule is refused.

In every case the result is an ordinary key, and the matcher does not see how it was made.

### Session lifecycle: mint, refresh, logout

Minted keys carry an `expires_at` and their origin (`local:<account_id>` or `oidc:<issuer>:<sub>`).

- **Refresh** (`POST /v1/auth/refresh`) mints a fresh key and revokes the old one. The UI calls it on a timer before the key lapses, so a session survives without a long-lived credential in the browser. Refresh presents the current, still-valid key: a lapsed key cannot be refreshed, and the user signs in again.
- **Memberships** (`POST /v1/auth/memberships`) does the same for a whole OIDC login. It takes any live key of the login, runs the current allowlist on the stored login claims, and mints a fresh key for each tenant the identity maps to now. Every key the login held before is revoked. A tenant added after the sign-in gets a key, and a tenant that was removed gets none. The audit record gets an `auth.login` row for each tenant the login enters this way.
- **Logout** ends the login: it revokes the caller's key and, for an OIDC login, the key of each other tenant of that login. It deletes the server-side login session and sends the revocation notice.

A refreshed key keeps the tenant of the key it replaces, and its role comes from the server's own records, never from the caller: the stored account for a local login, the current allowlist run on the stored login claims for OIDC. The mint path takes no `is_admin` argument, so no login flow can make a platform admin key.

#### What bounds an OIDC session

Each OIDC sign-in opens a server-side login session with an absolute deadline (`CLOACINA_OIDC_SESSION_MAX_AGE_S`). Refresh rotates the short-lived key inside that window and never extends it; past it the user goes through the IdP again, which checks the identity and the current allowlist. Each refresh also runs the current allowlist on the stored claims, so a lower role or a lost tenant applies at the next refresh.

A removal from a group at the IdP is seen only when the server reads the groups again. With a refresh token from the IdP and `CLOACINA_SECRET_KEK` set, the server keeps the token encrypted and bound to its login (associated data `cloacina:oidc-refresh:v1:<login_id>`), and reads the groups once per group-check interval, so the IdP is on the path once an hour per login, not at every refresh. An IdP that cannot be reached leaves the session on its last claims to its deadline. With no refresh token or no KEK, the deadline bounds a group removal. See [Configure OIDC SSO](../../../how-to/service/configure-oidc-sso/#4-refresh-group-changes-and-map-changes).

Disabling a local account or revoking the key cuts a session off at once, within the 30-second cross-replica window above. Login state and sessions are in Postgres, so the callback and a refresh can reach any replica.

### The API key in the browser

The web UI keeps its connections in the `sessionStorage` of the browser tab: for each saved tenant, the server URL, the tenant, the API key and the role. It writes no key to `localStorage` and sets no cookie.

A browser does not copy `sessionStorage` to a new tab. So a tab that starts with no connection asks the other open tabs of the same origin for theirs:

1. The new tab sends a request on a `BroadcastChannel` named `cloacina.connection`.
2. Each connected tab answers with its saved tenants and its active tenant. A tab that is not connected does not answer.
3. The new tab waits at most 200 ms. It takes the answer of the tab in which a key or a pointer button was pressed last, which for a link opened in a new tab is the tab of the link. It stores the answer in its own `sessionStorage` and opens the page of its URL.
4. With no answer, the tab shows the connect screen. After the sign-in it opens the page of the URL it was opened at.

When a tab refreshes a minted key, it sends the new key on the same channel, and each tab that holds the old key takes the new one.

What this means:

- **Any page of the same origin can ask for the key.** A browser delivers a `BroadcastChannel` message only to pages of the same scheme, host and port. `cloacina-server` serves only this UI and the API there. Do not serve another application from the same origin, for example behind a gateway that routes by path: its pages can ask for the key.
- **The key is gone when the last tab closes.** A tab that opens later has no tab to ask, and shows the connect screen.
- **Disconnect ends a sign-in, and forgets a pasted key in one tab.** The tab removes its connections and does not ask the other tabs again; it shows the connect screen until a sign-in. For a key that a sign-in made (local or OIDC), the tab also logs out at the server: the key is revoked, an OIDC sign-in loses the keys of all its tenants, and the other tabs forget those connections. For an API key that you pasted, Disconnect does not revoke the key on the server, and the other tabs stay connected: a logout would revoke the key for each of its users.

### Brute-force defense on password login

`POST /v1/auth/local/login` is the one endpoint where an attacker can guess. Argon2id makes each guess expensive for the server; it does not limit how many guesses an attacker gets. So failures are counted and locked out in **two independent scopes**: per username in a tenant (an attacker rotating addresses against one account) and per source address (one host spraying many usernames). Username-only lets one host walk a user list, and address-only is defeated by a proxy pool; a combined `(username, address)` key resets for every new address. The address threshold is an order of magnitude looser, so a shared-NAT office does not lock itself out over a few typos.

A locked attempt is refused with `429` before the password is checked, so a correct guess during the window does not get in. The window lifts by itself. An unknown username is counted like a real one and pays the same argon2id cost, so the response and its timing do not reveal whether an account exists. Counters are in Postgres, so a client cannot escape a lockout through the load balancer. If the throttle store errors, the request goes on to the password check: a database blip must not become a platform-wide lockout.

`X-Forwarded-For` is not trusted by default, because an unauthenticated caller controls it and could forge failures against someone else's address; behind a proxy, the address scope is then one counter for everyone. See [Configure Local Accounts](../../../how-to/service/configure-local-accounts/).

### Multi-tenant individuals

A bearer key is always scoped to exactly one tenant: there is no multi-tenant subject. A person in several tenants holds one key per tenant and switches in the UI. With local accounts they have a separate account per tenant; with OIDC one sign-in mints a key for each membership the allowlist grants. A tenant can stand for a team, or for a service whose workflows one service defines; the server does not tell them apart. `POST /v1/auth/memberships` re-mints the keys of every tenant of an OIDC sign-in from one live key, so a switch works for the whole login session and follows the current allowlist.

Authorization on one object or workflow inside a tenant is a deliberate non-goal: to isolate a sensitive set of work, make a separate tenant. That choice keeps authorization a single, coarse route table rather than a per-row policy engine.

### Bootstrap key invariants

The first start has no key, and a key is needed to make one. So the server makes an `is_admin` bootstrap key at a start when no live platform admin key exists (tenant keys do not count), and writes the plaintext to `bootstrap-key` in its home with mode 0600. The database holds only a hash, so a lost file cannot be read back. A value given with `--bootstrap-key` that was used before cannot be used again. In the Helm chart the home is an `emptyDir`, so the file is lost when the pod restarts. Rotate the bootstrap key after the first start; if every platform admin key is lost, revoke the admin rows and restart. See [Configure a multi-tenant deployment](../../../how-to/service/configure-multi-tenant-deployment/#5-rotate-the-bootstrap-key).

## Package signature verification

### What it is, why it's optional

With `--require-signatures`, the server verifies the signature in each uploaded archive against the trusted keys of the tenant (and of the server-wide org, if `--verification-org-id` is set) before it registers the package. There is no soft-fail path: an upload with no signature, or signed by a key that neither list holds live, is refused.

**The private key stays with the publisher.** A publisher signs on its own machine; the server holds only the public keys of publishers. A breach of the server gives an attacker no key that signs packages.

**The compiler checks the author too.** A package can wait between its upload and its build, and a build runs code of the package. So the compiler reads the trusted keys before the first step of a build, and again in the transaction that stores the build. A build Job of the server cannot read the trusted keys, because its database role reaches only its tenant. It gets the public keys from the server when it starts, and can miss a revoke during its build.

**The check runs again at load.** A row in the tenant's tables is not enough: a caller that can write a tenant's schema cannot make a package load without a signature by a trusted key. The trusted keys are in the global schema, which a tenant's database role cannot reach.

**A revoke unloads.** A revoked key signs no new upload, and the loaded packages that it signed stop on every replica within about two reconciler passes, with no notice needed: their runs are cancelled, the agents stop the tasks of those runs, and the version is refused until a live trusted key signs it again. A task marked `inline` is the exception: it runs to its end on the agent, and its result is not used. This outage is by design: publish new versions with another trusted key before the revoke, or accept it. See [Require Signed Packages](../../../how-to/service/require-signed-packages/#how-the-server-checks-a-package-at-load).

Trust is per tenant: each tenant's `admin` manages its own trusted keys, and a package signed for one tenant is not accepted by another. The server-wide org is the operator's own key set, trusted for every tenant; for strict per-tenant trust, set no `--verification-org-id`.

It's optional because the threat models diverge:

- **A deployment whose package authors are all trusted operators** does not need it. The compiler has no process sandbox (see [The compiler threat model](#the-compiler-threat-model)), so this holds only while every author is trusted.
- **A deployment where tenants upload their own packages** needs it. Without it, any `write` key can run code in the tenant's compiler and on the tenant's agents, and, with `--single-trust`, in the server process.

Reach for `--require-signatures` whenever the package author is not the server operator.

### Signing keys and the trust model

Packages are signed with Ed25519 keys, identified by the SHA-256 fingerprint of the public key. Keys belong to an organization; on a server a tenant's organization is derived from its name. An organization has signing keys, trusted keys (the public keys it accepts), and trust ACLs (a parent accepts what a child trusts). Verification proves the package was signed by a key the verifying organization trusts; it does not inspect what the package does. See [Package Signing](../../../how-to/service/security/package-signing/).

### Builder keys

The compiler signs each build with the builder key of its tenant, which is not a key of the publisher. Each tenant has its own key, because a signature does not name the tenant: with one key for all, a build that is copied to another tenant would verify. The server stores the private keys encrypted with `CLOACINA_SECRET_KEK`, bound to the tenant, in the global schema that no tenant role and no build role can reach. So a server that requires signatures needs that key, and does not start without it. A build gets only the key of its own tenant. Build code runs next to the compiler and can read that key, so the key proves that a build came from the tenant's compiler, not that the package is harmless. See [Builder Keys](../../../how-to/service/security/manage-builder-keys/).

### What it doesn't protect against

Signature verification proves *who* signed the package, not *what's in the package*. A signed malicious package still runs malicious code. The compiler does not sandbox either: it bounds the environment, the time and the resources of a build. Use signatures together with a compiler per tenant.

## The compiler threat model

`cloacina-compiler` runs `cargo build` on packages that untrusted authors may submit. This is the most dangerous code path in the system: build scripts, proc-macros and a constructor provider's manifest binary run with the compiler's privileges, with no process sandbox. The compiler clears each child's environment, and bounds its time and resources; it does not block network access from build code, keep build code from the compiler's files and `/proc`, separate the tenants of a shared compiler, or stop kernel exploits and side channels. The full threat model, and the operator tasks that close what the compiler does not, are in [Running the Compiler](../../../how-to/service/running-the-compiler/#threat-model).

### The describe step: reading a package's metadata

A package's metadata is in its code, so reading it runs the package's code: opening a library runs its load-time code, and importing a Python package runs its module top level. So the compiler process does not do it: a child, under the same limits as a build child, writes one metadata document, which the server reads in place of the code. See [The describe step](../../../how-to/service/running-the-compiler/#the-describe-step).

### Python packages: what the compiler downloads

For a Python package with a `requirements.lock` and no `vendor/`, the compiler installs wheels only, so no code of a dependency runs in the compiler. The author controls the names, versions and hashes in the lock file, not the index: the compiler refuses a lock file that holds anything but pinned versions with hashes. The hashes make the compiler install the files the author locked; they do not make those files safe. See [Python packages](../../../how-to/service/running-the-compiler/#python-packages-vendoring-dependencies).

### What a tenant's build can reach

Build code runs as the compiler's user, in the compiler's container, so it can read the compiler's database URL and builder key through `/proc`. A build that the server starts limits what that URL opens: the tenant's build role reaches only the tenant's build tables, its password changes when a build starts and the tenant has no live build, and the role is dropped with the tenant. Such a build serves one tenant, in a Job in the tenant's namespace, with the caches of that tenant only; with the cache `volume`, the packages of one tenant share the cargo home and the cache claim, and each package has its own target folder. A compiler that the operator runs reaches what its URL is granted, and shares its directories between every package it builds. The tables, the network policy and the pod settings are in [The build role of a tenant](../../../how-to/service/running-the-compiler/#the-build-role-of-a-tenant).

If package authors are not trusted, do not let them upload to a compiler that other tenants share, and do not give that compiler a database role that reaches other tenants.

## Multi-tenant isolation

- **Fail-closed `SET search_path`.** Each tenant connection sets `search_path` to the tenant's schema; a failed `SET search_path` is an error, never a fall-through to `public`. A schema that does not exist, or that the role cannot use, does not make the `SET` fail: PostgreSQL then finds each table in `public`. So each tenant connection also reads `current_schema()` after the `SET`, in the server, the compiler, `cloacinactl` and an embedded runner. When the answer is not the tenant's schema, the connection is an error that names the schema, and no query runs.
- **The tenant's server role on each tenant connection.** The server's pool of a tenant connects as the admin user and, at each checkout, runs `SET ROLE "<tenant>$server$<database>"`. The role has no login and holds rights only on the tenant tables of its own schema. So Postgres refuses a query of the server's own code that leaves the tenant's tables, including a table the tenant schema lacks that the `search_path` would find in `public`. This guards against the server's own mistakes, not against code on the connection, which could `RESET ROLE`; the server runs no tenant code. Each connection also sets `application_name` to the role it took (`failed:<role>` when `SET ROLE` fails, and the checkout is refused), so a check outside the server can count each tenant's connections; the name does not prove the role.
- **The global tables are in their own schema, `cloacina_global`**: keys, accounts, sessions, the login throttle, audit rows, the agent roster and pools, signing and trusted keys, and the global outbox. The server reads them through its admin pool only; no server role has a grant there.
- **Graph state per tenant.** Each reactor and accumulator uses its tenant's pool, and every graph carries its tenant: a key sees, injects into, fires and pauses the graphs of its own tenant only. The server refuses to load a graph with no tenant; graphs with no tenant exist in embedded use only.
- **A runner per tenant**, and **a full teardown** on tenant delete. See [Multi-Tenancy](../multi-tenancy/#removing-a-tenant).
- **Agent ownership.** Which agent, dispatch and outbox row a key may touch is checked in one place; see [Who may act as an agent](../execution-agent-fleet/#who-may-act-as-an-agent).

What multi-tenant isolation **does not** guarantee:

- **CPU side-channels** between tenants' code on one host. Agents of several tenants can run on one node; with single trust every tenant's code runs in the one server process. If this threat is in scope, keep each tenant's agents on their own nodes.
- **Privileged operator actions.** An `is_admin` key can do anything: a leaked one is a leak of everything. Keep it like a cloud root credential.
- **Two deployments on one PostgreSQL server.** The build role and the server role of a tenant hold the database in their name, so the two deployments share neither of them. The roles that a server of 0.15 or earlier made do not: until you remove them, their build login opens the build tables of each Cloacina database of the PostgreSQL server. The database user of a tenant belongs to the whole PostgreSQL server. See [One PostgreSQL server for each deployment](../multi-tenancy/#one-postgresql-server-for-each-deployment).
- **Row-level security.** Cloacina isolates by schema, the search path and the tenant's role; it adds no PostgreSQL row-level security policies.
- **Tenant isolation of the agents on the Docker actuator.** The Docker actuator is for one user. Every tenant's containers run on one Docker host and one network, with no namespaces, no network policies and no hardened pods. Run several teams on one server with the Kubernetes actuator only. The server logs a warning at start when the actuator is `docker` and more than one tenant exists.

### What a task can reach on its agent

A task runs on a `cloacina-agent` of its own tenant, in a worker process of the agent. The worker has the agent's user, files, network and environment, and its own memory. A [warm worker](../execution-agent-fleet/#warm-workers) runs the next tasks of the same package version and tenant, which share its process state. A task marked `inline` runs inside the agent process. A worker process is a boundary for memory use and for crashes, and on Linux it keeps one worker out of the memory of the agent and of the other workers (below). It is not a full security boundary between the tasks of one agent: they share the user, the files and the network.

- **The Kubernetes API.** Agent pods mount no service account token, and the per-tenant `NetworkPolicy` allows egress only to DNS and the server.
- **Other tenants' containers, on Docker.** The Docker actuator puts every tenant's containers on one network with no policy (see [above](#multi-tenant-isolation)).
- **The agent's API key, by the ordinary routes.** The agent reads the key at start, overwrites it in its start-time environment and removes `CLOACINA_API_KEY`, so `std::env`, `os.environ` and `/proc/self/environ` do not hold it. It keeps no key in a file and sets no default header on its HTTP client. It refuses `--api-key` and stops at start, so the key is never in `/proc/<agent pid>/cmdline`, which every process of the host can read.
- **The agent's API key, in memory.** A worker is started with no key. An inline task shares the agent's memory, so native code in it, or a read of `/proc/self/mem`, can find the key. A key file (`--api-key-file`) is readable by a task.
- **The agent and other workers, from a worker.** On Linux the agent, and each worker before it reads a job, make themselves non-dumpable (`prctl(PR_SET_DUMPABLE, 0)`), so the kernel refuses a process of the same user every way into their memory: `/proc/<pid>/mem`, `environ`, `fd/` and `maps`, `ptrace` and `process_vm_readv`. Only `CAP_SYS_PTRACE` passes that check: agent pods drop all capabilities, and Docker's defaults do not include it, but an agent run as root gives it to its workers. No core dump is written. `/proc/<pid>/cmdline` and `status` stay readable, a task can still signal the agent, and a process the task starts is dumpable again. On macOS none of this is done.
- **More privileges.** On Linux the agent sets `no_new_privs` (`prctl(PR_SET_NO_NEW_PRIVS, 1)`) at start, right after it turns non-dumpable, and each worker sets it again before it reads a job. A program that a task starts, in a worker or inline in the agent, gets no privilege from a setuid or setgid bit or from file capabilities, and the flag cannot be unset. On Kubernetes the agent pods also set `allowPrivilegeEscalation: false`, the same flag; on Docker and for an agent started by hand the agent's and the worker's calls are the guard. On macOS neither does this, and the agent logs at start that the setting is not available.
- **Open descriptors.** A worker gets only its standard streams and its result pipe: on Linux 5.11 and later the agent marks every other descriptor close-on-exec as it starts the worker. On older kernels only the descriptors the agent opens itself are.
- **What that key opens.** A managed agent's key has the role `agent` in its tenant (one key per tenant on Kubernetes, one per container on Docker). It can call the agent routes, get a WebSocket ticket and open an `agent:<id>` stream of its tenant. Every other route answers `403`: it cannot read the tenant's workflows, executions or secrets, publish, run, fire or inject, or reach another tenant.
- **Secrets.** A task receives only the secrets its package declares, for one execution; how they are wrapped, handed to the worker and kept apart in a warm worker is in [Secrets](../secrets/#delivery-to-the-fleet-per-execution-envelope-wrap).
- **The files of other tasks.** Each worker has its own temporary directory, emptied after each task. Every worker of an agent runs as the same user, so a task can read the files of another task that runs at the same time, and the agent's package cache.

### What a capability grant limits

A capability grant (`grants`) opens the sandbox of a constructor provider to files, environment variables, HTTP hosts, TCP ports and secrets (see [Capability Grants](../../primitives/constructors/grants/)). What it limits depends on the runtime of the provider:

- **A WASM provider: the grant is a limit.** The provider runs in a WASI sandbox, on the agent (in the server with single trust), and reaches only what its grants name.
- **A native provider: the grant limits nothing.** A native provider runs as code of the tenant's agent and reaches what a task on that agent reaches. Its grants are advisory. A consumer that writes grants for a native provider must also write `runtime = "native"`, or the load fails. Its boundary is the tenant's own agent pod: on Kubernetes the tenant's namespace, its `NetworkPolicy` and its keys. The Docker actuator gives no such boundary.
- **The server runs no native provider.** A stream accumulator or a reactor member of a native provider runs in the worker of its reactor, on an agent of the tenant. The server has no setting that refuses the native providers of a package.

A grant does not limit the author of the package: the tenant that uploads the package writes its grants, and no second person approves them. A grant does not apply to the code of a task, which runs with no sandbox.

## Traffic in transit and the network

The server ends no TLS: `cloacina-server` listens on plain HTTP, and the operator provides TLS in a service mesh or a gateway. Without one, every bearer key, task context and package crosses the cluster network in clear text. The Helm chart's NetworkPolicies close its ports by default; they are a second line behind authentication, take effect only on a CNI that enforces NetworkPolicy, and do not limit the server's own egress. A server with the Kubernetes actuator that cannot write a tenant's agent NetworkPolicy does not start. See [Transport Security](../../../how-to/service/transport-security/).

## `/metrics` and `/health` posture

The Prometheus `/metrics` endpoint and the `/health` and `/ready` probes need no key, so a plain Prometheus setup and standard probes work with no credential. The cost is that metric values leak: from `cloacina_workflows_total{status="completed"}` an observer can tell whether a tenant is active and roughly how much work it does.

With no `--metrics-bind`, `/metrics` is on the API port, so every client that can reach the API can read it, each tenant's agents too. Metric labels hold names that tenants choose, so one tenant's code can read another tenant's names. Where this is unacceptable, start the server with `--metrics-bind <ADDR>`: `/metrics` is then served only on that address, and the API port answers 404 for it. Limit who can reach that address at the network layer. The Helm chart does both by default; the scrape itself stays unauthenticated. `cloacina-compiler` has the same flag.

`/ready` gives a fixed `reason`. The package that wedged the Python runtime is named in the server log only.

## See also

- [Authorization: Routes and Roles](../../../reference/authorization/)
- [Running the Compiler](../../../how-to/service/running-the-compiler/)
- [Require Signed Packages](../../../how-to/service/require-signed-packages/)
