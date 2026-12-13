use serde::Serialize;

use crate::error::{AuthServerError, Result};

/// Selects the shipped helper output policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HelperOutputPolicy {
    Receive,
    View,
    ViewRetention,
}

/// Rendered helper process output.
#[derive(Debug, Eq, PartialEq)]
pub struct RenderedHelperOutput {
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub exit_code: i32,
}

/// Renders a JSON helper result into process output and an exit code.
pub fn render_json_result<T: Serialize>(
    policy: HelperOutputPolicy,
    result: Result<T>,
) -> RenderedHelperOutput {
    match result {
        Ok(value) => match serde_json::to_string(&value) {
            Ok(json) => RenderedHelperOutput {
                stdout: Some(json),
                stderr: None,
                exit_code: 0,
            },
            Err(error) => render_error(policy, serialize_error(policy, error)),
        },
        Err(error) => render_error(policy, error),
    }
}

/// Emits a JSON helper result to stdout/stderr and returns the process exit code.
pub fn emit_json_result<T: Serialize>(policy: HelperOutputPolicy, result: Result<T>) -> i32 {
    let rendered = render_json_result(policy, result);
    if let Some(stdout) = rendered.stdout {
        println!("{stdout}");
    }
    if let Some(stderr) = rendered.stderr {
        eprintln!("{stderr}");
    }
    rendered.exit_code
}

fn render_error(policy: HelperOutputPolicy, error: AuthServerError) -> RenderedHelperOutput {
    let (prefix, exit_code) = error_status(policy, &error);
    let stderr = if policy == HelperOutputPolicy::ViewRetention {
        format!("{prefix}: view retention request failed")
    } else {
        format!("{prefix}: {error}")
    };
    RenderedHelperOutput {
        stdout: None,
        stderr: Some(stderr),
        exit_code,
    }
}

fn serialize_error(policy: HelperOutputPolicy, error: serde_json::Error) -> AuthServerError {
    let message = match policy {
        HelperOutputPolicy::Receive => format!("JSON serialize: {error}"),
        HelperOutputPolicy::View | HelperOutputPolicy::ViewRetention => {
            format!("failed to encode view output: {error}")
        }
    };
    AuthServerError::Internal(message)
}

fn error_status(policy: HelperOutputPolicy, error: &AuthServerError) -> (&'static str, i32) {
    match (policy, error) {
        (HelperOutputPolicy::ViewRetention, error) if retention_conflict(error) => ("conflict", 2),
        (
            HelperOutputPolicy::Receive,
            AuthServerError::CasConflict { .. } | AuthServerError::NonFastForward { .. },
        ) => ("conflict", 2),
        (
            HelperOutputPolicy::Receive,
            AuthServerError::CorruptObject { .. }
            | AuthServerError::NotFound { .. }
            | AuthServerError::Configuration { .. }
            | AuthServerError::LiteralAdmission(_),
        ) => ("invalid", 1),
        _ => ("error", 1),
    }
}

fn retention_conflict(error: &AuthServerError) -> bool {
    use crab_coordination::CoordinationError;
    use object_store::Error;

    match error {
        AuthServerError::NotFound { .. } | AuthServerError::CasConflict { .. } => true,
        AuthServerError::Read(source) => matches!(
            source.as_ref(),
            crab_read::ReadError::Retention(
                CoordinationError::ReadRetentionLost { .. }
                    | CoordinationError::ObjectStore {
                        source: Error::NotFound { .. }
                            | Error::Precondition { .. }
                            | Error::AlreadyExists { .. },
                        ..
                    }
            )
        ),
        _ => false,
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
