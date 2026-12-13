//! Commit composer backend.
//!
//! Implements the `git_commit` RPC verb for the desktop agent. Builds
//! a `git commit` invocation from structured params — amend, sign-off,
//! GPG/SSH signing, author-date override, and co-author trailers — and
//! returns the resulting commit SHA + subject.
//!
//! Signing delegates entirely to git's own config (`user.signingkey` +
//! GPG/SSH agent). The app never holds private keys.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use tracing::debug;

use crate::{AgentError, Result};

/// Parameters for the `git_commit` verb.
#[derive(Debug, Deserialize)]
pub struct GitCommitParams {
    pub repo_id: String,
    /// Commit message subject (+ optional body). Must not be empty.
    pub message: String,
    /// Commit current working contents of only these literal paths.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// When true, amend the current HEAD commit.
    #[serde(default)]
    pub amend: Option<bool>,
    /// When true, add `Signed-off-by` trailer (`--signoff`).
    #[serde(default)]
    pub sign_off: Option<bool>,
    /// When true, GPG/SSH-sign the commit (`-S`).
    #[serde(default)]
    pub sign: Option<bool>,
    /// Author date handling:
    /// - `"keep"` on amend: preserve original date (git default on amend)
    /// - `"now"`: pass `--date=now`
    /// - any other string: treated as ISO 8601, passed as `--date=<value>`
    /// - `None`: don't pass `--date`
    #[serde(default)]
    pub author_date: Option<String>,
    /// Co-author trailers appended to the commit message body.
    /// Each entry should be in `Name <email>` format.
    #[serde(default)]
    pub co_authored_by: Option<Vec<String>>,
}

/// Execute `git commit` with the given params and return the new
/// commit's SHA and subject.
pub async fn git_commit(work_dir: &Path, params: &GitCommitParams) -> Result<Value> {
    // Validate: message must not be empty.
    if params.message.trim().is_empty() {
        return Err(AgentError::Other(
            "commit message must not be empty".to_owned(),
        ));
    }

    let amend = params.amend.unwrap_or(false);
    let sign_off = params.sign_off.unwrap_or(false);
    let sign = params.sign.unwrap_or(false);

    // Build the final commit message with co-author trailers.
    let final_message = build_message(&params.message, params.co_authored_by.as_deref());

    // Build args.
    let mut args: Vec<String> = vec!["commit".into()];

    if amend {
        args.push("--amend".into());
    }
    if sign_off {
        args.push("--signoff".into());
    }
    if sign {
        args.push("-S".into());
    }

    // Handle author_date.
    if let Some(ref date_val) = params.author_date {
        match date_val.as_str() {
            "keep" => {
                // On amend, git preserves the original date by default.
                // Nothing to pass.
            }
            "now" => {
                args.push("--date=now".into());
            }
            other => {
                args.push(format!("--date={other}"));
            }
        }
    }

    args.push("-m".into());
    args.push(final_message);

    if let Some(paths) = &params.paths {
        if paths.is_empty() {
            return Err(AgentError::Other(
                "Select at least one file to commit".into(),
            ));
        }
        for path in paths {
            crab_sdk::GitPath::new(path.as_bytes().to_vec())?;
        }
        // Git owns partial-commit locking, hooks and index reconciliation.
        // Other staged paths stay staged for the user's next commit.
        args.extend(["--only".into(), "--".into()]);
        args.extend(paths.iter().cloned());
    }

    debug!(args = ?args, "git commit");

    let mut command = crate::shellout::git_command()?;
    command
        .arg("--literal-pathspecs")
        .args(&args)
        .current_dir(work_dir);
    let out = command.output().await?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(AgentError::Cli {
            status: out.status.code().unwrap_or(-1),
            stderr,
        });
    }

    // Parse the SHA from git's output. git prints something like:
    //   [main abc1234] subject line
    // or on amend:
    //   [main abc1234] subject line
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (sha, subject) = parse_commit_output(&stdout);

    Ok(json!({
        "sha": sha,
        "subject": subject,
        "amend": amend,
    }))
}

/// Build the final commit message, appending co-author trailers if
/// provided.
fn build_message(message: &str, co_authors: Option<&[String]>) -> String {
    let co_authors = match co_authors {
        Some(list) if !list.is_empty() => list,
        _ => return message.to_owned(),
    };

    let mut result = message.to_owned();

    // Ensure there's a blank line separating the body from trailers.
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result.push('\n');

    for author in co_authors {
        result.push_str(&format!("Co-authored-by: {author}\n"));
    }

    result
}

/// Parse git commit output to extract SHA and subject.
/// Git prints: `[branch sha_prefix] subject`
fn parse_commit_output(output: &str) -> (String, String) {
    // Look for the pattern `[<ref> <sha>] <subject>` in the first line.
    let first_line = output.lines().next().unwrap_or("");

    if let Some(bracket_end) = first_line.find(']') {
        let inside = &first_line[1..bracket_end];
        let subject = first_line[bracket_end + 1..].trim().to_owned();

        // Inside brackets: "branch sha" or "branch (root-commit) sha"
        let sha = inside.split_whitespace().last().unwrap_or("").to_owned();

        (sha, subject)
    } else {
        // Fallback: read HEAD to get the SHA.
        (String::new(), first_line.to_owned())
    }
}

#[cfg(test)]
#[path = "git_commit_tests.rs"]
mod tests;
