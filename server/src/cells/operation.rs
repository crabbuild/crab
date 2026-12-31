//! Wire IDs for Cell reads and mutations. Registration and dispatch share the
//! same list so adding an implementation without claiming its ID fails to build.

pub(crate) use crab_server_cell_application::{OperationId, Registered};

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
                    type Context<'a> = $crate::cells::application::Transaction<'a>;
                    type Error = $crate::cells::Error;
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
    (@table $function:ident, $kind:ident, $invoke:ident, $output:ty, $miss:tt;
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
                _ => $crate::cells::operation::dispatch!(@miss $miss, context, operation, input),
            }
        }
    };
    (@miss $message:literal, $context:ident, $id:ident, $input:ident) => {
        Err($crate::cells::Error::Invalid($message))
    };
    (@miss $next:ident, $context:ident, $id:ident, $input:ident) => {
        $next($context, $id, $input)
    };
}

pub(in crate::cells) use dispatch;

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) use tests::Counter;
