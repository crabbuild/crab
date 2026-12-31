//! Stateless Cell transport contracts. Admission, ownership and queueing
//! belong to the caller and share its deadline across both attempts.
use bytes::Bytes;
use crab_server_cell_protocol::{Address, MAX_REQUEST_BYTES, MutationIdentity, Reply, Request};
use http::{HeaderMap, StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Receipt {
    pub target: Address,
    pub revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Committed<T> {
    pub output: T,
    pub receipt: Receipt,
}

pub struct Observed<T> {
    pub output: T,
    pub receipt: Receipt,
}

impl Receipt {
    pub fn minimum(self, target: Address) -> Result<u64, &'static str> {
        if self.target != target {
            return Err("read receipt belongs to another Cell");
        }
        Ok(self.revision)
    }
}

pub fn decode<T: DeserializeOwned>(
    target: Address,
    reply: Reply,
) -> serde_json::Result<(T, Receipt)> {
    let receipt = Receipt {
        target,
        revision: reply.revision,
    };
    Ok((serde_json::from_value(reply.output)?, receipt))
}

#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("Cell request exceeds its byte limit")]
    Limit,
    #[error("Cell JSON encoding failed")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Copy)]
pub enum Delivery {
    Once,
    Mutation(MutationIdentity),
    Snapshot,
}

impl Delivery {
    pub fn encode(
        self,
        target: Address,
        operation: u32,
        input: impl Serialize,
        minimum: Option<u64>,
    ) -> Result<Bytes, EncodeError> {
        let mutation = match self {
            Self::Mutation(identity) => Some(identity),
            _ => None,
        };
        let bytes = serde_json::to_vec(&Request {
            target,
            operation,
            mutation,
            input,
            minimum,
        })?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(EncodeError::Limit);
        }
        Ok(bytes.into())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Retry {
    Stop,
    AfterDelay,
    Immediate,
}

impl Retry {
    /// Decide only after an unavailable first attempt. The caller checks admission again after backoff.
    pub fn unavailable(
        status: StatusCode,
        headers: &HeaderMap,
        is_mutation: bool,
        snapshot: bool,
    ) -> Self {
        let overload = headers.get("x-cellule-overload");
        let refused = status == StatusCode::SERVICE_UNAVAILABLE
            && overload.is_some_and(|value| value == "cell");
        let recovering = snapshot
            && matches!(
                status,
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::INTERNAL_SERVER_ERROR
            )
            && overload.is_none()
            && !headers.contains_key(RETRY_AFTER);
        if recovering || (refused && !snapshot) {
            Self::AfterDelay
        } else if is_mutation {
            // Only a mutation has a receipt for an ambiguous failure.
            Self::Immediate
        } else {
            Self::Stop
        }
    }
}
