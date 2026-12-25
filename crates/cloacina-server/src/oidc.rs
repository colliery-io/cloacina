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

//! The map from an OIDC identity to a cloacina principal (CLOACINA-T-0791,
//! resolves OQ-1).
//!
//! An **allowlist in the config, owned by the god key**, resolves a validated
//! OIDC identity (subject, email, groups) (OQ-1 default, OQ-11 god-owned). The
//! result is an abstract [`ResolvedPrincipal`].
//! The local login makes the same handoff, for any provider. The allowlist
//! **refuses** an identity that matches no rule (it returns `None`). There is
//! no implicit access.
//!
//! The allowlist is the simplest policy for this case. The god tier connects
//! one shared IdP, and maps its groups and domains to tenants. An automatic
//! map by domain, and an approval at the first login, are variants for later
//! (OQ-1).

use crate::identity::ResolvedPrincipal;
use cloacina_service_dal::ServiceDal;

/// The relying-party settings for one OIDC issuer (OQ-4: one issuer for
/// now). The server reads them from the environment. When they are absent, the
/// server does not mount the OIDC login. The discovery, the JWKS and the login
/// and callback that read them come from CLOACINA-T-0789/0790. They use the
/// `openidconnect` crate (OQ-6), and the tests use the Dex sidecar.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
}

impl OidcConfig {
    /// Builds the settings from the environment (`CLOACINA_OIDC_*`). `None`
    /// when the operator did not set them.
    pub fn from_env() -> Option<OidcConfig> {
        let issuer_url = std::env::var("CLOACINA_OIDC_ISSUER").ok()?;
        let client_id = std::env::var("CLOACINA_OIDC_CLIENT_ID").ok()?;
        let redirect_uri = std::env::var("CLOACINA_OIDC_REDIRECT_URI").ok()?;
        Some(OidcConfig {
            issuer_url,
            client_id,
            client_secret: std::env::var("CLOACINA_OIDC_CLIENT_SECRET").unwrap_or_default(),
            redirect_uri,
            scopes: parse_scopes(std::env::var("CLOACINA_OIDC_SCOPES").ok().as_deref()),
        })
    }
}

/// Parses a comma-separated scope list. When the value is absent or empty,
/// it gives the standard OIDC set, and `groups` for the mapping policy.
fn parse_scopes(raw: Option<&str>) -> Vec<String> {
    let parsed: Vec<String> = raw
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if parsed.is_empty() {
        vec![
            "openid".into(),
            "email".into(),
            "profile".into(),
            "groups".into(),
        ]
    } else {
        parsed
    }
}

/// A validated set of identity claims that the relying party takes from an
/// OIDC ID token (CLOACINA-T-0790). It is the same for each OIDC provider. The login
/// session stores it as JSON (CLOACINA-T-1082), so each refresh can run the
/// current map on it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IdentityClaims {
    /// The stable subject identifier (`sub`).
    #[serde(rename = "sub")]
    pub subject: String,
    /// The email, if the IdP gave one. It is a proof only when
    /// `email_verified` is `Some(true)`.
    pub email: Option<String>,
    /// The `email_verified` claim: `None` when the IdP sent none. A `domain:`
    /// rule needs `Some(true)` (CLOACINA-T-1066).
    pub email_verified: Option<bool>,
    /// The group or role memberships from the IdP (for example Keycloak `groups`).
    #[serde(default)]
    pub groups: Vec<String>,
}

/// The answer of the IdP at a group check (CLOACINA-T-1082).
#[derive(Debug)]
pub enum ClaimsCheck {
    /// The IdP answered with the current claims of the identity, and with a new
    /// refresh token when it rotated the old one.
    Current {
        claims: IdentityClaims,
        refresh_token: Option<String>,
    },
    /// The IdP refused the refresh token (`invalid_grant`): the login is over.
    Refused(String),
    /// The server could not reach the IdP, or could not read its answer.
    Unreachable(String),
}

/// Spends a stored refresh token at the IdP, and reads the claims of the
/// identity again (CLOACINA-T-1082). [`OidcProvider`] is the real one. Tests
/// use a mock.
#[async_trait::async_trait]
pub trait IdpClaimsCheck: Send + Sync {
    async fn check(&self, refresh_token: &str) -> ClaimsCheck;
}

/// The output of [`OidcProvider::complete_login`]: the claims, and the IdP
/// refresh token when the token response had one. The server never logs it.
pub struct CompletedLogin {
    pub claims: IdentityClaims,
    pub refresh_token: Option<String>,
}

/// What an allowlist rule matches an identity on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimMatch {
    /// The identity is a member of this group.
    Group(String),
    /// The email of the identity is in this domain (for example `acme.com`), and
    /// the IdP says that it verified the email.
    EmailDomain(String),
    /// An exact subject match (one person).
    Subject(String),
    /// The email of the identity is this address (case does not matter), and
    /// the IdP says that it verified the email (CLOACINA-T-1521). The members of the
    /// tenants file become such rules.
    Email(String),
}

/// One allowlist rule: a claim match grants a `{tenant, role}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingRule {
    pub claim: ClaimMatch,
    /// The tenant of the principal (`None`: global or public).
    pub tenant: Option<String>,
    /// The role in that tenant (`read`, `write` or `admin`).
    pub role: String,
    /// The highest priority that a login that matches this rule can set, from 0
    /// (the highest) to 10 (CLOACINA-T-1123). `None`: the default of the role.
    pub max_priority: Option<u8>,
}

impl MappingRule {
    fn matches(&self, claims: &IdentityClaims) -> bool {
        match &self.claim {
            ClaimMatch::Subject(s) => &claims.subject == s,
            ClaimMatch::Group(g) => claims.groups.iter().any(|cg| cg == g),
            // CLOACINA-T-1066: only an email the IdP says it verified. With
            // `email_verified` false or not sent, a person who can set the
            // email at the IdP could choose the domain of a rule.
            ClaimMatch::EmailDomain(d) => {
                claims.email_verified == Some(true)
                    && claims
                        .email
                        .as_deref()
                        .map(|e| email_in_domain(e, d))
                        .unwrap_or(false)
            }
            // CLOACINA-T-1521: the rule of CLOACINA-T-1066 holds here too.
            ClaimMatch::Email(address) => {
                claims.email_verified == Some(true)
                    && claims
                        .email
                        .as_deref()
                        .is_some_and(|e| e.eq_ignore_ascii_case(address))
            }
        }
    }
}

/// True when the domain part of `email` equals `domain` (case does not matter).
fn email_in_domain(email: &str, domain: &str) -> bool {
    email
        .rsplit_once('@')
        .map(|(_, d)| d.eq_ignore_ascii_case(domain))
        .unwrap_or(false)
}

/// The ordered allowlist. **The first rule that matches wins.** An identity
/// that matches no rule resolves to `None` (refused).
///
/// The allowlist has two parts (CLOACINA-T-1521):
///
/// - The rules of the tenants file: one `email:` rule for each member of
///   each tenant. The watch of the file replaces them at each change, with
///   no restart ([`replace_file_rules`](Self::replace_file_rules)).
/// - The rules of `CLOACINA_OIDC_MAP`, read at start.
///
/// The rules of the file come first. An exact email is the most specific
/// rule, and the file is the source of the members of its tenants. Thus a
/// member gets the role of the file in that tenant. A `domain:` or `group:`
/// rule of the map for the same tenant does not change it.
///
/// A clone shares the rules of the file with the original: login, refresh
/// and the priority check read one allowlist.
#[derive(Debug, Clone, Default)]
pub struct MappingPolicy {
    rules: Vec<MappingRule>,
    file_rules: Arc<std::sync::RwLock<Arc<Vec<MappingRule>>>>,
}

impl MappingPolicy {
    pub fn new(rules: Vec<MappingRule>) -> Self {
        Self {
            rules,
            file_rules: Arc::default(),
        }
    }

    /// Replace the rules of the tenants file (CLOACINA-T-1521). The next
    /// login and the next refresh read the new rules.
    pub fn replace_file_rules(&self, rules: Vec<MappingRule>) {
        let rules = Arc::new(rules);
        match self.file_rules.write() {
            Ok(mut current) => *current = rules,
            Err(e) => *e.into_inner() = rules,
        }
    }

    /// The rules of the tenants file, in order.
    pub fn file_rules(&self) -> Arc<Vec<MappingRule>> {
        self.file_rules
            .read()
            .map(|r| Arc::clone(&r))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }

    /// Each rule in the order of a match: the rules of the file, then the
    /// rules of the map.
    fn ordered(&self) -> Vec<MappingRule> {
        let mut all = self.file_rules().as_ref().clone();
        all.extend(self.rules.iter().cloned());
        all
    }

    /// Resolves an identity to a principal, or gives `None` if no rule matches.
    /// The provenance records `issuer` (`oidc:<issuer>:<sub>`).
    pub fn resolve(&self, claims: &IdentityClaims, issuer: &str) -> Option<ResolvedPrincipal> {
        self.ordered()
            .into_iter()
            .find(|r| r.matches(claims))
            .map(|r| ResolvedPrincipal {
                tenant: r.tenant.clone(),
                role: r.role.clone(),
                provenance: format!("oidc:{issuer}:{}", claims.subject),
                max_priority: r.max_priority,
            })
    }

    /// Resolves an identity to **all** the tenant memberships that it matches:
    /// one principal for each tenant. The first rule for each tenant wins, and
    /// `_` (global) counts as a tenant. Empty: refused. An OIDC login uses this.
    /// One sign-in can give access to some tenants, with a minted key for each.
    /// The UI lets the user select the tenant to enter.
    pub fn resolve_all(&self, claims: &IdentityClaims, issuer: &str) -> Vec<ResolvedPrincipal> {
        let mut seen: std::collections::HashSet<Option<String>> = std::collections::HashSet::new();
        let mut out = Vec::new();
        for r in self.ordered().into_iter().filter(|r| r.matches(claims)) {
            if seen.insert(r.tenant.clone()) {
                out.push(ResolvedPrincipal {
                    tenant: r.tenant.clone(),
                    role: r.role.clone(),
                    provenance: format!("oidc:{issuer}:{}", claims.subject),
                    max_priority: r.max_priority,
                });
            }
        }
        out
    }

    /// Builds the allowlist from `CLOACINA_OIDC_MAP` (a config that the god key owns, OQ-11).
    pub fn from_env() -> MappingPolicy {
        MappingPolicy::parse(&std::env::var("CLOACINA_OIDC_MAP").unwrap_or_default())
    }

    /// The faults of an allowlist that must stop the server: a rule whose role
    /// is not one that a person can hold (`read`, `write`, `admin`). A rule with
    /// an unknown role would grant nothing. A skip of that rule would let a later
    /// rule win for the same identity (CLOACINA-T-1055).
    pub fn check(raw: &str) -> Result<(), String> {
        // CLOACINA-T-1231: `parse` skips a clause it cannot read, and the
        // identities of that rule would get no membership, with nothing to
        // say why. Such a clause stops the start.
        let malformed: Vec<String> = raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|clause| !clause_is_well_formed(clause))
            .map(|clause| format!("{clause:?}"))
            .collect();
        if !malformed.is_empty() {
            return Err(format!(
                "a rule is not <group|domain|sub|email>:<name>=<tenant>:<role>[:<max_priority>]: {}",
                malformed.join(", ")
            ));
        }
        // CLOACINA-T-1123: a third field that is not a priority from 0 to 10
        // would drop the rule, and a later rule would win.
        let bad_limits: Vec<String> = raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter_map(|clause| {
                let (_, grant) = clause.split_once('=')?;
                let (_, role_and_limit) = grant.trim().split_once(':')?;
                let (_, limit) = role_and_limit.split_once(':')?;
                parse_rule_limit(limit)
                    .is_none()
                    .then(|| format!("{limit:?} in {clause:?}"))
            })
            .collect();
        if !bad_limits.is_empty() {
            return Err(format!(
                "a rule's priority limit is not a whole number from 0 to 10: {}",
                bad_limits.join(", ")
            ));
        }
        let bad: Vec<String> = MappingPolicy::parse(raw)
            .rules
            .iter()
            .filter(|r| {
                !crate::routes::authz::Role::parse(&r.role).is_some_and(|role| role.is_for_people())
            })
            .map(|r| format!("{:?}", r.role))
            .collect();
        if bad.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "a rule names a role that is not read, write or admin: {}",
                bad.join(", ")
            ))
        }
    }

    /// Parses a `;`-separated allowlist. Each rule is
    /// `<match>=<tenant>:<role>[:<max_priority>]`:
    ///
    /// - `<match>` is `group:NAME`, `domain:NAME`, `sub:NAME` or
    ///   `email:ADDRESS`.
    /// - `<tenant>` can be `_` for a global principal.
    /// - `<max_priority>` (CLOACINA-T-1123) is the highest priority that a login
    ///   that matches can set, 0 to 10.
    ///
    /// A `domain:` or `email:` rule matches only an identity with
    /// `email_verified` true. This function skips a clause with a bad shape.
    /// [`check`](Self::check) refuses it at start. Example:
    /// `group:acme-admins=acme:admin;group:acme-ops=acme:write:2;domain:acme.com=acme:write`.
    pub fn parse(raw: &str) -> MappingPolicy {
        let mut rules = Vec::new();
        for clause in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let Some((matcher, grant)) = clause.split_once('=') else {
                continue;
            };
            let claim = match matcher.trim().split_once(':') {
                Some(("group", v)) => ClaimMatch::Group(v.trim().to_string()),
                Some(("domain", v)) => ClaimMatch::EmailDomain(v.trim().to_string()),
                Some(("sub", v)) => ClaimMatch::Subject(v.trim().to_string()),
                Some(("email", v)) => ClaimMatch::Email(v.trim().to_string()),
                _ => continue,
            };
            let Some((tenant, role)) = grant.trim().split_once(':') else {
                continue;
            };
            let tenant = match tenant.trim() {
                "_" | "" => None,
                t => Some(t.to_string()),
            };
            let (role, max_priority) = match role.split_once(':') {
                Some((role, limit)) => match parse_rule_limit(limit) {
                    Some(limit) => (role, Some(limit)),
                    None => continue,
                },
                None => (role, None),
            };
            rules.push(MappingRule {
                claim,
                tenant,
                role: role.trim().to_string(),
                max_priority,
            });
        }
        MappingPolicy::new(rules)
    }

    /// The rules of `CLOACINA_OIDC_MAP`, in order.
    pub fn rules(&self) -> &[MappingRule] {
        &self.rules
    }
}

/// True when `clause` has the shape that `parse` reads: a `group:`,
/// `domain:`, `sub:` or `email:` match with a name, `=`, and `<tenant>:<role>`
/// (CLOACINA-T-1231). Other checks examine the role and the priority limit.
fn clause_is_well_formed(clause: &str) -> bool {
    let Some((matcher, grant)) = clause.split_once('=') else {
        return false;
    };
    let name_ok = match matcher.trim().split_once(':') {
        Some(("group" | "domain" | "sub" | "email", v)) => !v.trim().is_empty(),
        _ => false,
    };
    name_ok && grant.trim().contains(':')
}

/// The third field of a rule: a priority from 0 to 10 (CLOACINA-T-1123).
fn parse_rule_limit(raw: &str) -> Option<u8> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .and_then(|n| cloacina_api_types::validate_priority(n).ok())
}

// ---------------------------------------------------------------------------
// Relying party — discovery + the authorization-code/PKCE flow (CLOACINA-T-0789/
// 0790), built on the `openidconnect` crate against the configured issuer.
// ---------------------------------------------------------------------------

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
// The reqwest openidconnect implements its HTTP client for (CLOACINA-T-0960):
// openidconnect 4 / oauth2 5 are on reqwest 0.12.
use openidconnect::reqwest;
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, OAuth2TokenResponse,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, RefreshToken, RequestTokenError, Scope,
    TokenResponse,
};

/// A discovered OIDC relying party. It holds the cached provider metadata
/// (with the JWKS and the endpoints), the settings and an HTTP client. The
/// `openidconnect` `CoreClient` is generic over its type state. Thus the code
/// builds it **inline** for each request from `metadata`, and does not store
/// it here.
pub struct OidcProvider {
    pub metadata: CoreProviderMetadata,
    pub config: OidcConfig,
    pub http: reqwest::Client,
}

impl OidcProvider {
    /// Discovers the metadata and the JWKS of the issuer, and builds a relying
    /// party. The server calls it once at start when `OidcConfig::from_env()` is
    /// `Some`.
    pub async fn discover(config: OidcConfig) -> Result<Arc<OidcProvider>, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("oidc http client: {e}"))?;
        let issuer = IssuerUrl::new(config.issuer_url.clone())
            .map_err(|e| format!("oidc issuer url: {e}"))?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &http)
            .await
            .map_err(|e| format!("oidc discovery failed: {e}"))?;
        Ok(Arc::new(OidcProvider {
            metadata,
            config,
            http,
        }))
    }

    /// Begins a login. It builds the authorization-code and PKCE URL, with a new
    /// state and nonce. The caller keeps `(state, nonce, pkce_verifier)` in the
    /// [`LoginFlowStore`] and redirects the browser to `auth_url`.
    pub fn begin_login(&self) -> Result<LoginStart, String> {
        let client = self.client()?;
        let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
        let mut req = client.authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        );
        for s in &self.config.scopes {
            if s != "openid" {
                req = req.add_scope(Scope::new(s.clone()));
            }
        }
        let (auth_url, csrf, nonce) = req.set_pkce_challenge(pkce_challenge).url();
        Ok(LoginStart {
            auth_url: auth_url.to_string(),
            state: csrf.secret().clone(),
            nonce: nonce.secret().clone(),
            pkce_verifier: pkce_verifier.into_secret(),
        })
    }

    /// Completes a login. It exchanges the code, with the kept PKCE verifier. It
    /// validates the ID token: the signature through the JWKS, `iss`, `aud`,
    /// `exp` and the nonce. Then it reads the identity claims. The caller maps
    /// them to a principal.
    pub async fn complete_login(
        &self,
        code: String,
        nonce: String,
        pkce_verifier: String,
    ) -> Result<CompletedLogin, String> {
        let client = self.client()?;
        let token_response = client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|e| format!("exchange_code: {e}"))?
            .set_pkce_verifier(PkceCodeVerifier::new(pkce_verifier))
            .request_async(&self.http)
            .await
            .map_err(|e| format!("token exchange failed: {e}"))?;
        let refresh_token = token_response.refresh_token().map(|t| t.secret().clone());

        let id_token = token_response
            .id_token()
            .ok_or_else(|| "no id_token in token response".to_string())?;
        let verifier = client.id_token_verifier();
        let nonce = Nonce::new(nonce);
        let claims = id_token
            .claims(&verifier, &nonce)
            .map_err(|e| format!("id_token validation failed: {e}"))?;

        let subject = claims.subject().as_str().to_string();
        let email = claims.email().map(|e| e.as_str().to_string());
        let email_verified = claims.email_verified();
        // `groups` is a non-standard claim Dex/Keycloak include; read it from
        // the *already-validated* JWT payload (signature/iss/aud/exp/nonce all
        // checked above) rather than fighting the typed additional-claims path.
        let groups = extract_groups(&id_token.to_string());

        Ok(CompletedLogin {
            claims: IdentityClaims {
                subject,
                email,
                email_verified,
                groups,
            },
            refresh_token,
        })
    }

    /// Reads the claims from the userinfo endpoint with an access token. This is
    /// for the answer of a refresh grant that has no ID token (CLOACINA-T-1082).
    async fn userinfo_claims(&self, access_token: &str) -> Result<IdentityClaims, String> {
        let url = self
            .metadata
            .userinfo_endpoint()
            .ok_or_else(|| {
                "no ID token in the refresh answer and no userinfo endpoint".to_string()
            })?
            .url()
            .clone();
        let response = self
            .http
            .get(url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("userinfo request: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("userinfo answered {}", response.status()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| format!("userinfo body: {e}"))?;
        serde_json::from_slice::<IdentityClaims>(&body)
            .map_err(|e| format!("userinfo is not a JSON claims object: {e}"))
    }
}

#[async_trait::async_trait]
impl IdpClaimsCheck for OidcProvider {
    /// Spends the refresh token at the token endpoint. The groups come from the
    /// new ID token, else from userinfo. The function checks the signature, `iss`,
    /// `aud` and `exp` of the new ID token. A refreshed ID token carries no login
    /// nonce.
    async fn check(&self, refresh_token: &str) -> ClaimsCheck {
        let client = match self.client() {
            Ok(c) => c,
            Err(e) => return ClaimsCheck::Unreachable(e),
        };
        let token = RefreshToken::new(refresh_token.to_string());
        let request = match client.exchange_refresh_token(&token) {
            Ok(r) => r,
            Err(e) => return ClaimsCheck::Unreachable(format!("no token endpoint: {e}")),
        };
        let response = match request.request_async(&self.http).await {
            Ok(r) => r,
            Err(RequestTokenError::ServerResponse(err))
                if *err.error() == openidconnect::core::CoreErrorResponseType::InvalidGrant =>
            {
                return ClaimsCheck::Refused(format!("{err}"));
            }
            Err(e) => return ClaimsCheck::Unreachable(format!("refresh grant: {e}")),
        };
        let new_refresh = response.refresh_token().map(|t| t.secret().clone());
        let claims = match response.id_token() {
            Some(id_token) => {
                let verifier = client.id_token_verifier();
                match id_token.claims(&verifier, |_: Option<&Nonce>| Ok(())) {
                    Ok(c) => IdentityClaims {
                        subject: c.subject().as_str().to_string(),
                        email: c.email().map(|e| e.as_str().to_string()),
                        email_verified: c.email_verified(),
                        groups: extract_groups(&id_token.to_string()),
                    },
                    Err(e) => {
                        return ClaimsCheck::Unreachable(format!(
                            "refreshed id_token validation failed: {e}"
                        ));
                    }
                }
            }
            None => match self.userinfo_claims(response.access_token().secret()).await {
                Ok(c) => c,
                Err(e) => return ClaimsCheck::Unreachable(e),
            },
        };
        ClaimsCheck::Current {
            claims,
            refresh_token: new_refresh,
        }
    }
}

impl OidcProvider {
    /// Builds the `openidconnect` client from the cached metadata. The v4
    /// `CoreClient` is generic over its type state. A stored field or a return
    /// type would have to name the full type. Both callers use the client
    /// locally, so the compiler infers the type.
    fn client(
        &self,
    ) -> Result<
        openidconnect::core::CoreClient<
            openidconnect::EndpointSet,
            openidconnect::EndpointNotSet,
            openidconnect::EndpointNotSet,
            openidconnect::EndpointNotSet,
            openidconnect::EndpointMaybeSet,
            openidconnect::EndpointMaybeSet,
        >,
        String,
    > {
        Ok(CoreClient::from_provider_metadata(
            self.metadata.clone(),
            ClientId::new(self.config.client_id.clone()),
            Some(ClientSecret::new(self.config.client_secret.clone())),
        )
        .set_redirect_uri(
            RedirectUrl::new(self.config.redirect_uri.clone()).map_err(|e| e.to_string())?,
        ))
    }
}

/// The output of [`OidcProvider::begin_login`].
pub struct LoginStart {
    pub auth_url: String,
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
}

struct LoginFlowEntry {
    nonce: String,
    pkce_verifier: String,
    expires_at: Instant,
}

/// A short-lived, single-use store for the state of logins in progress
/// (`state -> nonce + PKCE verifier`). **Postgres holds it when the caller
/// gives a `Database`** (CLOACINA-T-0801, NFR-003). The callback can arrive at a
/// different replica than the one that began the login. Without a database,
/// the store is in memory (tests, or a single process).
pub struct LoginFlowStore {
    db: Option<cloacina::database::Database>,
    memory: tokio::sync::Mutex<HashMap<String, LoginFlowEntry>>,
    ttl: Duration,
}

impl LoginFlowStore {
    /// An in-memory store (a single process, or tests).
    pub fn new(ttl: Duration) -> Self {
        Self {
            db: None,
            memory: tokio::sync::Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// A store in Postgres (safe with more than one replica, NFR-003).
    pub fn with_db(db: cloacina::database::Database, ttl: Duration) -> Self {
        Self {
            db: Some(db),
            memory: tokio::sync::Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Keeps a flow by its `state`, for the TTL.
    pub async fn put(&self, state: String, nonce: String, pkce_verifier: String) {
        if let Some(db) = &self.db {
            let secs = self.ttl.as_secs().min(i64::MAX as u64) as i64;
            let expires_at = chrono::Utc::now() + chrono::Duration::seconds(secs);
            let dal = cloacina::dal::DAL::new(db.clone());
            if let Err(e) = dal
                .oidc_login_flows()
                .put(state, nonce, pkce_verifier, expires_at)
                .await
            {
                tracing::warn!("oidc login-flow persist failed: {e}");
            }
        } else {
            let mut g = self.memory.lock().await;
            let now = Instant::now();
            g.retain(|_, e| e.expires_at > now);
            g.insert(
                state,
                LoginFlowEntry {
                    nonce,
                    pkce_verifier,
                    expires_at: now + self.ttl,
                },
            );
        }
    }

    /// Takes the flow of `state` (single use). `None` if it is unknown or its TTL is over.
    pub async fn take(&self, state: &str) -> Option<(String, String)> {
        if let Some(db) = &self.db {
            let dal = cloacina::dal::DAL::new(db.clone());
            match dal.oidc_login_flows().take(state).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("oidc login-flow lookup failed: {e}");
                    None
                }
            }
        } else {
            let mut g = self.memory.lock().await;
            g.remove(state)
                .filter(|e| e.expires_at > Instant::now())
                .map(|e| (e.nonce, e.pkce_verifier))
        }
    }
}

/// Reads the `groups` claim from the payload of a JWT that the caller validated.
fn extract_groups(jwt: &str) -> Vec<String> {
    use base64::Engine;
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() < 2 {
        return Vec::new();
    }
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[1]) else {
        return Vec::new();
    };
    #[derive(serde::Deserialize)]
    struct Payload {
        #[serde(default)]
        groups: Vec<String>,
    }
    serde_json::from_slice::<Payload>(&bytes)
        .map(|p| p.groups)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(sub: &str, email: Option<&str>, groups: &[&str]) -> IdentityClaims {
        IdentityClaims {
            subject: sub.to_string(),
            email: email.map(str::to_string),
            // The IdP says the email is proven, as Dex does for its users.
            email_verified: email.map(|_| true),
            groups: groups.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn with_email_verified(mut c: IdentityClaims, v: Option<bool>) -> IdentityClaims {
        c.email_verified = v;
        c
    }

    fn policy() -> MappingPolicy {
        MappingPolicy::new(vec![
            MappingRule {
                claim: ClaimMatch::Group("acme-admins".into()),
                tenant: Some("acme".into()),
                role: "admin".into(),
                max_priority: None,
            },
            MappingRule {
                claim: ClaimMatch::EmailDomain("acme.com".into()),
                tenant: Some("acme".into()),
                role: "write".into(),
                max_priority: None,
            },
            MappingRule {
                claim: ClaimMatch::Subject("sub-root".into()),
                tenant: None,
                role: "admin".into(),
                max_priority: None,
            },
        ])
    }

    /// CLOACINA-T-1123: the third field of a rule is the highest priority that a
    /// login that matches can set. A value that is not 0 to 10 stops the start.
    #[test]
    fn a_rule_may_carry_a_priority_limit() {
        let policy = MappingPolicy::parse("group:ops=acme:write:2;group:dev=acme:write");
        let rules = policy.rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].role, "write");
        assert_eq!(rules[0].max_priority, Some(2));
        assert_eq!(rules[1].max_priority, None);
        let p = policy
            .resolve(&claims("s", None, &["ops"]), "https://idp.example")
            .expect("mapped");
        assert_eq!(p.max_priority, Some(2));

        assert!(MappingPolicy::check("group:ops=acme:write:2").is_ok());
        let err = MappingPolicy::check("group:ops=acme:write:11").unwrap_err();
        assert!(err.contains("priority limit"), "{err}");
        assert!(MappingPolicy::check("group:ops=acme:write:x").is_err());
        // A rule with a bad limit is not used.
        assert!(
            MappingPolicy::parse("group:ops=acme:write:11")
                .rules()
                .is_empty()
        );
    }

    #[test]
    fn group_match_resolves_tenant_and_role() {
        let p = policy()
            .resolve(
                &claims("u1", Some("u1@x.com"), &["acme-admins"]),
                "https://idp",
            )
            .expect("mapped");
        assert_eq!(p.tenant.as_deref(), Some("acme"));
        assert_eq!(p.role, "admin");
        assert_eq!(p.provenance, "oidc:https://idp:u1");
    }

    #[test]
    fn email_domain_match() {
        let p = policy()
            .resolve(&claims("u2", Some("bob@ACME.com"), &[]), "iss")
            .expect("mapped");
        assert_eq!(p.tenant.as_deref(), Some("acme"));
        assert_eq!(p.role, "write");
    }

    /// CLOACINA-T-1066: an email that the IdP did not prove matches no `domain:`
    /// rule. Thus a person cannot type a domain into a profile and get a role.
    #[test]
    fn domain_rule_refuses_an_email_that_is_not_verified() {
        let c = with_email_verified(claims("u2", Some("bob@acme.com"), &[]), Some(false));
        assert!(policy().resolve(&c, "iss").is_none());
        assert!(policy().resolve_all(&c, "iss").is_empty());
    }

    /// CLOACINA-T-1066: no `email_verified` claim is not a proof.
    #[test]
    fn domain_rule_refuses_an_email_with_no_verified_claim() {
        let c = with_email_verified(claims("u2", Some("bob@acme.com"), &[]), None);
        assert!(policy().resolve(&c, "iss").is_none());
        assert!(policy().resolve_all(&c, "iss").is_empty());
    }

    /// CLOACINA-T-1066: `group:` and `sub:` rules do not read the email.
    #[test]
    fn group_and_subject_rules_do_not_need_a_verified_email() {
        let g = with_email_verified(
            claims("u1", Some("u1@acme.com"), &["acme-admins"]),
            Some(false),
        );
        let p = policy().resolve(&g, "iss").expect("mapped by the group");
        assert_eq!(p.role, "admin");
        // The group rule gives the only membership: the domain rule adds none.
        assert_eq!(policy().resolve_all(&g, "iss").len(), 1);

        let s = with_email_verified(claims("sub-root", Some("r@acme.com"), &[]), None);
        let all = policy().resolve_all(&s, "iss");
        assert_eq!(all.len(), 1);
        assert!(all[0].tenant.is_none());
    }

    #[test]
    fn subject_match_global() {
        let p = policy()
            .resolve(&claims("sub-root", None, &[]), "iss")
            .expect("mapped");
        assert!(p.tenant.is_none());
        assert_eq!(p.role, "admin");
    }

    #[test]
    fn first_rule_wins() {
        // Both group (admin) and domain (write) match; the group rule is first.
        let p = policy()
            .resolve(&claims("u3", Some("c@acme.com"), &["acme-admins"]), "iss")
            .unwrap();
        assert_eq!(p.role, "admin");
    }

    #[test]
    fn unmapped_identity_denied() {
        assert!(
            policy()
                .resolve(&claims("nobody", Some("x@other.org"), &["randos"]), "iss")
                .is_none()
        );
    }

    #[test]
    fn scopes_default_and_parse() {
        assert!(parse_scopes(None).contains(&"openid".to_string()));
        assert!(parse_scopes(Some("  ")).contains(&"groups".to_string()));
        assert_eq!(parse_scopes(Some("openid, email")), vec!["openid", "email"]);
    }

    /// CLOACINA-T-1231: a rule that does not parse stops the server at start.
    /// The error names the rule.
    #[test]
    fn check_refuses_a_rule_that_does_not_parse() {
        for bad in [
            "group:ops",
            "ops=acme:write",
            "team:ops=acme:write",
            "group:ops=acme",
            "group:=acme:write",
            "group:a=acme:read;domain acme.com=acme:write",
        ] {
            let err = MappingPolicy::check(bad).unwrap_err();
            let clause = bad.rsplit(';').next().unwrap();
            assert!(err.contains(&format!("{clause:?}")), "{bad}: {err}");
        }
    }

    /// CLOACINA-T-1055: a rule with a role that a person cannot hold stops the
    /// server at start.
    #[test]
    fn check_refuses_a_rule_with_a_role_that_is_not_read_write_or_admin() {
        assert!(MappingPolicy::check("").is_ok());
        assert!(
            MappingPolicy::check(
                "group:acme-admins=acme:admin;domain:acme.com=acme:write;sub:robin=_:read"
            )
            .is_ok()
        );
        for bad in [
            "group:ops=acme:owner",
            "group:ops=acme:Admin",
            // `agent` is for API keys only.
            "group:runners=acme:agent",
            "group:a=acme:read;group:b=acme:superuser",
        ] {
            let err = MappingPolicy::check(bad).unwrap_err();
            assert!(err.contains("read, write or admin"), "{bad}: {err}");
        }
    }

    #[test]
    fn parse_allowlist_from_string() {
        let p = MappingPolicy::parse(
            "group:acme-admins=acme:admin; domain:acme.com=acme:write; sub:root=_:admin; garbage",
        );
        let admin = p
            .resolve(&claims("x", None, &["acme-admins"]), "i")
            .unwrap();
        assert_eq!(admin.tenant.as_deref(), Some("acme"));
        assert_eq!(admin.role, "admin");
        assert_eq!(
            p.resolve(&claims("y", Some("y@acme.com"), &[]), "i")
                .unwrap()
                .role,
            "write"
        );
        assert!(
            p.resolve(&claims("root", None, &[]), "i")
                .unwrap()
                .tenant
                .is_none()
        );
        assert!(p.resolve(&claims("z", None, &[]), "i").is_none());
    }

    #[test]
    fn resolve_all_one_membership_per_tenant() {
        let p = MappingPolicy::parse(
            "domain:acme.com=acme:admin; domain:acme.com=public:read; group:x=acme:read",
        );
        let ms = p.resolve_all(&claims("u", Some("u@acme.com"), &["x"]), "i");
        // acme (first rule wins → admin; the later acme rule is deduped) + public.
        assert_eq!(ms.len(), 2);
        let acme = ms
            .iter()
            .find(|m| m.tenant.as_deref() == Some("acme"))
            .unwrap();
        assert_eq!(acme.role, "admin");
        assert!(
            ms.iter()
                .any(|m| m.tenant.as_deref() == Some("public") && m.role == "read")
        );
        assert!(
            p.resolve_all(&claims("z", Some("z@nope.org"), &[]), "i")
                .is_empty()
        );
    }

    fn email_rule(email: &str, tenant: &str, role: &str) -> MappingRule {
        MappingRule {
            claim: ClaimMatch::Email(email.into()),
            tenant: Some(tenant.into()),
            role: role.into(),
            max_priority: None,
        }
    }

    /// CLOACINA-T-1521: an `email:` rule matches the whole address, without
    /// case, and nothing else.
    #[test]
    fn an_email_rule_matches_the_exact_address_without_case() {
        let policy = MappingPolicy::new(vec![email_rule("Alice@Acme.com", "acme", "admin")]);
        let p = policy
            .resolve(&claims("u1", Some("alice@ACME.COM"), &[]), "iss")
            .expect("mapped");
        assert_eq!(p.tenant.as_deref(), Some("acme"));
        assert_eq!(p.role, "admin");
        for other in [
            "bob@acme.com",
            "alice@acme.com.example.org",
            "malice@acme.com",
            "alice@sub.acme.com",
            "alice",
        ] {
            assert!(
                policy
                    .resolve(&claims("u1", Some(other), &[]), "iss")
                    .is_none(),
                "{other}"
            );
        }
        assert!(policy.resolve(&claims("u1", None, &[]), "iss").is_none());
    }

    /// CLOACINA-T-1521: as a `domain:` rule (CLOACINA-T-1066), an `email:`
    /// rule needs `email_verified` true.
    #[test]
    fn an_email_rule_needs_a_verified_email() {
        let policy = MappingPolicy::new(vec![email_rule("alice@acme.com", "acme", "read")]);
        for verified in [Some(false), None] {
            let c = with_email_verified(claims("u1", Some("alice@acme.com"), &[]), verified);
            assert!(policy.resolve(&c, "iss").is_none(), "{verified:?}");
            assert!(policy.resolve_all(&c, "iss").is_empty(), "{verified:?}");
        }
    }

    /// CLOACINA-T-1521: `CLOACINA_OIDC_MAP` reads an `email:` rule.
    #[test]
    fn the_map_reads_an_email_rule() {
        let raw = "email:alice@acme.com=acme:admin:3;email:bob@acme.com=beta:read";
        assert!(MappingPolicy::check(raw).is_ok());
        let policy = MappingPolicy::parse(raw);
        assert_eq!(
            policy.rules(),
            &[
                MappingRule {
                    claim: ClaimMatch::Email("alice@acme.com".into()),
                    tenant: Some("acme".into()),
                    role: "admin".into(),
                    max_priority: Some(3),
                },
                email_rule("bob@acme.com", "beta", "read"),
            ]
        );
        let err = MappingPolicy::check("email:=acme:read").unwrap_err();
        assert!(err.contains("email"), "{err}");
    }

    /// CLOACINA-T-1521: the rules of the tenants file come before the rules
    /// of the map. A replace takes the old file rules away. The map stays.
    #[test]
    fn the_file_rules_join_the_map_and_a_replace_takes_the_old_ones_away() {
        let policy = Arc::new(MappingPolicy::parse(
            "domain:acme.com=acme:read;group:ops=other:write",
        ));
        // The login, the refresh and the priority check hold clones.
        let shared = Arc::clone(&policy);
        let alice = claims("u1", Some("alice@acme.com"), &["ops"]);
        let bob = claims("u2", Some("bob@acme.com"), &[]);

        policy.replace_file_rules(vec![
            email_rule("alice@acme.com", "acme", "admin"),
            email_rule("alice@acme.com", "beta", "write"),
        ]);
        let mut all: Vec<(Option<String>, String)> = shared
            .resolve_all(&alice, "iss")
            .into_iter()
            .map(|p| (p.tenant, p.role))
            .collect();
        all.sort();
        assert_eq!(
            all,
            vec![
                (Some("acme".into()), "admin".into()),
                (Some("beta".into()), "write".into()),
                (Some("other".into()), "write".into()),
            ]
        );
        let b = shared.resolve_all(&bob, "iss");
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].role, "read");

        policy.replace_file_rules(vec![]);
        let mut all: Vec<(Option<String>, String)> = shared
            .resolve_all(&alice, "iss")
            .into_iter()
            .map(|p| (p.tenant, p.role))
            .collect();
        all.sort();
        assert_eq!(
            all,
            vec![
                (Some("acme".into()), "read".into()),
                (Some("other".into()), "write".into()),
            ]
        );
        assert_eq!(shared.rules().len(), 2);
    }

    /// Live discovery against the Dex sidecar. It does not run by default. To
    /// run it, start Dex with
    /// `docker compose -f docker/docker-compose.demo.yml up -d dex`. Then run
    /// `cargo test -p cloacina-server --lib oidc -- --ignored`.
    #[tokio::test]
    #[ignore = "requires a live issuer (Dex)"]
    async fn discovers_against_live_issuer() {
        let issuer = std::env::var("CLOACINA_OIDC_ISSUER")
            .unwrap_or_else(|_| "http://localhost:5556/dex".to_string());
        let cfg = OidcConfig {
            issuer_url: issuer,
            client_id: "cloacina".to_string(),
            client_secret: "cloacina-dex-secret".to_string(),
            redirect_uri: "http://localhost:8080/v1/auth/callback".to_string(),
            scopes: parse_scopes(None),
        };
        let provider = OidcProvider::discover(cfg)
            .await
            .expect("discovery should succeed against Dex");
        assert!(
            provider.metadata.token_endpoint().is_some(),
            "discovered metadata must carry a token endpoint"
        );
    }

    /// Live: discovers against Dex and builds the real authorization URL. It
    /// asserts that the URL carries PKCE, the state, the nonce and the requested
    /// scopes. It does not run by default, because it needs Dex. Run:
    /// `... oidc -- --ignored`.
    #[tokio::test]
    #[ignore = "requires a live issuer (Dex)"]
    async fn begins_login_against_live_issuer() {
        let cfg = OidcConfig {
            issuer_url: "http://localhost:5556/dex".to_string(),
            client_id: "cloacina".to_string(),
            client_secret: "cloacina-dex-secret".to_string(),
            redirect_uri: "http://localhost:8080/v1/auth/callback".to_string(),
            scopes: parse_scopes(None),
        };
        let provider = OidcProvider::discover(cfg).await.expect("discover");
        let start = provider.begin_login().expect("begin_login");
        assert!(
            start.auth_url.starts_with("http://localhost:5556/dex/auth"),
            "auth_url should point at Dex's authorize endpoint: {}",
            start.auth_url
        );
        assert!(start.auth_url.contains("code_challenge="));
        assert!(start.auth_url.contains("code_challenge_method=S256"));
        assert!(start.auth_url.contains("state="));
        assert!(start.auth_url.contains("nonce="));
        assert!(start.auth_url.contains("groups"));
        assert!(!start.state.is_empty() && !start.pkce_verifier.is_empty());
    }
}
