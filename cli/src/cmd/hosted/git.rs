use super::{Error, Result, authority, repo, snapshot};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::process::{Output, Stdio};
use tokio::process::Command;
use uuid::Uuid;

pub(super) fn credential(
    host: Option<&str>,
    generation: Option<Uuid>,
    operation: &str,
) -> Result<()> {
    if operation != "get" {
        return Ok(());
    }
    let Some(host) = host else {
        return Ok(());
    };
    let mut protocol = None;
    let mut requested = None;
    let mut username = None;
    let mut input = io::stdin().lock().take(65536);
    let mut line = String::new();
    loop {
        line.clear();
        let read = input.read_line(&mut line)?;
        if input.limit() == 0 {
            return Ok(());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if read == 0 || line.is_empty() {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Ok(());
        };
        if value.contains(['\r', '\0']) {
            return Ok(());
        }
        match key {
            "protocol" if protocol.is_none() => protocol = Some(value.to_owned()),
            "host" if requested.is_none() => requested = Some(value.to_owned()),
            "username" if username.is_none() => username = Some(value.to_owned()),
            "host" | "protocol" | "username" => return Ok(()),
            _ => {}
        }
    }
    if protocol.as_deref() != Some("https")
        || requested
            .as_deref()
            .and_then(|h| authority(h).ok())
            .as_deref()
            != Some(host)
    {
        return Ok(());
    }
    let accounts = snapshot()?;
    if let Some(account) = accounts.get(host)
        && username.as_ref().is_none_or(|name| name == &account.login)
        && generation.is_none_or(|id| id == account.generation)
    {
        writeln!(
            io::stdout().lock(),
            "username={}\npassword={}\n",
            account.login,
            account.token
        )?;
    }
    Ok(())
}

// Git invokes both credential helpers and process filters with a POSIX shell,
// including on Git for Windows.
pub(crate) fn quoted_executable() -> Result<String> {
    let path = std::env::current_exe()?;
    let path = path
        .to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .ok_or(Error::Input("Git requires a UTF-8 executable path"))?;
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    Ok(format!("'{}'", path.replace('\'', "'\"'\"'")))
}

fn credential_command(host: &str) -> Result<String> {
    let executable = quoted_executable()?;
    Ok(format!(
        "{executable} auth git-credential --hostname '{host}'"
    ))
}

fn helper(command: &str) -> String {
    // Git appends the operation to the shell snippet. Only get needs the CLI.
    // Store and erase must never change the login or start another process.
    format!(r#"!crab_credential() {{ test "$1" != get || exec {command} get; }}; crab_credential"#)
}

fn git() -> Command {
    let mut command = Command::new("git");
    command
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

async fn config(args: &[&str]) -> Result<Output> {
    Ok(git()
        .args(["config", "--global"])
        .args(args)
        .output()
        .await?)
}

pub(super) async fn configure(host: &str, install: bool) -> Result<()> {
    let key = format!("credential.https://{host}.helper");
    let command = credential_command(host)?;
    let value = helper(&command);
    let previous = config(&["--null", "--get-all", &key]).await?;
    if !matches!(previous.status.code(), Some(0 | 1)) {
        return Err(Error::Git("Cannot read global Git configuration"));
    }
    let ours = previous.stdout == format!("\0{value}\0").as_bytes();
    // v2.0.0-alpha.2 through alpha.4 installed the command for every operation.
    // Only upgrade the exact pair we own when setup-git runs again.
    let old = format!("!{command}");
    let upgrade = previous.stdout == format!("\0{old}\0").as_bytes();
    if !install {
        if (ours || upgrade) && !config(&["--unset-all", &key]).await?.status.success() {
            return Err(Error::Git(
                "Signed out, but could not remove the Git helper",
            ));
        }
        return Ok(());
    }
    if ours {
        return Ok(());
    }
    if upgrade {
        if !config(&["--fixed-value", "--replace-all", &key, &value, &old])
            .await?
            .status
            .success()
        {
            return Err(Error::Git("Cannot update global Git configuration"));
        }
        return Ok(());
    }
    if !previous.stdout.is_empty() {
        return Err(Error::Input(
            "A Git helper already exists for this host. Review your global Git configuration first.",
        ));
    }
    if !config(&["--add", &key, ""]).await?.status.success() {
        return Err(Error::Git("Cannot update global Git configuration"));
    }
    if !config(&["--add", &key, &value]).await?.status.success() {
        config(&["--unset-all", &key, "^$"]).await?;
        return Err(Error::Git("Cannot install the Crab Git helper"));
    }
    Ok(())
}

// Fetch and pull follow branch tracking independently of pushRemote,
// remote.pushDefault and any push-only URL.
pub(crate) fn upstream(branch: Option<&str>) -> Result<Option<String>> {
    match branch {
        Some(name) => remote_config(&format!("branch.{name}.remote")),
        None => Ok(None),
    }
}

pub(crate) fn remote_config(key: &str) -> Result<Option<String>> {
    let output = std::process::Command::new("git")
        .args(["config", "--get", key])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(Error::Git("Cannot read Git remote configuration"));
    }
    let value = String::from_utf8(output.stdout)
        .map_err(|_| Error::Input("Expected UTF-8 Git configuration"))?;
    let value = value.strip_suffix('\n').unwrap_or(&value);
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(Error::Input("Invalid Git remote configuration"));
    }
    Ok(Some(value.to_owned()))
}

pub(crate) fn check_remote_url(root: &Path, remote: &str, url: &str, push: bool) -> Result<()> {
    let mut git = std::process::Command::new("git");
    git.current_dir(root).args(["remote", "get-url", "--all"]);
    if push {
        git.arg("--push");
    }
    let output = git.args(["--", remote]).output()?;
    if !output.status.success() || output.stdout != format!("{url}\n").as_bytes() {
        return Err(Error::Input(if push {
            "Expected a single unchanged Git push URL. Check pushurl and Git URL rewrites."
        } else {
            "Expected a single unchanged Git fetch URL. Check remote URLs and Git URL rewrites."
        }));
    }
    Ok(())
}

// An ordinary Git host never receives Crab credentials. Once a login
// matches, a failed account or repository check must stop this read.
pub(crate) async fn read_transport(
    root: &Path,
    url: &str,
    remote: &str,
    skip_smudge: Option<bool>,
) -> Result<Option<Command>> {
    let Some((host, full)) = crab_cli_hosted_target::remote(url) else {
        return Ok(None);
    };
    let accounts = snapshot()?;
    let Some(login) = accounts.get(&host) else {
        return Ok(None);
    };
    repo::verify_transport(&host, &full, login, false).await?;
    let mut cmd = transport(&host, login.generation, url, root).await?;
    // Keep the checkout's LFS downloads on the same repository even when
    // another remote or .lfsconfig supplies a different endpoint.
    let endpoint = format!("{url}/info/lfs");
    cmd.args([
        "-c",
        &format!("lfs.url={endpoint}"),
        "-c",
        &format!("remote.{remote}.lfsurl={endpoint}"),
    ]);
    if let Some(skip) = skip_smudge {
        cmd.env("GIT_LFS_SKIP_SMUDGE", if skip { "1" } else { "0" });
    }
    Ok(Some(cmd))
}

pub(super) async fn clone_repo(
    host: &str,
    generation: Uuid,
    url: &str,
    directory: &Path,
    json: bool,
) -> Result<()> {
    let mut cmd = transport(host, generation, url, Path::new(".")).await?;
    cmd.args(["clone", "--", url]).arg(directory);
    if json {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    if !cmd.status().await?.success() {
        return Err(Error::Git(
            "Git clone failed. Check repository access, certificate trust and the destination directory.",
        ));
    }
    Ok(())
}

pub(super) async fn remotes() -> Result<Vec<String>> {
    let output = git()
        .args([
            "config",
            "--local",
            "--null",
            "--get-regexp",
            r"^remote\..*\.url$",
        ])
        .output()
        .await?;
    if !output.status.success() {
        if !matches!(output.status.code(), Some(1 | 128)) {
            return Err(Error::Git("Cannot read local Git remotes"));
        }
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter_map(|entry| entry.split_once('\n').map(|(_, url)| url.to_owned()))
        .collect())
}

pub(super) async fn transport(
    host: &str,
    generation: Uuid,
    url: &str,
    root: &Path,
) -> Result<Command> {
    let effective = git()
        .current_dir(root)
        .args(["ls-remote", "--get-url", "--", url])
        .output()
        .await?;
    if !effective.status.success() || effective.stdout != format!("{url}\n").as_bytes() {
        return Err(Error::Input(
            "Git would rewrite the selected repository URL",
        ));
    }
    if snapshot()?.get(host).map(|l| l.generation) != Some(generation) {
        return Err(Error::Access("Login changed before Git operation"));
    }
    let command = format!("{} --generation {generation}", credential_command(host)?);
    let credential = format!("credential.helper={}", helper(&command));
    let mut cmd = git();
    cmd.current_dir(root).args([
        "-c",
        "protocol.version=2",
        "-c",
        "http.followRedirects=false",
        "-c",
        "credential.helper=",
        "-c",
        &credential,
    ]);
    Ok(cmd)
}

pub(super) async fn local(args: &[&str]) -> Result<String> {
    let output = git().args(args).output().await?;
    if !output.status.success() {
        return Err(Error::Git(
            "Cannot read local checkout. Check Git state or supply an explicit pull request.",
        ));
    }
    Ok(String::from_utf8(output.stdout)
        .map_err(|_| Error::Git("Git returned invalid text"))?
        .trim_end()
        .to_owned())
}

pub(super) async fn checkout(
    host: &str,
    generation: Uuid,
    url: &str,
    branch: &str,
    oid: &str,
) -> Result<()> {
    if !local(&["status", "--porcelain", "--untracked-files=normal"])
        .await?
        .is_empty()
    {
        return Err(Error::Git("Commit or stash local changes before checkout"));
    }
    let reference = format!("refs/heads/{branch}");
    local(&["check-ref-format", &reference]).await?;
    let fetch = transport(host, generation, url, Path::new("."))
        .await?
        .args([
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            url,
            &reference,
        ])
        .output()
        .await?;
    if !fetch.status.success() {
        return Err(Error::Git("Unable to fetch the pull request head"));
    }
    if local(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"]).await? != oid {
        return Err(Error::Git(
            "Pull request changed while fetching. Inspect the current head.",
        ));
    }
    // Detached checkout cannot reset an existing local branch with the same name.
    if !git()
        .args(["switch", "--detach", oid])
        .output()
        .await?
        .status
        .success()
    {
        return Err(Error::Git(
            "Cannot switch to the verified pull request commit",
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn only_get_invokes_the_read_only_credential_helper() {
    let helper = helper("printf '%s'");
    let command = helper.strip_prefix('!').unwrap();
    for (operation, expected) in [("get", "get"), ("store", ""), ("erase", "")] {
        let reply = std::process::Command::new("sh")
            .args(["-c", &format!("{command} {operation}")])
            .output()
            .unwrap();
        assert!(reply.status.success(), "{operation}");
        assert_eq!(reply.stdout, expected.as_bytes(), "{operation}");
    }
}
