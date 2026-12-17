//! Select the publication transport before loading any project environment.
use super::{Client, Error, Result, git, repo, select, snapshot};
use crate::cmd::add::{AddArgs, AddSummary};
use crate::cmd::push::{self, PushArgs, PushRefOutcome, PushSummaryPayload};
use crate::core::error::CrabError;
use crate::core::output::{JsonlStream, OutputMode, emit_json};
use std::{path::Path, process::Command, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct HostedPush {
    remote: String,
    url: String,
    host: String,
    full: String,
}

fn config(key: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .args(["config", "--get", key])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(Error::Git("Cannot read Git push configuration"));
    }
    let value = String::from_utf8(output.stdout)
        .map_err(|_| Error::Input("Expected UTF-8 Git configuration"))?;
    let value = value.strip_suffix('\n').unwrap_or(&value);
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(Error::Input("Invalid Git push configuration"));
    }
    Ok(Some(value.to_owned()))
}

fn default_remote(local_only: bool) -> crate::core::error::Result<String> {
    let branch = push::current_branch();
    if let Some(branch) = &branch
        && let Some(name) = config(&format!("branch.{branch}.pushRemote"))?
    {
        return Ok(name);
    }
    if let Some(name) = config("remote.pushDefault")? {
        return Ok(name);
    }
    if let Some(branch) = branch
        && let Some(name) = config(&format!("branch.{branch}.remote"))?
    {
        return Ok(name);
    }
    if local_only || config("remote.origin.url")?.is_some() {
        return Ok("origin".into());
    }
    // Keep serverless checkouts with no origin usable. Never retry a selected
    // remote on another transport, even if there is just one storage remote.
    push::resolve_remote_name(None)
}

pub(super) fn check_url(root: &Path, remote: &str, url: &str) -> Result<()> {
    for push in [false, true] {
        let mut git = Command::new("git");
        git.current_dir(root).args(["remote", "get-url", "--all"]);
        if push {
            git.arg("--push");
        }
        let output = git.args(["--", remote]).output()?;
        if !output.status.success() || output.stdout != format!("{url}\n").as_bytes() {
            return Err(Error::Input(
                "Expected a single unchanged Git fetch and push URL. Check pushurl and Git URL rewrites.",
            ));
        }
    }
    Ok(())
}

/// Pin the chosen name for both transports. Local-only ship needs no login.
pub fn route(
    remote: &mut Option<String>,
    local_only: bool,
) -> crate::core::error::Result<Option<HostedPush>> {
    let name = match remote.as_deref() {
        Some(value) => value.to_owned(),
        None => default_remote(local_only)?,
    };
    if name.starts_with("crab://") {
        *remote = Some(name);
        return Ok(None);
    }
    if name.starts_with('-') || name.contains("://") || name.chars().any(char::is_control) {
        return Err(Error::Input("Choose a configured Git remote or a crab:// URL").into());
    }
    let url = config(&format!("remote.{name}.url"))?;
    if local_only && !url.as_deref().is_some_and(|u| u.starts_with("https://")) {
        return Ok(None);
    }
    let url = url.ok_or(Error::Input("No Git push destination. Specify a remote."))?;
    if !local_only {
        check_url(Path::new("."), &name, &url)?;
    }
    *remote = Some(name.clone());
    if url.starts_with("crab://") {
        return Ok(None);
    }
    let (host, full) = repo::remote(&url).ok_or(Error::Input(
        "Expected a Crab Server HTTPS clone URL or a crab:// storage remote",
    ))?;
    Ok(Some(HostedPush {
        remote: name,
        url,
        host,
        full,
    }))
}

// Check only changed paths in the requested pathspec. Git receive has a
// 128 MiB inflated object limit. LFS replaces the blob with a small pointer.
fn check_large_files(patterns: &[String]) -> Result<()> {
    let changed = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--modified",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(patterns)
        .output()?;
    if !changed.status.success() {
        return Err(Error::Git("Cannot inspect paths before staging"));
    }
    for path in changed.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = std::str::from_utf8(path)
            .map_err(|_| Error::Input("Hosted ship requires UTF-8 paths"))?;
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !metadata.is_file() || metadata.len() <= 128 * 1024 * 1024 {
            continue;
        }
        let attr = Command::new("git")
            .args(["check-attr", "-z", "filter", "--", path])
            .output()?;
        if !attr.status.success() || !attr.stdout.ends_with(b"\0filter\0lfs\0") {
            return Err(Error::Input(
                "Files over 128 MiB require Git LFS. Run git lfs install and git lfs track, then ship .gitattributes with the files.",
            ));
        }
    }
    Ok(())
}

impl HostedPush {
    pub(crate) async fn branch(&self, requested: Option<&str>) -> Result<String> {
        if let Some(branch) = requested {
            git::local(&["check-ref-format", "--branch", branch]).await?;
            return Ok(branch.to_owned());
        }
        push::current_branch().ok_or(Error::Input(
            "Detached HEAD. Specify --branch before shipping.",
        ))
    }

    pub(crate) async fn stage(
        &self,
        args: &AddArgs,
        cancel: &CancellationToken,
    ) -> crate::core::error::Result<AddSummary> {
        let start = Instant::now();
        let patterns = args.patterns.clone();
        tokio::task::spawn_blocking(move || check_large_files(&patterns))
            .await
            .map_err(|_| CrabError::Internal("Checking large files failed".into()))??;
        let mut git = tokio::process::Command::new("git");
        // A native clean filter stages chunks in the serverless store. It
        // cannot supply the payloads to a hosted Git receive.
        git.kill_on_drop(true).args([
            "-c",
            "filter.crab.process=",
            "-c",
            "filter.crab.clean=false",
            "-c",
            "filter.crab.required=true",
            "-c",
            "filter.lfs.required=true",
            "add",
            "--verbose",
        ]);
        if args.dry_run {
            git.arg("--dry-run");
        }
        git.arg("--").args(&args.patterns);
        let output = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = git.output() => result.map_err(Error::Io)?,
        };
        if !output.status.success() {
            return Err(Error::Git("Git add failed. Check paths and Git LFS setup. Native Crab filters require a storage remote.").into());
        }
        let files_staged = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .count() as u64;
        if args.dry_run && !args.mode.is_machine() {
            eprintln!("Git would stage {files_staged} paths");
        }
        Ok(AddSummary {
            files_staged,
            duration_ms: start.elapsed().as_millis() as u64,
            ..AddSummary::default()
        })
    }

    pub(crate) async fn authorize(&self) -> Result<Uuid> {
        let accounts = snapshot()?;
        let (_, login) = select(&accounts, Some(&self.host))?;
        let client = Client::new(&self.host, &login.token)?;
        let viewer = client.verify(login).await?;
        if !viewer.scopes.iter().any(|scope| scope == "repo") {
            return Err(Error::Access("Publishing requires the repo scope"));
        }
        repo::require_push(&client, &self.full).await?;
        Ok(login.generation)
    }

    pub async fn run(
        &self,
        args: &PushArgs,
        cancel: &CancellationToken,
    ) -> crate::core::error::Result<()> {
        if args.upload_concurrency.is_some()
            || args.lock_wait_secs.is_some()
            || args.manifest_cas_retries.is_some()
            || args.rebase_on_non_fast_forward
            || args.no_incremental
        {
            return Err(Error::Input(
                "Storage upload, lock, manifest and integration options require a crab:// remote",
            )
            .into());
        }
        let generation = self.authorize().await?;
        let result = self.publish(args, generation, cancel).await?;
        match OutputMode::from_flags(args.json, args.jsonl) {
            OutputMode::Text => {
                for outcome in result.refs {
                    println!(
                        "{}{} -> {} ({})",
                        if args.dry_run { "Would push " } else { "" },
                        outcome.src,
                        outcome.dst,
                        self.remote
                    );
                }
            }
            OutputMode::Json => emit_json("push", "1.0", result)?,
            OutputMode::Jsonl => {
                JsonlStream::new("push.event", "1.0", std::io::stdout()).emit_result(&result)?;
            }
        }
        Ok(())
    }

    pub(crate) async fn publish(
        &self,
        args: &PushArgs,
        generation: Uuid,
        cancel: &CancellationToken,
    ) -> crate::core::error::Result<PushSummaryPayload> {
        let start = Instant::now();
        let mut cmd = push_command(
            Path::new("."),
            &self.host,
            generation,
            &self.remote,
            &self.url,
        )
        .await?;
        if args.no_color {
            cmd.env("NO_COLOR", "1");
        }
        if args.dry_run {
            // Git's dry run can still invoke pre-push hooks that upload payloads.
            cmd.args(["--dry-run", "--no-verify"]);
        }
        if args.force {
            cmd.arg("--force");
        }
        if args.follow_tags {
            cmd.arg("--follow-tags");
        }
        if args.verbose {
            cmd.arg("--verbose");
        }
        cmd.args(["--", &self.remote]);
        if args.refspecs.is_empty() {
            let branch =
                push::current_branch().ok_or(Error::Input("Detached HEAD. Specify a refspec."))?;
            cmd.arg(format!("HEAD:refs/heads/{branch}"));
        } else {
            cmd.args(&args.refspecs);
        }
        let output = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = cmd.output() => result.map_err(Error::Io)?,
        };
        if !output.status.success() {
            return Err(Error::Git("Git push failed. Check remote refs, write access, branch policy and Git LFS. Local commits are preserved.").into());
        }
        let refs = outcomes(&output.stdout)?;
        Ok(PushSummaryPayload {
            refs_pushed: if args.dry_run {
                0
            } else {
                refs.iter().filter(|item| item.status == "ok").count() as u64
            },
            refs,
            remote_url: self.url.clone(),
            duration_ms: start.elapsed().as_millis() as u64,
            ..PushSummaryPayload::default()
        })
    }
}

pub(super) async fn push_command(
    root: &Path,
    host: &str,
    generation: Uuid,
    remote: &str,
    url: &str,
) -> Result<tokio::process::Command> {
    let mut cmd = git::transport(host, generation, url, root).await?;
    // A commit hook can change the remote between ship's preflight and push.
    check_url(root, remote, url)?;
    let endpoint = format!("{url}/info/lfs");
    cmd.args([
        "-c",
        &format!("lfs.pushurl={endpoint}"),
        "-c",
        &format!("remote.{remote}.lfspushurl={endpoint}"),
        "push",
        "--porcelain",
        "--no-recurse-submodules",
    ]);
    Ok(cmd)
}

pub(super) fn outcomes(stdout: &[u8]) -> Result<Vec<PushRefOutcome>> {
    let mut refs = Vec::new();
    for line in stdout.split(|byte| *byte == b'\n') {
        // Git LFS progress can precede the tab-separated Git porcelain records.
        if let [flag @ (b' ' | b'+' | b'*' | b'-' | b'='), b'\t', rest @ ..] = line {
            let pair = rest.split(|b| *b == b'\t').next().unwrap_or_default();
            let (src, dst) = std::str::from_utf8(pair)
                .ok()
                .and_then(|s| s.split_once(':'))
                .filter(|(_, dst)| dst.starts_with("refs/"))
                .ok_or(Error::Invalid(
                    "Unrecognized Git push result. Check the remote before retrying.",
                ))?;
            refs.push(PushRefOutcome {
                src: src.to_owned(),
                dst: dst.to_owned(),
                status: if *flag == b'=' { "up-to-date" } else { "ok" }.into(),
                error: None,
                retryable: None,
                retry_after_secs: None,
            });
        }
    }
    if refs.is_empty() {
        return Err(Error::Invalid(
            "Git did not report a ref. Check the remote before retrying.",
        ));
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::outcomes;

    #[test]
    fn parses_git_push_records_after_lfs_progress() {
        let refs = outcomes(b"Uploading LFS objects: 100%\nTo https://example.org/a/b.git\n*\tHEAD:refs/heads/main\t[new branch]\n=\trefs/tags/v1:refs/tags/v1\t[up to date]\nDone\n").unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].dst, "refs/heads/main");
        assert_eq!(refs[1].status, "up-to-date");
    }

    #[test]
    fn never_reports_success_without_a_ref() {
        assert!(outcomes(b"Done\n").is_err());
        assert!(outcomes(b"*\tbroken\t[new branch]\n").is_err());
    }
}
