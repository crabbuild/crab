//! List request parameters and reusable discussion cursor wire format.
use crate::order::{Direction, Sort};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

const MAX_NUMBER: u64 = 9_007_199_254_740_991;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListParameters {
    pub before: Option<String>,
    pub limit: Option<u8>,
    pub q: Option<String>,
    pub sort: Option<Sort>,
    pub direction: Option<Direction>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Key {
    Integer(u64),
    Rank(f64),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor<S> {
    pub generation: Uuid,
    pub revision: u64,
    pub query: String,
    pub key: Key,
    pub subject: S,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

impl<S: DeserializeOwned + Serialize> Cursor<S> {
    pub fn decode(value: &str, number: impl FnOnce(&S) -> u64) -> Result<Self, &'static str> {
        if value.len() > 1024 {
            return Err("Discussion cursor exceeds its size limit");
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| "Discussion cursor is not valid base64url")?;
        let cursor: Self =
            serde_json::from_slice(&bytes).map_err(|_| "Discussion cursor is invalid")?;
        let number = number(&cursor.subject);
        if cursor.generation.is_nil()
            || cursor.revision > MAX_NUMBER
            || number == 0
            || number > MAX_NUMBER
            || cursor.query.len() != 64
            || !cursor
                .query
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || matches!(cursor.key, Key::Rank(rank) if !rank.is_finite() || rank < 0.0)
            || matches!(cursor.key, Key::Integer(key) if key > MAX_NUMBER)
            || cursor
                .expires_at_ms
                .is_some_and(|expiry| expiry == 0 || expiry > MAX_NUMBER)
        {
            return Err("Discussion cursor fields are invalid");
        }
        Ok(cursor)
    }

    // Scope includes the repository, visibility, filters and ordering. A lock
    // can expire without a revision change, invalidating the same seek key.
    pub fn is_stale(
        &self,
        generation: Uuid,
        revision: u64,
        digest: &str,
        sort: Sort,
        now_ms: u64,
    ) -> bool {
        self.generation != generation
            || self.revision != revision
            || self.query != digest
            || (sort == Sort::Relevance) != matches!(self.key, Key::Rank(_))
            || self.expires_at_ms.is_some_and(|expiry| expiry <= now_ms)
    }

    pub fn encode(&self) -> serde_json::Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?))
    }
}

#[cfg(test)]
#[path = "page_tests.rs"]
mod tests;
