//! Browser consent for the public Crab CLI client (RFC 8628).
use super::{
    AuthError, Authentication, FLOW_LIFETIME, Key, Principal, Session,
    account_credentials::authority::Creation,
    key, now_epoch,
    personal_tokens::{self, PersonalTokenCreateRequest},
};
use crate::server::Server;
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use crab_storage::{ETag, StorageError};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

const CLIENT: &str = "crab-cli";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const SCOPES: [&str; 2] = ["repo", "read:org"];
const DAYS: u64 = 1;
const INTERVAL: u64 = 5;
const START: &str = "/login/device/code";
const TOKEN: &str = "/login/oauth/access_token";

pub(crate) fn machine_path(method: &Method, path: &str) -> bool {
    *method == Method::POST && matches!(path, START | TOKEN)
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(START, post(start))
        .route(TOKEN, post(redeem))
        .route("/api/cli/device/preview", post(preview))
        .route("/api/cli/device/decision", post(decide))
        .layer(DefaultBodyLimit::max(2048))
}

// Separate per-peer budgets bound storage traffic even for random input.
// Only verified device codes occupy a poll entry, at most one per slot.
#[derive(Default)]
pub(super) struct Admission {
    minute: u64,
    starts: u32,
    attempts: u32,
    polls: u32,
    timers: HashMap<u16, (Key, u64, u64)>,
}

enum Operation {
    Start,
    Browser,
    Poll,
}

impl Admission {
    fn admit(&mut self, now: u64, operation: Operation) -> Result<(), AuthError> {
        if self.minute != now / 60 {
            self.minute = now / 60;
            self.starts = 0;
            self.attempts = 0;
            self.polls = 0;
        }
        let (used, limit) = match operation {
            Operation::Start => (&mut self.starts, 60),
            Operation::Browser => (&mut self.attempts, 120),
            Operation::Poll => (&mut self.polls, 7200),
        };
        if *used >= limit {
            return Err(AuthError::Busy);
        }
        *used += 1;
        Ok(())
    }

    fn early(&mut self, flow: &Flow, now: u64) -> bool {
        let initial = (
            flow.device,
            flow.expires.saturating_sub(FLOW_LIFETIME.as_secs()) + INTERVAL,
            INTERVAL,
        );
        let timer = self.timers.entry(slot(&flow.user)).or_insert(initial);
        if timer.0 != flow.device {
            *timer = initial;
        }
        let early = now < timer.1;
        if early {
            timer.2 = (timer.2 + INTERVAL).min(FLOW_LIFETIME.as_secs());
        }
        timer.1 = now + timer.2;
        early
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Flow {
    user: Key,
    device: Key,
    expires: u64,
    request: Uuid,
    phase: Phase,
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Pending,
    Denied,
    Approved {
        session: Key,
        sign_in: Uuid,
        revision: u64,
    },
    Claimed,
}

// Fixed slots bound retained state. Expired entries are replaced only with
// their observed ETag. No LIST, cleanup loop or secondary code index.
fn slot(user: &Key) -> u16 {
    u16::from_be_bytes([user[0], user[1]]) % 4096
}

fn path(auth: &Authentication, user: &Key) -> ObjectPath {
    ObjectPath::from(format!(
        "{}/cli-device/v1/{}",
        auth.state.prefix,
        slot(user)
    ))
}

fn digest(auth: &Authentication, purpose: &str, bytes: &[u8]) -> Key {
    let mut h = blake3::Hasher::new_keyed(&auth.cursor_key());
    // Peers with different grants must never redeem an older approval
    // under a new policy, even during a rolling upgrade.
    h.update(b"crab cli-device v1\0")
        .update(auth.origin().as_bytes())
        .update(b"\0")
        .update(CLIENT.as_bytes())
        .update(b"\0")
        .update(SCOPES.join(" ").as_bytes())
        .update(&DAYS.to_le_bytes())
        .update(purpose.as_bytes())
        .update(b"\0")
        .update(bytes);
    *h.finalize().as_bytes()
}

fn user_code(auth: &Authentication, device: &str) -> String {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let bytes = digest(auth, "display", device.as_bytes());
    let mut code = String::with_capacity(11);
    for (index, byte) in bytes[..10].iter().enumerate() {
        if index == 5 {
            code.push('-');
        }
        code.push(char::from(LETTERS[usize::from(byte & 31)]));
    }
    code
}

fn confirmation(
    auth: &Authentication,
    flow: &Flow,
    session: &Session,
    revision: u64,
) -> Result<blake3::Hash, AuthError> {
    let binding = serde_json::to_vec(&(
        flow.request,
        flow.device,
        flow.expires,
        session.session_key,
        session.sign_in_id,
        revision,
    ))?;
    Ok(blake3::Hash::from_bytes(digest(auth, "consent", &binding)))
}

async fn read(auth: &Authentication, user: &Key) -> Result<Option<(Flow, ETag)>, AuthError> {
    match auth
        .state
        .store
        .get_with_etag_bounded(&path(auth, user), 2048)
        .await
    {
        Ok((bytes, tag)) => Ok(Some((serde_json::from_slice(&bytes)?, tag))),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn lookup(auth: &Authentication, code: &str) -> Result<(Flow, ETag), AuthError> {
    let user = digest(auth, "lookup", code.as_bytes());
    let (flow, tag) = read(auth, &user).await?.ok_or(AuthError::Invalid)?;
    let now = now_epoch()?;
    if flow.user != user || flow.expires <= now || flow.expires > now + FLOW_LIFETIME.as_secs() {
        return Err(AuthError::Invalid);
    }
    Ok((flow, tag))
}

async fn transition(
    auth: &Authentication,
    mut flow: Flow,
    tag: ETag,
    next: Phase,
) -> Result<(), AuthError> {
    if flow.expires <= now_epoch()? {
        return Err(AuthError::Invalid);
    }
    flow.phase = next;
    auth.state
        .store
        .update(
            &path(auth, &flow.user),
            serde_json::to_vec(&flow)?.into(),
            tag,
        )
        .await
        .map_err(|error| match error {
            StorageError::StateConflict { .. } => AuthError::Invalid,
            other => other.into(),
        })?;
    Ok(())
}

async fn admit<'a>(
    server: &'a Server,
    headers: &HeaderMap,
    op: Operation,
) -> Result<&'a Authentication, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    if auth.credential_key().is_none()
        || !auth.allows_host(headers.get(header::HOST).and_then(|h| h.to_str().ok()))
        || headers.contains_key(header::AUTHORIZATION)
    {
        return Err(AuthError::Forbidden);
    }
    auth.device_admission.lock().await.admit(now_epoch()?, op)?;
    Ok(auth)
}

fn oauth(error: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response()
}

fn form(headers: &HeaderMap, body: &[u8]) -> Option<HashMap<String, String>> {
    let media = headers
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .next()?;
    if media != "application/x-www-form-urlencoded" {
        return None;
    }
    let mut fields = HashMap::new();
    for (name, value) in url::form_urlencoded::parse(body) {
        if fields
            .insert(name.into_owned(), value.into_owned())
            .is_some()
        {
            return None;
        }
    }
    (fields.remove("client_id").as_deref() == Some(CLIENT)).then_some(fields)
}

async fn start(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AuthError> {
    let Some(mut fields) = form(&headers, &body) else {
        return Ok(oauth("invalid_request"));
    };
    if fields.remove("scope").as_deref() != Some(SCOPES.join(" ").as_str()) || !fields.is_empty() {
        return Ok(oauth("invalid_scope"));
    }
    let auth = admit(&server, &headers, Operation::Start).await?;
    auth.require_credential_preparation().await?;
    for _ in 0..4 {
        let device = blake3::Hash::from_bytes(rand::random()).to_string();
        let code = user_code(auth, &device);
        let user = digest(auth, "lookup", code.as_bytes());
        let current = read(auth, &user).await?;
        let now = now_epoch()?;
        if current.as_ref().is_some_and(|(flow, _)| flow.expires > now) {
            continue;
        }
        let flow = Flow {
            user,
            device: key(&device),
            expires: now + FLOW_LIFETIME.as_secs(),
            request: Uuid::now_v7(),
            phase: Phase::Pending,
        };
        let location = path(auth, &user);
        let bytes = serde_json::to_vec(&flow)?.into();
        let saved = match current {
            Some((_, tag)) => auth
                .state
                .store
                .update(&location, bytes, tag)
                .await
                .map(drop),
            None => auth.state.store.create_strict(&location, bytes).await,
        };
        match saved {
            Err(StorageError::StateConflict { .. }) => continue,
            Err(error) => return Err(error.into()),
            Ok(()) => {
                return Ok(Json(json!({
                    "device_code":device, "user_code":code,
                    "verification_uri": format!("{}/-/login/device", auth.origin()),
                    "expires_in":FLOW_LIFETIME.as_secs(), "interval":INTERVAL,
                }))
                .into_response());
            }
        }
    }
    Err(AuthError::Busy)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    user_code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    user_code: String,
    confirmation: String,
    approve: bool,
}

async fn preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(input): Json<Preview>,
) -> Result<Response, AuthError> {
    let auth = admit(&server, &headers, Operation::Browser).await?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    let (flow, _) = lookup(auth, &input.user_code).await?;
    if !matches!(flow.phase, Phase::Pending) {
        return Err(AuthError::Invalid);
    }
    let revision = auth
        .verified_account_revision(session)
        .await
        .ok_or(AuthError::Invalid)?;
    Ok(Json(json!({
        "origin":auth.origin(), "account":session.identity.name, "scopes":SCOPES,
        "expires_in_days":DAYS, "expires_at":flow.expires,
        "confirmation":confirmation(auth, &flow, session, revision)?.to_string(),
    }))
    .into_response())
}

async fn decide(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(input): Json<Decision>,
) -> Result<StatusCode, AuthError> {
    let auth = admit(&server, &headers, Operation::Browser).await?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    let (flow, tag) = lookup(auth, &input.user_code).await?;
    let revision = auth
        .verified_account_revision(session)
        .await
        .ok_or(AuthError::Invalid)?;
    let proof = blake3::Hash::from_hex(input.confirmation).map_err(|_| AuthError::Invalid)?;
    if !matches!(flow.phase, Phase::Pending)
        || proof != confirmation(auth, &flow, session, revision)?
    {
        return Err(AuthError::Invalid);
    }
    let next = if input.approve {
        Phase::Approved {
            session: session.session_key,
            sign_in: session.sign_in_id,
            revision,
        }
    } else {
        Phase::Denied
    };
    transition(auth, flow, tag, next).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn redeem(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AuthError> {
    let Some(mut fields) = form(&headers, &body) else {
        return Ok(oauth("invalid_request"));
    };
    if fields.remove("grant_type").as_deref() != Some(GRANT) {
        return Ok(oauth("unsupported_grant_type"));
    }
    let Some(device) = fields.remove("device_code") else {
        return Ok(oauth("invalid_request"));
    };
    if !fields.is_empty() || blake3::Hash::from_hex(&device).is_err() {
        return Ok(oauth("invalid_grant"));
    }
    let auth = admit(&server, &headers, Operation::Poll).await?;
    exchange(auth, &device).await
}

async fn exchange(auth: &Authentication, device: &str) -> Result<Response, AuthError> {
    let (flow, tag) = match lookup(auth, &user_code(auth, device)).await {
        Ok(value) if value.0.device == key(device) => value,
        Ok(_) | Err(AuthError::Invalid) => return Ok(oauth("expired_token")),
        Err(error) => return Err(error),
    };
    let early = auth
        .device_admission
        .lock()
        .await
        .early(&flow, now_epoch()?);
    let (session, sign_in, revision) = match flow.phase {
        Phase::Denied => return Ok(oauth("access_denied")),
        Phase::Claimed => return Ok(oauth("invalid_grant")),
        _ if early => return Ok(oauth("slow_down")),
        Phase::Pending => return Ok(oauth("authorization_pending")),
        Phase::Approved {
            session,
            sign_in,
            revision,
        } => (session, sign_in, revision),
    };
    let request_id = flow.request;
    // Claim before issuing. Even a lost response cannot let a second peer
    // mint or replay a token for the same browser decision.
    match transition(auth, flow, tag, Phase::Claimed).await {
        Ok(()) => {}
        Err(AuthError::Invalid) => return Ok(oauth("invalid_grant")),
        Err(error) => return Err(error),
    }
    let Some(session) = auth.load_session(session).await else {
        return Ok(oauth("access_denied"));
    };
    if session.sign_in_id != sign_in
        || auth.verified_account_revision(&session).await != Some(revision)
    {
        return Ok(oauth("access_denied"));
    }
    let request = PersonalTokenCreateRequest {
        name: format!("Crab CLI {request_id}"),
        scopes: SCOPES.map(String::from).to_vec(),
        expires_in_days: Some(DAYS),
        request_id,
        expected_sign_in_id: sign_in,
    };
    match personal_tokens::issue(auth, &session, &request).await? {
        Creation::Issued(value) => Ok(Json(json!({
            "access_token":value.secret, "token_type":"Bearer",
            "expires_in":DAYS*86400, "scope":SCOPES.join(" "),
        }))
        .into_response()),
        Creation::Existing(_) => Ok(oauth("invalid_grant")),
    }
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
