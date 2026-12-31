use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    error::{OciError, OciErrorCode},
    path::OciRepoName,
};
use crate::{
    auth::{Principal, personal_tokens::Scope as PatScope},
    cells::{
        Address, Error as CellError,
        directory::{IdentityKey, organizations::ResolveOrganizationHandle},
        organization::{
            Caller, GetOrganization, Role as OrgRole,
            teams::{GetRepositoryTeamAccess, RepositoryTeams},
        },
        package_registry::{
            PublisherTeams, RegistryRecord, RegistryVisibility,
            tokens::{TokenScope, VerifyToken, VerifyTokenInput},
        },
    },
    packages::{
        ECOSYSTEM_OCI, PackageError, cells, parse_token_secret, registry_for_route,
        resolve_registry, verify_registry_token,
    },
    server::Server,
};

const JWT_TTL_SECS: u64 = 300;
// Each scope costs a catalog lookup, even for anonymous callers. Clients send the
// target plus one scope per cross-repository mount source, well under this bound.
const MAX_TOKEN_SCOPES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OciAction {
    Pull,
    Push,
    Delete,
}

impl OciAction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pull => "pull",
            Self::Push => "push",
            Self::Delete => "delete",
        }
    }
}

pub(crate) struct AuthorizedOci {
    pub grant: PublishGrant,
    pub registry: RegistryRecord,
    pub actor: String,
}

pub(crate) enum PublishGrant {
    Anonymous,
    Registry,
    Personal(Uuid, OciAction),
    Owner(Principal),
}

impl PublishGrant {
    // Membership and PAT state are outside the registry transaction. Read them
    // after the body has landed, immediately before dispatching the commit.
    pub(crate) async fn commit<T>(
        &self,
        server: &Server,
        registry: &RegistryRecord,
        command: impl Future<Output = crate::cells::Result<T>>,
        discard: impl Future<Output = ()>,
    ) -> Result<T, PackageError> {
        if let Err(error) = self.recheck(server, registry).await {
            discard.await;
            return Err(error);
        }
        // A timeout can hide a committed publication. Only a definite
        // refusal permits dropping this locator without checking a receipt.
        let result = command.await;
        if matches!(result, Err(CellError::AccessDenied)) {
            discard.await;
        }
        result.map_err(PackageError::Cell)
    }

    pub(in crate::packages) async fn recheck(
        &self,
        server: &Server,
        registry: &RegistryRecord,
    ) -> Result<(), PackageError> {
        let denied = PackageError::Cell(CellError::AccessDenied);
        match self {
            Self::Anonymous => Err(denied),
            // The registry Cell checks this grant atomically with publication.
            Self::Registry => Ok(()),
            Self::Owner(principal) => {
                // Organization membership can outlive the session that started the upload.
                if !principal.is_admitted(server).await {
                    return Err(denied);
                }
                authorize_owner_management(server, principal, &registry.owner, true).await?;
                Ok(())
            }
            Self::Personal(id, action) => {
                let auth = server.auth.as_ref().ok_or(PackageError::Unavailable)?;
                let Some(principal) = auth
                    .personal_token_grant(*id)
                    .await
                    .map_err(|_| PackageError::Unavailable)?
                else {
                    return Err(denied);
                };
                let allowed = pat_allowed_actions(server, &principal, registry, &[*action])
                    .await
                    .map_err(|_| PackageError::Unavailable)?;
                if allowed.is_empty() {
                    return Err(denied);
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccessGrant {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OciTokenClaims {
    iss: String,
    sub: String,
    aud: String,
    exp: u64,
    iat: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registry_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pat_id: Option<Uuid>,
    #[serde(default)]
    anonymous: bool,
    #[serde(default)]
    access: Vec<AccessGrant>,
}

#[derive(Serialize)]
struct TokenReply {
    token: String,
    access_token: String,
    expires_in: u64,
    issued_at: String,
}

enum BasicCred {
    None,
    Invalid,
    PackageToken {
        raw: String,
        registry_id: Uuid,
        token_id: Uuid,
        digest: [u8; 32],
    },
    PersonalToken(Principal),
}

pub(crate) async fn token_endpoint(
    State(server): State<Arc<Server>>,
    request: Request,
) -> Result<Response, OciError> {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost")
        .to_owned();
    let query = parts.uri.query().unwrap_or("");
    let mut service = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "service")
        .map(|(_, v)| v.into_owned());
    let mut scopes: Vec<String> = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "scope")
        .flat_map(|(_, v)| {
            v.split_whitespace()
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut form_password: Option<String> = None;

    if parts.method == axum::http::Method::POST {
        let raw_body = axum::body::to_bytes(body, 16 * 1024)
            .await
            .map_err(|_| OciError::unauthorized(None))?;
        let mut grant_type: Option<String> = None;
        for (key, value) in url::form_urlencoded::parse(&raw_body) {
            match key.as_ref() {
                "service" if service.is_none() => {
                    service = Some(value.into_owned());
                }
                "scope" => {
                    scopes.extend(value.split_whitespace().map(ToOwned::to_owned));
                }
                "grant_type" => {
                    grant_type = Some(value.into_owned());
                }
                "password" if !value.is_empty() => {
                    form_password = Some(value.into_owned());
                }
                _ => {}
            }
        }
        if let Some(grant) = grant_type.as_deref()
            && grant != "password"
        {
            return Err(OciError::unauthorized(None));
        }
    }

    scopes.sort_unstable();
    scopes.dedup();
    if scopes.len() > MAX_TOKEN_SCOPES {
        return Err(OciError::new(
            OciErrorCode::Denied,
            "too many scopes requested",
        ));
    }
    let service = service.unwrap_or_else(|| host.clone());
    let cred = if headers.contains_key(header::AUTHORIZATION) {
        parse_basic_credentials(&server, &headers).await
    } else if let Some(password) = form_password.as_deref() {
        parse_password_credential(&server, password).await
    } else {
        BasicCred::None
    };
    if matches!(cred, BasicCred::Invalid) {
        return Err(OciError::unauthorized(None));
    }

    let now = now_secs()?;
    let mut granted_access = Vec::new();
    let mut subject = "anonymous".to_owned();
    let mut bound_registry_id = None;
    let mut bound_token_id = None;
    let mut bound_token_digest = None;
    let mut pat_id = None;
    let mut anonymous = false;

    match &cred {
        BasicCred::PackageToken {
            raw,
            registry_id,
            token_id,
            digest,
        } => {
            let Some(verified) = verify_registry_token(&server, *registry_id, raw).await? else {
                return Err(OciError::unauthorized(None));
            };
            subject = format!("token:{}", verified.token_id);
            bound_registry_id = Some(*registry_id);
            bound_token_id = Some(*token_id);
            bound_token_digest = Some(crate::packages::storage::hex_lower(digest));
            for scope_str in &scopes {
                let Some((repo, actions)) = parse_scope(scope_str) else {
                    continue;
                };
                let Some(record) = load_registry_for_repo(&server, &repo).await? else {
                    continue;
                };
                if record.id != *registry_id {
                    continue;
                }
                let allowed: Vec<String> = actions
                    .into_iter()
                    .filter(|action| scope_allows_action(verified.scope, *action))
                    .map(|action| action.as_str().to_owned())
                    .collect();
                if !allowed.is_empty() {
                    granted_access.push(AccessGrant {
                        kind: "repository".into(),
                        name: repo.full_name(),
                        actions: allowed,
                    });
                }
            }
        }
        BasicCred::PersonalToken(principal) => {
            let (Some(identity), Some(token)) = (principal.identity(), principal.personal_token())
            else {
                return Err(OciError::unauthorized(None));
            };
            subject = format!("{}:{}", identity.issuer, identity.subject);
            pat_id = Some(token.grant_identity().0);
            for scope_str in &scopes {
                let Some((repo, actions)) = parse_scope(scope_str) else {
                    continue;
                };
                let Some(record) = load_registry_for_repo(&server, &repo).await? else {
                    continue;
                };
                let allowed = pat_allowed_actions(&server, principal, &record, &actions).await?;
                if !allowed.is_empty() {
                    granted_access.push(AccessGrant {
                        kind: "repository".into(),
                        name: repo.full_name(),
                        actions: allowed.into_iter().map(|a| a.as_str().to_owned()).collect(),
                    });
                }
            }
        }
        BasicCred::None => {
            if scopes.is_empty() {
                return Err(OciError::unauthorized(None));
            }
            anonymous = true;
            for scope_str in &scopes {
                let Some((repo, actions)) = parse_scope(scope_str) else {
                    continue;
                };
                let Some(record) = load_registry_for_repo(&server, &repo).await? else {
                    continue;
                };
                if record.visibility == RegistryVisibility::Public
                    && actions.contains(&OciAction::Pull)
                {
                    granted_access.push(AccessGrant {
                        kind: "repository".into(),
                        name: repo.full_name(),
                        actions: vec!["pull".into()],
                    });
                }
            }
            if granted_access.is_empty() {
                return Err(OciError::unauthorized(None));
            }
        }
        BasicCred::Invalid => return Err(OciError::unauthorized(None)),
    }

    let claims = OciTokenClaims {
        iss: "crab-registry".into(),
        sub: subject,
        aud: service,
        exp: now + JWT_TTL_SECS,
        iat: now,
        registry_id: bound_registry_id,
        token_id: bound_token_id,
        token_digest: bound_token_digest,
        pat_id,
        anonymous,
        access: granted_access,
    };
    let token = jsonwebtoken::encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(&server.oci_token_key),
    )
    .map_err(|_| OciError::new(OciErrorCode::Unavailable, "token signing failed"))?;

    let issued_at = i64::try_from(now)
        .ok()
        .and_then(|secs| time::OffsetDateTime::from_unix_timestamp(secs).ok())
        .and_then(|dt| {
            dt.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .ok_or_else(|| OciError::new(OciErrorCode::Unavailable, "system clock unavailable"))?;

    let mut response = Json(TokenReply {
        token: token.clone(),
        access_token: token,
        expires_in: JWT_TTL_SECS,
        issued_at,
    })
    .into_response();
    response.headers_mut().insert(
        "docker-distribution-api-version",
        HeaderValue::from_static("registry/2.0"),
    );
    Ok(response)
}

pub(crate) async fn check_base_v2_auth(
    server: &Server,
    headers: &HeaderMap,
) -> Result<(), OciError> {
    if let Some(bearer) = bearer_token(headers) {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_aud = false;
        let data = jsonwebtoken::decode::<OciTokenClaims>(
            bearer,
            &DecodingKey::from_secret(&server.oci_token_key),
            &validation,
        )
        .map_err(|_| OciError::unauthorized(Some(bearer_challenge(server, headers, None))))?;
        if data.claims.anonymous {
            return Err(OciError::unauthorized(Some(bearer_challenge(
                server, headers, None,
            ))));
        }
        if let (Some(reg_id), Some(token_id), Some(digest_hex)) = (
            data.claims.registry_id,
            data.claims.token_id,
            data.claims.token_digest.as_deref(),
        ) {
            verify_claim_package_token(server, reg_id, token_id, digest_hex)
                .await
                .map_err(|_| {
                    OciError::unauthorized(Some(bearer_challenge(server, headers, None)))
                })?;
        }
        return Ok(());
    }

    match parse_basic_credentials(server, headers).await {
        BasicCred::PackageToken {
            raw, registry_id, ..
        } => {
            if verify_registry_token(server, registry_id, &raw)
                .await?
                .is_some()
            {
                return Ok(());
            }
            Err(OciError::unauthorized(Some(bearer_challenge(
                server, headers, None,
            ))))
        }
        BasicCred::PersonalToken(_) => Ok(()),
        BasicCred::None | BasicCred::Invalid => Err(OciError::unauthorized(Some(
            bearer_challenge(server, headers, None),
        ))),
    }
}

pub(crate) async fn authorize_repo(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    action: OciAction,
) -> Result<AuthorizedOci, OciError> {
    let auth = verify_access(server, headers, repo, action).await?;
    if action != OciAction::Pull && auth.registry.writes_paused {
        return Err(OciError::denied("registry content writes are paused"));
    }
    Ok(auth)
}

async fn verify_access(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    action: OciAction,
) -> Result<AuthorizedOci, OciError> {
    let scope_actions = match action {
        OciAction::Pull => "pull",
        OciAction::Push => "pull,push",
        OciAction::Delete => "delete",
    };
    let scope_hint = format!("repository:{}:{scope_actions}", repo.full_name());
    let record = load_registry_for_repo(server, repo).await?;

    if let Some(bearer) = bearer_token(headers) {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_aud = false;
        let data = jsonwebtoken::decode::<OciTokenClaims>(
            bearer,
            &DecodingKey::from_secret(&server.oci_token_key),
            &validation,
        )
        .map_err(|_| {
            OciError::unauthorized(Some(bearer_challenge(server, headers, Some(&scope_hint))))
        })?;
        let claims = data.claims;
        if claims.anonymous {
            return match record {
                Some(registry)
                    if action == OciAction::Pull
                        && registry.visibility == RegistryVisibility::Public =>
                {
                    Ok(AuthorizedOci {
                        registry,
                        actor: "anonymous".into(),
                        grant: PublishGrant::Anonymous,
                    })
                }
                _ => Err(OciError::unauthorized(Some(bearer_challenge(
                    server,
                    headers,
                    Some(&scope_hint),
                )))),
            };
        }
        let Some(registry) = record else {
            return Err(name_unknown());
        };

        if let (Some(token_reg_id), Some(token_id), Some(digest_hex)) =
            (claims.registry_id, claims.token_id, claims.token_digest)
        {
            if token_reg_id != registry.id {
                return Err(unless_visible(
                    &registry,
                    false,
                    OciError::denied("token is scoped to a different registry"),
                ));
            }
            let verified =
                verify_claim_package_token(server, token_reg_id, token_id, &digest_hex).await?;
            if !scope_allows_action(verified.scope, action) {
                return Err(OciError::denied("insufficient token scope"));
            }
        } else if let Some(pat_id) = claims.pat_id {
            // Like registry and Xet tokens, recheck the issuing PAT on every request
            // so revocation, expiry and scope loss apply before this token expires.
            let principal = match &server.auth {
                Some(auth) => auth.personal_token_grant(pat_id).await.map_err(|_| {
                    OciError::new(OciErrorCode::Unavailable, "credential state unavailable")
                })?,
                None => None,
            };
            let Some(principal) = principal else {
                return Err(OciError::unauthorized(Some(bearer_challenge(
                    server,
                    headers,
                    Some(&scope_hint),
                ))));
            };
            let allowed =
                pat_allowed_actions(server, &principal, &registry, &[OciAction::Pull, action])
                    .await?;
            if !allowed.contains(&action) {
                return Err(unless_visible(
                    &registry,
                    allowed.contains(&OciAction::Pull),
                    OciError::denied("insufficient permissions for registry"),
                ));
            }
        } else {
            return Err(OciError::unauthorized(Some(bearer_challenge(
                server,
                headers,
                Some(&scope_hint),
            ))));
        }

        let repo_name = repo.full_name();
        let has_grant = claims.access.iter().any(|grant| {
            grant.kind == "repository"
                && grant.name == repo_name
                && grant.actions.iter().any(|a| a == action.as_str())
        });
        if !has_grant {
            // Re-challenge cached Bearer tokens (such as login-time or pull-scoped JWTs) when
            // the underlying credential permits the action so Docker/containerd fetches a new
            // token for this repository scope rather than aborting with 403.
            return Err(OciError::unauthorized(Some(bearer_challenge(
                server,
                headers,
                Some(&scope_hint),
            ))));
        }
        return Ok(AuthorizedOci {
            registry,
            actor: claims.sub,
            grant: claims.pat_id.map_or(PublishGrant::Registry, |id| {
                PublishGrant::Personal(id, action)
            }),
        });
    }

    match parse_basic_credentials(server, headers).await {
        BasicCred::PackageToken {
            raw, registry_id, ..
        } => {
            let Some(verified) = verify_registry_token(server, registry_id, &raw).await? else {
                return Err(OciError::unauthorized(Some(bearer_challenge(
                    server,
                    headers,
                    Some(&scope_hint),
                ))));
            };
            let Some(registry) = record else {
                return Err(name_unknown());
            };
            if registry.id != registry_id {
                return Err(unless_visible(
                    &registry,
                    false,
                    OciError::denied("token is scoped to a different registry"),
                ));
            }
            if !scope_allows_action(verified.scope, action) {
                return Err(OciError::denied("insufficient token scope"));
            }
            Ok(AuthorizedOci {
                registry,
                actor: format!("token:{}", verified.token_id),
                grant: PublishGrant::Registry,
            })
        }
        BasicCred::PersonalToken(principal) => {
            let Some(registry) = record else {
                return Err(name_unknown());
            };
            let allowed =
                pat_allowed_actions(server, &principal, &registry, &[OciAction::Pull, action])
                    .await?;
            if !allowed.contains(&action) {
                return Err(unless_visible(
                    &registry,
                    allowed.contains(&OciAction::Pull),
                    OciError::denied("insufficient permissions for registry"),
                ));
            }
            let actor = principal
                .identity()
                .map(|id| format!("{}:{}", id.issuer, id.subject))
                .unwrap_or_else(|| "user".into());
            let pat = principal
                .personal_token()
                .ok_or_else(|| OciError::unauthorized(None))?;
            Ok(AuthorizedOci {
                registry,
                actor,
                grant: PublishGrant::Personal(pat.grant_identity().0, action),
            })
        }
        BasicCred::Invalid => Err(OciError::unauthorized(Some(bearer_challenge(
            server,
            headers,
            Some(&scope_hint),
        )))),
        BasicCred::None => {
            if action == OciAction::Pull
                && let Some(registry) = record
                && registry.visibility == RegistryVisibility::Public
            {
                return Ok(AuthorizedOci {
                    registry,
                    actor: "anonymous".into(),
                    grant: PublishGrant::Anonymous,
                });
            }
            Err(OciError::unauthorized(Some(bearer_challenge(
                server,
                headers,
                Some(&scope_hint),
            ))))
        }
    }
}

fn name_unknown() -> OciError {
    OciError::new(OciErrorCode::NameUnknown, "repository name not known")
}

/// Callers that cannot pull a registry get the answer an unknown name gets, so
/// responses never reveal whether a private registry exists.
fn unless_visible(registry: &RegistryRecord, can_pull: bool, err: OciError) -> OciError {
    if can_pull || registry.visibility == RegistryVisibility::Public {
        err
    } else {
        name_unknown()
    }
}

pub(crate) fn bearer_challenge(
    server: &Server,
    headers: &HeaderMap,
    scope: Option<&str>,
) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    let scheme = request_scheme(server, headers);
    let mut challenge = format!("Bearer realm=\"{scheme}://{host}/v2/token\",service=\"{host}\"");
    if let Some(scope) = scope {
        challenge.push_str(&format!(",scope=\"{scope}\""));
    }
    challenge
}

fn request_scheme(server: &Server, headers: &HeaderMap) -> &'static str {
    if headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|proto| proto.eq_ignore_ascii_case("https"))
    {
        return "https";
    }
    if server
        .auth
        .as_ref()
        .is_some_and(|auth| auth.origin().starts_with("https://"))
    {
        return "https";
    }
    "http"
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token.trim())
    } else {
        None
    }
}

async fn parse_basic_credentials(server: &Server, headers: &HeaderMap) -> BasicCred {
    let Some(header_value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= 2048)
    else {
        return BasicCred::None;
    };
    let Some((scheme, encoded)) = header_value.split_once(' ') else {
        return BasicCred::Invalid;
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return BasicCred::None;
    }
    let Ok(decoded) = STANDARD.decode(encoded.trim()) else {
        return BasicCred::Invalid;
    };
    let Ok(pair) = std::str::from_utf8(&decoded) else {
        return BasicCred::Invalid;
    };
    let Some((_, password)) = pair.split_once(':') else {
        return BasicCred::Invalid;
    };
    parse_password_credential(server, password).await
}

async fn parse_password_credential(server: &Server, password: &str) -> BasicCred {
    if let Some((registry_id, token_id, digest)) = parse_token_secret(password) {
        return BasicCred::PackageToken {
            raw: password.to_owned(),
            registry_id,
            token_id,
            digest,
        };
    }
    if let Some(auth) = &server.auth
        && let Some(principal) = auth.verify_oci_personal_token(password).await
    {
        return BasicCred::PersonalToken(principal);
    }
    BasicCred::Invalid
}

async fn load_registry_for_repo(
    server: &Server,
    repo: &OciRepoName,
) -> Result<Option<RegistryRecord>, OciError> {
    let Some(route) = resolve_registry(server, &repo.owner, &repo.registry).await? else {
        return Ok(None);
    };
    if route.ecosystem != ECOSYSTEM_OCI {
        return Ok(None);
    }
    registry_for_route(server, &route).await.map_err(Into::into)
}

async fn verify_claim_package_token(
    server: &Server,
    registry_id: Uuid,
    token_id: Uuid,
    digest_hex: &str,
) -> Result<crate::cells::package_registry::tokens::VerifiedToken, OciError> {
    let digest = decode_hex32(digest_hex).ok_or_else(|| OciError::unauthorized(None))?;
    let cells = cells(server)?;
    let verified = match cells
        .query::<VerifyToken>(
            Address::PackageRegistry(registry_id),
            None,
            VerifyTokenInput {
                token_id,
                secret_digest: digest,
            },
        )
        .await
    {
        Ok(observed) => observed.output,
        Err(CellError::NotInitialized) => None,
        Err(err) => return Err(err.into()),
    };
    verified.ok_or_else(|| OciError::unauthorized(None))
}

pub(in crate::packages) async fn pat_allowed_actions(
    server: &Server,
    principal: &Principal,
    registry: &RegistryRecord,
    requested: &[OciAction],
) -> Result<Vec<OciAction>, OciError> {
    let Some(pat) = principal.personal_token() else {
        return Ok(Vec::new());
    };
    let Some(identity) = principal.identity() else {
        return Ok(Vec::new());
    };
    let has_repo_scope = pat.has(PatScope::Repo);
    let key = IdentityKey {
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
    };
    let membership = owner_membership(server, &key, &registry.owner).await?;
    let member = has_repo_scope && membership.is_some();
    let owner = member && membership.is_some_and(|(_, _, role)| role == OrgRole::Owner);
    let mut push = member && !registry.short_lived_writers;
    if push
        && !owner
        && requested.contains(&OciAction::Push)
        && let Some((org, actor, _)) = membership
    {
        // Read current restrictions again after staging. A deleted team
        // still restricts writes until an owner explicitly clears the list.
        let cells = cells(server)?;
        let teams = cells
            .query::<PublisherTeams>(Address::PackageRegistry(registry.id), None, ())
            .await?
            .output;
        if !teams.is_empty() {
            let access = cells
                .query::<GetRepositoryTeamAccess>(
                    Address::Organization(org),
                    None,
                    RepositoryTeams {
                        actor: Some(actor),
                        teams,
                        include_names: false,
                    },
                )
                .await?
                .output;
            push = access.owner || !access.teams.is_empty();
        }
    }
    Ok(requested
        .iter()
        .copied()
        .filter(|action| match action {
            OciAction::Pull => member || registry.visibility == RegistryVisibility::Public,
            OciAction::Push => push,
            OciAction::Delete => owner && !registry.short_lived_writers,
        })
        .collect())
}

pub(crate) async fn validate_publisher_teams(
    server: &Server,
    owner: &str,
    teams: &[Uuid],
) -> Result<(), PackageError> {
    let invalid =
        PackageError::Invalid("select distinct active teams in the registry organization");
    if teams.len() > crate::catalog::MAX_TEAM_GRANTS || teams.iter().any(Uuid::is_nil) {
        return Err(invalid);
    }
    let cells = cells(server)?;
    let org = cells
        .query::<ResolveOrganizationHandle>(Address::Directory, None, owner.to_owned())
        .await?
        .output
        .ok_or(PackageError::NotFound)?;
    let access = cells
        .query::<GetRepositoryTeamAccess>(
            Address::Organization(org),
            None,
            RepositoryTeams {
                actor: None,
                teams: teams.to_vec(),
                include_names: false,
            },
        )
        .await?
        .output;
    if access.teams.len() != teams.len() {
        return Err(invalid);
    }
    Ok(())
}

async fn owner_membership(
    server: &Server,
    identity: &IdentityKey,
    owner: &str,
) -> Result<Option<(Uuid, Uuid, OrgRole)>, OciError> {
    let Ok(Some(actor)) = crate::repository::access::actor_id(server, identity.clone()).await
    else {
        return Ok(None);
    };
    let cells = cells(server)?;
    let Ok(observed) = cells
        .query::<ResolveOrganizationHandle>(Address::Directory, None, owner.to_owned())
        .await
    else {
        return Ok(None);
    };
    let Some(org) = observed.output else {
        return Ok(None);
    };
    Ok(cells
        .query::<GetOrganization>(Address::Organization(org), None, Caller { actor })
        .await
        .ok()
        .and_then(|res| res.output)
        .map(|view| (org, actor, view.role)))
}

pub(crate) async fn authorize_owner_management(
    server: &Server,
    principal: &Principal,
    owner: &str,
    require_owner: bool,
) -> Result<String, PackageError> {
    if principal.is_local() {
        return Ok("local".into());
    }
    let identity = crate::app::account(principal).map_err(|_| PackageError::NotFound)?;
    let actor_id = crate::repository::access::actor_id(server, identity.clone())
        .await
        .map_err(|_| PackageError::Unavailable)?
        .ok_or(PackageError::NotFound)?;
    let cells = cells(server)?;
    if let Some(org_id) = cells
        .query::<ResolveOrganizationHandle>(Address::Directory, None, owner.to_owned())
        .await?
        .output
    {
        let view = match cells
            .query::<GetOrganization>(
                Address::Organization(org_id),
                None,
                Caller { actor: actor_id },
            )
            .await
        {
            Ok(observed) => observed.output.ok_or(PackageError::NotFound)?,
            Err(CellError::AccessDenied | CellError::NotInitialized) => {
                return Err(PackageError::NotFound);
            }
            Err(err) => return Err(err.into()),
        };
        if require_owner && view.role != OrgRole::Owner {
            return Err(PackageError::Invalid(
                "organization owner role is required for this registry operation",
            ));
        }
        return Ok(format!("{}:{}", identity.issuer, identity.subject));
    }
    Err(PackageError::NotFound)
}

fn scope_allows_action(scope: TokenScope, action: OciAction) -> bool {
    match action {
        OciAction::Pull => scope.allows_pull(),
        OciAction::Push => scope.allows_push(),
        OciAction::Delete => scope.allows_delete(),
    }
}

fn parse_scope(raw: &str) -> Option<(OciRepoName, Vec<OciAction>)> {
    let rest = raw.strip_prefix("repository:")?;
    let (repo_part, actions_part) = rest.rsplit_once(':')?;
    let repo = OciRepoName::parse_repository_scope(repo_part).ok()?;
    let requested: Vec<&str> = actions_part.split(',').map(str::trim).collect();
    let actions: Vec<OciAction> = [OciAction::Pull, OciAction::Push, OciAction::Delete]
        .into_iter()
        // Distribution and Quay read "*" as every action the caller holds;
        // containers/image (skopeo, podman) requests it to delete images.
        .filter(|action| requested.iter().any(|r| *r == "*" || *r == action.as_str()))
        .collect();
    if actions.is_empty() {
        return None;
    }
    Some((repo, actions))
}

fn decode_hex32(hex: &str) -> Option<[u8; 32]> {
    let (chunks, rem) = hex.as_bytes().as_chunks::<2>();
    if chunks.len() != 32 || !rem.is_empty() {
        return None;
    }
    let mut out = [0_u8; 32];
    for (idx, chunk) in chunks.iter().enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

fn now_secs() -> Result<u64, OciError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| OciError::new(OciErrorCode::Unavailable, "system clock unavailable"))
}
