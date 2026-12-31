//! Publish the current branch of an existing Git worktree after repository creation.
use super::{Error, Result, publication};
use std::path::{Path, PathBuf};
use tokio::process::Command;
use uuid::Uuid;

pub(super) struct Source {
    root: PathBuf,
    remote: String,
    refspec: Option<String>,
}

async fn read(root: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .await?;
    if !result.status.success() {
        return Err(Error::Input(
            "Expected a Git worktree and a committed branch for --push",
        ));
    }
    Ok(String::from_utf8(result.stdout)
        .map_err(|_| Error::Input("Git returned invalid text"))?
        .trim_end_matches('\n')
        .to_owned())
}

impl Source {
    pub(super) async fn prepare(
        root: PathBuf,
        remote: Option<String>,
        push: bool,
        url: &str,
    ) -> Result<Self> {
        let remote = remote.unwrap_or_else(|| "origin".into());
        if !crab_cli_hosted_target::component(&remote) || remote.starts_with('-') {
            return Err(Error::Input("Invalid Git remote name"));
        }
        let root = root.canonicalize()?;
        let actual = read(&root, &["rev-parse", "--show-toplevel"]).await?;
        if Path::new(&actual).canonicalize()? != root {
            return Err(Error::Input("Use the root of the source worktree"));
        }
        if read(&root, &["remote"])
            .await?
            .lines()
            .any(|name| name == remote)
        {
            return Err(Error::Input(
                "Git remote already exists. Choose another --remote before creating.",
            ));
        }
        // Git get-url requires a persisted remote. Check matching rewrite
        // prefixes before creation, then verify the effective URLs after add.
        let rewrites = Command::new("git")
            .current_dir(&root)
            .args([
                "config",
                "--null",
                "--get-regexp",
                r"^url\..*\.(push)?insteadof$",
            ])
            .output()
            .await?;
        if !matches!(rewrites.status.code(), Some(0 | 1)) {
            return Err(Error::Git("Cannot check Git URL rewrites"));
        }
        for entry in rewrites.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let prefix = entry.splitn(2, |b| *b == b'\n').nth(1).unwrap_or_default();
            if url.as_bytes().starts_with(prefix) {
                return Err(Error::Input("Git would rewrite the new repository URL"));
            }
        }
        let refspec = if push {
            let branch = read(&root, &["symbolic-ref", "--quiet", "HEAD"]).await?;
            if !branch.starts_with("refs/heads/") {
                return Err(Error::Input("Select a local branch for --push"));
            }
            let oid = read(
                &root,
                &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
            )
            .await?;
            Some(format!("{oid}:{branch}"))
        } else {
            None
        };
        Ok(Self {
            root,
            remote,
            refspec,
        })
    }

    pub(super) async fn attach(&self, host: &str, generation: Uuid, url: &str) -> Result<()> {
        if !Command::new("git")
            .current_dir(&self.root)
            .args(["remote", "add", &self.remote, url])
            .output()
            .await?
            .status
            .success()
        {
            return Err(Error::Git("Could not add the new Git remote"));
        }
        if let Some(refspec) = &self.refspec {
            let output = publication::push_command(&self.root, host, generation, &self.remote, url)
                .await?
                .args(["--", &self.remote, refspec])
                .output()
                .await?;
            if !output.status.success() {
                return Err(Error::Git(
                    "Initial push failed. Inspect the remote refs before retrying crab push.",
                ));
            }
            publication::outcomes(&output.stdout)?;
        } else {
            publication::check_url(&self.root, &self.remote, url)?;
        }
        Ok(())
    }
}
