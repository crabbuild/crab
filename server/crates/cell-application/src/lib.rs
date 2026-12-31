//! Typed Cell operations. The registering domain supplies the transaction
//! lifetime and error type, including the conversion for wire failures.
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[cfg(test)]
mod tests;

pub trait Registered<const WRITE: bool> {
    type Context<'a>: ?Sized;
    type Error: From<serde_json::Error>;
    const NAME: &'static str;
}

// A handler can implement both kinds. Derive the ID in one blanket impl so
// neither Read nor Mutation can supply a number that bypasses registration.
pub trait OperationId<const WRITE: bool> {
    const ID: u32;
}

impl<T: Registered<WRITE>, const WRITE: bool> OperationId<WRITE> for T {
    const ID: u32 = crab_server_cell_protocol::operation_id(T::NAME);
}

pub trait Mutation: Registered<true> {
    const CLASS: &'static str;
    type Input: DeserializeOwned + Serialize;
    type Output: DeserializeOwned + Serialize;

    fn execute(
        context: &mut Self::Context<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>, Self::Error>;
}

pub trait Read: Registered<false> {
    // Only cheap, side-effect-free snapshots can opt into a second
    // ingress call. Other reads retain Cellar's native routing policy.
    const RETRY_UNAVAILABLE: bool = false;
    const CLASS: &'static str;
    type Input: DeserializeOwned + Serialize;
    type Output: DeserializeOwned + Serialize;

    fn execute(
        context: &mut Self::Context<'_>,
        input: Self::Input,
    ) -> Result<Self::Output, Self::Error>;
}

#[derive(Debug, Serialize, Deserialize)]
pub enum MutationResult<T> {
    Success(T),
    Rejected(T),
}

pub fn invoke_mutation<T: Mutation>(
    context: &mut T::Context<'_>,
    input: serde_json::Value,
) -> Result<MutationResult<serde_json::Value>, T::Error> {
    let input = serde_json::from_value(input)?;
    Ok(match T::execute(context, input)? {
        MutationResult::Success(value) => MutationResult::Success(serde_json::to_value(value)?),
        MutationResult::Rejected(value) => MutationResult::Rejected(serde_json::to_value(value)?),
    })
}

pub fn invoke_read<T: Read>(
    context: &mut T::Context<'_>,
    input: serde_json::Value,
) -> Result<serde_json::Value, T::Error> {
    Ok(serde_json::to_value(T::execute(
        context,
        serde_json::from_value(input)?,
    )?)?)
}
