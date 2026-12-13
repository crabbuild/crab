//! Git-credential-helper adapter for the remote-helper auth path.
//!
//! This module wraps `gix_credentials::helper::Cascade` behind a thin
//! crab API. It sits *parallel* to the cloud-identity `CredentialProvider`
//! trait in `auth/mod.rs`, not in front of it. Crab's remote helper
//! consults this adapter only when:
//!
//!   1. No explicit cloud-SDK credentials resolved (no STS env, no
//!      configured `CredentialProvider`), and
//!   2. The transport needs HTTP-shaped basic auth (for example when
//!      `crab://` routes through a signed-URL gateway that accepts
//!      bearer tokens).
//!
//! The precedence is fixed and documented in
//! `docs/guides/auth/enterprise-auth.md` under "Credential helper
//! interop":
//!
//! ```text
//!   explicit STS env / config
//! → cloud SDK default credential chain (`from_env()`)
//! → git credential helper cascade (this module)
//! → anonymous
//! ```
//!
//! Today this is forward-looking scaffolding. The actual remote-helper
//! call sites still resolve cloud-native S3 auth through
//! `auth::build_store`; wiring from `git/remote_helper.rs` into
//! [`resolve`] lands when an HTTP auth path is added. See
//! `docs/guides/auth/enterprise-auth.md` for the user-facing model.
//!
//! ## Design notes
//!
//! * `gix_credentials::helper::Cascade::invoke` does two things in one
//!   call: `Action::Get` for retrieval, `Action::Store` / `Action::Erase`
//!   for lifecycle management. This adapter exposes two methods so the
//!   caller doesn't have to care about `NextAction` threading.
//! * Helper discovery reads the user/repo gitconfig through
//!   `gix_config::File`. Once Req 8's `GixConfigResolver` lands, this
//!   module will delegate discovery to the resolver; for now it reads
//!   the files directly because `gix_config` is already a dep.
//! * `!command` shell-execution form is handled for free by
//!   `gix_credentials::Program::from_custom_definition`, which parses
//!   the standard git-config spelling of helper values.
//! * `erase` iterates every configured helper so helpers that cache
//!   locally (osxkeychain, libsecret) actually forget the credential.

#![cfg(feature = "gix-credentials")]

use std::path::Path;

use bstr::ByteSlice;
use gix_credentials::helper::{Action, Cascade, NextAction};
use gix_credentials::{Program, protocol};

use crate::core::error::{CrabError, Result};
use crate::gix_boundary;

/// A credential answer returned by a configured credential helper.
///
/// Carries the identity plus an opaque handle the caller passes back
/// to [`erase`] when the credential gets rejected (401/403). Callers
/// that only need username/password can read [`Self::username`] and
/// [`Self::password`] directly.
#[derive(Debug, Clone)]
pub struct CredentialAnswer {
    /// Git-credential helper username.
    pub username: String,
    /// Git-credential helper password (or token).
    pub password: String,
    /// OAuth refresh token, if the helper emitted one.
    pub oauth_refresh_token: Option<String>,
    /// Opaque payload that [`erase`] feeds back to the helper cascade
    /// so helpers with local caches (osxkeychain, libsecret) can evict
    /// the exact credential they returned.
    next: NextAction,
}

impl CredentialAnswer {
    /// Borrow the username for display / redaction.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Borrow the password for transport construction. Do not log.
    pub fn password(&self) -> &str {
        &self.password
    }
}

/// Resolve a credential for `url` via the configured helper cascade.
///
/// Returns `Ok(None)` when no helper is configured (caller falls back
/// to anonymous). Returns `Ok(Some(answer))` when any helper in the
/// cascade produced a complete identity.
///
/// `config` is an in-memory `gix_config::File` representing the merged
/// git config for the caller. Typically produced via
/// `gix_config::File::from_git_dir(...)` or equivalent; at the
/// boundary call site the Req 8 resolver will supply it.
pub fn resolve(url: &str, config: &gix_config::File<'_>) -> Result<Option<CredentialAnswer>> {
    let _span = gix_boundary!("credentials", "resolve").entered();

    let programs = helpers_for(config, url);
    if programs.is_empty() {
        return Ok(None);
    }

    let mut cascade = Cascade::default().extend(programs);
    let action = Action::get_for_url(url.to_owned());
    let prompt = prompt_disabled();

    let outcome = {
        let _invoke_span = gix_boundary!("credentials", "cascade_invoke").entered();
        cascade.invoke(action, prompt)
    };

    match outcome {
        Ok(Some(protocol_outcome)) => {
            let protocol::Outcome { identity, next } = protocol_outcome;
            Ok(Some(CredentialAnswer {
                username: identity.username,
                password: identity.password,
                oauth_refresh_token: identity.oauth_refresh_token,
                next,
            }))
        }
        // The helper returned but couldn't produce a complete identity.
        // Treat like "no helper configured" — caller falls through to
        // anonymous. This matches git's own behavior on an empty helper
        // response.
        Ok(None) => Ok(None),
        Err(protocol::Error::IdentityMissing { .. } | protocol::Error::Quit) => Ok(None),
        Err(err) => Err(CrabError::GixCreds(err)),
    }
}

/// Evict `answer` from every configured helper after a 401/403.
///
/// Safe to call with a helper cascade that doesn't support erase —
/// programs that ignore `action=erase` simply do nothing.
pub fn erase(url: &str, config: &gix_config::File<'_>, answer: CredentialAnswer) -> Result<()> {
    let _span = gix_boundary!("credentials", "erase").entered();

    let programs = helpers_for(config, url);
    if programs.is_empty() {
        return Ok(());
    }

    let mut cascade = Cascade::default().extend(programs);
    let action = answer.next.erase();

    let _invoke_span = gix_boundary!("credentials", "cascade_invoke_erase").entered();
    match cascade.invoke(action, prompt_disabled()) {
        Ok(_) => Ok(()),
        Err(err) => Err(CrabError::GixCreds(err)),
    }
}

/// Collect the ordered list of helper programs that apply to `url`.
///
/// Global `credential.helper` entries come first, followed by any
/// `credential.<url>.helper` entries whose subsection matches `url`
/// by prefix. This mirrors git's own resolution order.
///
/// `!command` values are parsed through
/// `gix_credentials::Program::from_custom_definition`, which knows
/// about the shell-script form, bare names (`osxkeychain`,
/// `libsecret`, `manager-core`, …), and absolute paths with
/// arguments.
fn helpers_for(config: &gix_config::File<'_>, url: &str) -> Vec<Program> {
    let mut programs = Vec::new();

    // Iterate every `[credential]` and `[credential "<pattern>"]`
    // section in declaration order. git's semantics: an empty
    // `helper =` value clears the list (so a trusted section can
    // reset an untrusted one).
    if let Some(sections) = config.sections_by_name("credential") {
        for section in sections {
            if !section_matches(section.header().subsection_name(), url) {
                continue;
            }
            for value in section.values("helper") {
                let raw = value.as_bstr();
                if raw.trim().is_empty() {
                    programs.clear();
                } else {
                    programs.push(Program::from_custom_definition(raw.to_vec()));
                }
            }
        }
    }

    programs
}

/// Match a `credential.<pattern>.helper` subsection against `url`.
///
/// `None` means the section applies to every URL (plain
/// `[credential]`). A `Some(pattern)` is a literal prefix match on the
/// URL. git's real matching also normalizes the URL (drops default
/// ports, lower-cases the host); that full algorithm lives in
/// `gix::config::snapshot::credential_helpers` and will be adopted
/// when Req 8's resolver pulls it in. Prefix matching is enough for
/// the current forward-looking call sites.
fn section_matches(subsection: Option<&bstr::BStr>, url: &str) -> bool {
    match subsection {
        None => true,
        Some(pattern) => {
            let Ok(pat) = std::str::from_utf8(pattern) else {
                return false;
            };
            url.starts_with(pat)
        }
    }
}

/// Build a `gix_prompt::Options` with prompting disabled.
///
/// Crab never wants the credential helper to open an interactive
/// prompt; the remote helper runs under `git push` / `git fetch`
/// which owns stdin. If no cached credential is available we fall
/// through to anonymous instead of hanging for input.
fn prompt_disabled() -> gix_prompt::Options<'static> {
    gix_prompt::Options {
        mode: gix_prompt::Mode::Disable,
        ..Default::default()
    }
}

/// Open a gix config file suitable for feeding into [`resolve`] /
/// [`erase`].
///
/// Wrapper over `gix_config::File::from_git_dir` that maps its error
/// into `CrabError`. Returns an empty config if `git_dir` does not
/// contain a readable config (which is the normal case for a fresh
/// remote-helper invocation in a directory that git hasn't yet
/// initialized).
///
/// Most callers should use this helper instead of reaching into
/// `gix_config` directly.
pub fn open_git_dir_config(git_dir: &Path) -> Result<gix_config::File<'static>> {
    let _span = gix_boundary!("credentials", "open_git_dir_config").entered();

    match gix_config::File::from_git_dir(git_dir.to_path_buf()) {
        Ok(cfg) => Ok(cfg),
        Err(err) => Err(CrabError::Internal(format!(
            "failed to read git config at {}: {err}",
            git_dir.display()
        ))),
    }
}

#[cfg(all(test, feature = "gix-credentials"))]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "gix_credentials_adapter_tests.rs"]
mod tests;
