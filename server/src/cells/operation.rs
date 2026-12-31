//! Wire IDs for Cell reads and mutations. Registration and dispatch share the
//! same list so adding an implementation without claiming its ID fails to build.

pub(crate) trait Registered<const WRITE: bool> {
    const NAME: &'static str;
}

// A handler can implement both kinds. Derive the ID in one blanket impl so
// neither Read nor Mutation can supply a number that bypasses registration.
pub(crate) trait OperationId<const WRITE: bool> {
    const ID: u32;
}

impl<T: Registered<WRITE>, const WRITE: bool> OperationId<WRITE> for T {
    const ID: u32 = crab_server_cell_protocol::operation_id(T::NAME);
}

// Two implementations claiming the same slot conflict even when their
// dispatch arms have guards or live in different partition handlers.
pub(in crate::cells) trait Claim<const CLASS: u32, const WRITE: bool, const ID: u32> {
    const CHECK: () = {
        assert!(
            ID != super::application::INITIALIZE,
            "reserved initialization ID"
        );
        assert!(
            ID != super::application::REPOSITORY_OWNER,
            "reserved repository owner ID"
        );
    };
}

pub(in crate::cells) use crab_server_cell_protocol::hash;

macro_rules! register {
    ($kind:ident; $( $(#[$attr:meta])* $handler:ty => $name:literal ),+ $(,)?) => {
        $(
            $(#[$attr])*
            const _: () = {
                use $crate::cells::{application::$kind, operation::{Claim, OperationId, Registered, hash}};
                const WRITE: bool = $crate::cells::operation::register!(@write $kind);
                impl Registered<WRITE> for $handler {
                    const NAME: &'static str = $name;
                }
                const ID: u32 = <$handler as OperationId<WRITE>>::ID;
                const CLASS: u32 = hash(<$handler as $kind>::CLASS);
                impl Claim<CLASS, WRITE, ID> for () {}
                <() as Claim<CLASS, WRITE, ID>>::CHECK
            };
        )+
    };
    (@write Read) => { false };
    (@write Mutation) => { true };
}

pub(in crate::cells) use register;

macro_rules! dispatch {
    (Read $function:ident, $($table:tt)*) => {
        $crate::cells::operation::dispatch!(@table $function, Read, invoke_read, serde_json::Value, $($table)*);
    };
    (Mutation $function:ident, $($table:tt)*) => {
        $crate::cells::operation::dispatch!(@table $function, Mutation, invoke_mutation,
            $crate::cells::application::MutationResult<serde_json::Value>, $($table)*);
    };
    (@table $function:ident, $kind:ident, $invoke:ident, $output:ty, $unknown:literal;
        $( $(#[$attr:meta])* $handler:ty => $name:literal ),+ $(,)?) => {
        $crate::cells::operation::register!($kind; $( $(#[$attr])* $handler => $name ),+);
        pub(in crate::cells) fn $function(
            context: &mut $crate::cells::application::Transaction<'_>,
            operation: u32,
            input: serde_json::Value,
        ) -> $crate::cells::Result<$output> {
            const WRITE: bool = $crate::cells::operation::register!(@write $kind);
            #[deny(unreachable_patterns)]
            match operation {
                $(
                    $(#[$attr])*
                    <$handler as $crate::cells::OperationId<WRITE>>::ID =>
                        $crate::cells::application::$invoke::<$handler>(context, input),
                )+
                _ => Err($crate::cells::Error::Invalid($unknown)),
            }
        }
    };
}

pub(in crate::cells) use dispatch;

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) use tests::Counter;
