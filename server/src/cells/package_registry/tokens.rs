use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, MAX_VERSION, advance, now_u64, opt_u64, record_event, req_text, req_u64, req_uuid,
    require_active_metadata,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TokenScope {
    Read,
    Write,
    Admin,
}

impl TokenScope {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "read" => Ok(Self::Read),
            "write" => Ok(Self::Write),
            "admin" => Ok(Self::Admin),
            _ => Err(Error::Invalid("package registry token scope is invalid")),
        }
    }

    pub(crate) fn allows_pull(self) -> bool {
        true
    }

    pub(crate) fn allows_push(self) -> bool {
        matches!(self, Self::Write | Self::Admin)
    }

    /// Deleting is administration, separate from publishing.
    pub(crate) fn allows_delete(self) -> bool {
        self == Self::Admin
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenSummary {
    pub token_id: Uuid,
    pub name: String,
    pub scope: TokenScope,
    pub created_by: String,
    pub created_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub revoked_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTokenInput {
    pub token_id: Uuid,
    pub name: String,
    pub scope: TokenScope,
    pub secret_digest: [u8; 32],
    pub created_by: String,
    pub expires_at_ms: Option<u64>,
}

pub(crate) struct CreateToken;

const MAX_WRITER_LIFETIME_MS: u64 = 60 * 60 * 1000;

fn short_lived(created: u64, expires: Option<u64>) -> bool {
    expires.is_some_and(|end| end > created && end - created <= MAX_WRITER_LIFETIME_MS)
}

impl Mutation for CreateToken {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 10;
    type Input = CreateTokenInput;
    type Output = TokenSummary;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_active_metadata(context)?;
        if input.token_id.is_nil() || input.name.trim().is_empty() || input.name.len() > 128 {
            return Err(Error::Invalid("invalid package registry token input"));
        }
        let now = now_u64(context.now_ms())?;
        if let Some(expires_at_ms) = input.expires_at_ms
            && (expires_at_ms <= now || expires_at_ms > MAX_VERSION)
        {
            return Err(Error::Invalid("package registry token expiry is invalid"));
        }
        if metadata.short_lived_writers
            && input.scope.allows_push()
            && !short_lived(now, input.expires_at_ms)
        {
            return Err(Error::AccessDenied);
        }
        let existing = context.query(
            "SELECT token_id FROM registry_tokens WHERE token_id = ?",
            &[SqlValue::Blob(input.token_id.as_bytes().to_vec())],
        )?;
        if !existing.rows.is_empty() {
            return Err(Error::RequestConflict);
        }
        context.query(
            "INSERT INTO registry_tokens
             (token_id, name, scope, secret_digest, created_by, created_at_ms, expires_at_ms, revoked_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
            &[
                SqlValue::Blob(input.token_id.as_bytes().to_vec()),
                SqlValue::Text(input.name.trim().to_owned()),
                SqlValue::Text(input.scope.as_str().to_owned()),
                SqlValue::Blob(input.secret_digest.to_vec()),
                SqlValue::Text(input.created_by.clone()),
                SqlValue::Integer(now as i64),
                match input.expires_at_ms {
                    Some(ts) => SqlValue::Integer(ts as i64),
                    None => SqlValue::Null,
                },
            ],
        )?;
        record_event(
            context,
            "token.created",
            &input.created_by,
            serde_json::json!({
                "token_id": input.token_id,
                "scope": input.scope,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(TokenSummary {
            token_id: input.token_id,
            name: input.name.trim().to_owned(),
            scope: input.scope,
            created_by: input.created_by,
            created_at_ms: now,
            expires_at_ms: input.expires_at_ms,
            revoked_at_ms: None,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevokeTokenInput {
    pub token_id: Uuid,
    pub actor: String,
}

pub(crate) struct RevokeToken;

impl Mutation for RevokeToken {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 11;
    type Input = RevokeTokenInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        if input.token_id.is_nil() {
            return Err(Error::Invalid("token ID is invalid"));
        }
        let now = now_u64(context.now_ms())?;
        let res = context.query(
            "UPDATE registry_tokens
             SET revoked_at_ms = ?
             WHERE token_id = ? AND revoked_at_ms IS NULL",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Blob(input.token_id.as_bytes().to_vec()),
            ],
        )?;
        if res.rows_affected == 0 {
            let exists = context.query(
                "SELECT revoked_at_ms FROM registry_tokens WHERE token_id = ?",
                &[SqlValue::Blob(input.token_id.as_bytes().to_vec())],
            )?;
            return if exists.rows.is_empty() {
                Ok(MutationResult::Rejected(false))
            } else {
                Ok(MutationResult::Success(true))
            };
        }
        record_event(
            context,
            "token.revoked",
            &input.actor,
            serde_json::json!({ "token_id": input.token_id }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListTokensInput {
    pub before: Option<(u64, Uuid)>,
    pub limit: usize,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenPage {
    pub tokens: Vec<TokenSummary>,
    pub more: bool,
}

// During a coordinated upgrade, draining callers still send null to operation
// 12 and decode a bare array. A page must never be sent on that wire contract.
pub(super) struct ListTokensV1;

impl Read for ListTokensV1 {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 12;
    type Input = ();
    type Output = Vec<TokenSummary>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let first = ListTokensInput {
            before: None,
            limit: 200,
        };
        Ok(ListTokens::execute(context, first)?.tokens)
    }
}

pub(crate) struct ListTokens;

impl Read for ListTokens {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 14;
    type Input = ListTokensInput;
    type Output = TokenPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        require_active_metadata(context)?;
        let limit = input.limit.clamp(1, 200);
        // The token ID breaks ties when a batch shares its creation millisecond.
        let (at, id) = input.before.unwrap_or((i64::MAX as u64, Uuid::max()));
        let rows = context.query(
            "SELECT token_id, name, scope, created_by, created_at_ms, expires_at_ms, revoked_at_ms
             FROM registry_tokens
             WHERE (created_at_ms, token_id) < (?, ?)
             ORDER BY created_at_ms DESC, token_id DESC
             LIMIT ?",
            &[
                SqlValue::Integer(
                    i64::try_from(at).map_err(|_| Error::Invalid("invalid token cursor"))?,
                ),
                SqlValue::Blob(id.as_bytes().to_vec()),
                SqlValue::Integer((limit + 1) as i64),
            ],
        )?;
        let more = rows.rows.len() > limit;
        let tokens = rows
            .rows
            .iter()
            .take(limit)
            .map(|row| {
                let [
                    token_id,
                    name,
                    scope,
                    created_by,
                    created_at_ms,
                    expires_at_ms,
                    revoked_at_ms,
                ] = row.as_slice()
                else {
                    return Err(Error::Invalid("token row is invalid"));
                };
                Ok(TokenSummary {
                    token_id: req_uuid(token_id)?,
                    name: req_text(name)?,
                    scope: TokenScope::parse(&req_text(scope)?)?,
                    created_by: req_text(created_by)?,
                    created_at_ms: req_u64(created_at_ms)?,
                    expires_at_ms: opt_u64(expires_at_ms)?,
                    revoked_at_ms: opt_u64(revoked_at_ms)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(TokenPage { tokens, more })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyTokenInput {
    pub token_id: Uuid,
    pub secret_digest: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifiedToken {
    pub token_id: Uuid,
    pub name: String,
    pub scope: TokenScope,
    pub policy_revision: u64,
}

pub(crate) struct VerifyToken;

impl Read for VerifyToken {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 13;
    type Input = VerifyTokenInput;
    type Output = Option<VerifiedToken>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if input.token_id.is_nil() {
            return Ok(None);
        }
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        let now = now_u64(context.now_ms())?;
        let rows = context.query(
            "SELECT name, scope, secret_digest, expires_at_ms, revoked_at_ms, created_at_ms
             FROM registry_tokens
             WHERE token_id = ?",
            &[SqlValue::Blob(input.token_id.as_bytes().to_vec())],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(None);
        };
        let [
            name,
            scope,
            SqlValue::Blob(stored_digest),
            expires_at_ms,
            revoked_at_ms,
            created_at_ms,
        ] = row.as_slice()
        else {
            return Err(Error::Invalid("token verification row is invalid"));
        };
        if opt_u64(revoked_at_ms)?.is_some() {
            return Ok(None);
        }
        if opt_u64(expires_at_ms)?.is_some_and(|exp| now >= exp) {
            return Ok(None);
        }
        if stored_digest.len() != 32 {
            return Ok(None);
        }
        let mut diff = 0_u8;
        for (a, b) in stored_digest.iter().zip(input.secret_digest.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Ok(None);
        }
        Ok(Some(VerifiedToken {
            token_id: input.token_id,
            name: req_text(name)?,
            scope: if metadata.short_lived_writers
                && !short_lived(req_u64(created_at_ms)?, opt_u64(expires_at_ms)?)
            {
                TokenScope::Read
            } else {
                TokenScope::parse(&req_text(scope)?)?
            },
            policy_revision: metadata.policy_revision,
        }))
    }
}

// Protocol authentication binds the actor before reading the body. Recheck
// the registry-owned grant in the transaction that makes the write visible.
// Account grants live outside this Cell and are checked by the HTTP caller.
pub(super) fn require_writer(context: &Transaction<'_>, strict: bool, actor: &str) -> Result<()> {
    let Some(id) = actor.strip_prefix("token:") else {
        return if strict {
            Err(Error::AccessDenied)
        } else {
            Ok(())
        };
    };
    let token = Uuid::parse_str(id).map_err(|_| Error::AccessDenied)?;
    let active = context.query(
        "SELECT created_at_ms, expires_at_ms FROM registry_tokens WHERE token_id = ?
         AND scope IN ('write', 'admin') AND revoked_at_ms IS NULL
         AND (expires_at_ms IS NULL OR expires_at_ms > ?)",
        &[
            SqlValue::Blob(token.as_bytes().to_vec()),
            SqlValue::Integer(context.now_ms()),
        ],
    )?;
    let Some(row) = active.rows.first() else {
        return Err(Error::AccessDenied);
    };
    if strict && !short_lived(req_u64(&row[0])?, opt_u64(&row[1])?) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
