//! Environment sanitization for stage execution.
//!
//! Produces the environment block a child process runs with, per the
//! stage's [`EnvSpec`]. Inherit copies the whole parent environment
//! (and omits it from the stage hash — see R7 warning path).
//! Allowlist copies only the named vars. Empty still injects the
//! minimum a reasonable child needs (`PATH`, `HOME`, `TMPDIR`, and
//! `SystemRoot` on Windows). These do not participate in the stage hash.

use std::collections::HashMap;

use crate::stage::EnvSpec;

/// Variables injected into every sanitized env regardless of policy.
/// They are required for almost any process to run and never affect
/// the stage hash — users who care about hermeticity should declare
/// them explicitly via [`EnvSpec::Allowlist`].
const MINIMUM_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    // Windows process startup and native runtimes need the system DLL location.
    #[cfg(windows)]
    "SystemRoot",
];

/// Produce the environment block a stage will run with, based on its
/// [`EnvSpec`].
pub fn sanitize(spec: &EnvSpec) -> HashMap<String, String> {
    match spec {
        EnvSpec::Inherit => std::env::vars().collect(),

        EnvSpec::Allowlist(names) => {
            let mut out = HashMap::new();
            // Minimum vars first so an allowlist entry with the same
            // name takes precedence — the user's declared value wins.
            inject_minimums(&mut out);
            for name in names {
                if let Ok(value) = std::env::var(name) {
                    out.insert(name.clone(), value);
                }
            }
            out
        }

        EnvSpec::Empty => {
            let mut out = HashMap::new();
            inject_minimums(&mut out);
            out
        }
    }
}

fn inject_minimums(out: &mut HashMap<String, String>) {
    for name in MINIMUM_VARS {
        if let Ok(value) = std::env::var(name) {
            out.insert((*name).to_owned(), value);
        }
    }
}

/// Return a human-readable label for an [`EnvSpec`] — used by
/// telemetry and by the first-run warn path for [`EnvSpec::Inherit`].
pub fn policy_label(spec: &EnvSpec) -> &'static str {
    match spec {
        EnvSpec::Inherit => "inherit",
        EnvSpec::Allowlist(_) => "allowlist",
        EnvSpec::Empty => "empty",
    }
}

#[cfg(test)]
#[path = "env_tests.rs"]
mod tests;
