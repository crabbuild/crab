//! Crab Server commands. These run before any project or provider configuration.
mod api;
mod browse;
mod client;
mod collaboration;
mod device;
mod discovery;
mod discussion;
pub(crate) mod git;
mod issue;
mod label;
mod pr;
mod pr_review;
mod pr_workflow;
mod project;
pub mod publication;
mod release;
mod repo;
mod repo_admin;
mod ruleset;
mod source;
mod xet;

use clap::{Args, Subcommand};
use crab_auth::token_cache::{ServerLogin, ServerLogins};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Read},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::{
    error::{CrabError, ServerError as Error},
    output::{OutputMode, emit_json},
};
use client::Client;
use collaboration::{Org, Target};
use discovery::Search;

type Result<T> = std::result::Result<T, Error>;
type Accounts = BTreeMap<String, ServerLogin>;

#[derive(Subcommand)]
pub enum Command {
    /// Sign in to Crab Server and configure Git.
    Auth {
        #[command(flatten)]
        options: Options,
        #[command(subcommand)]
        action: Auth,
    },
    /// Create, clone and administer Crab Server repositories.
    Repo {
        #[command(flatten)]
        options: Options,
        #[command(subcommand)]
        action: repo::Repo,
    },
    /// List your organizations on Crab Server.
    Org {
        #[command(flatten)]
        options: Options,
        #[command(subcommand)]
        action: Org,
    },
    /// Manage a repository's labels.
    Label {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: label::Label,
    },
    /// Track and discuss repository issues.
    Issue {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: issue::Issue,
    },
    /// Propose, review and merge changes.
    Pr {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: pr::Pr,
    },
    /// Plan work in a repository or organization project.
    Project {
        #[command(flatten)]
        target: Target,
        /// Organization UUID instead of a repository.
        #[arg(long, global = true, conflicts_with = "repo")]
        org: Option<Uuid>,
        #[command(subcommand)]
        action: project::Project,
    },
    /// Publish Git releases and transfer verified assets on Crab Server.
    Release {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: release::Release,
    },
    /// Inspect local and inherited repository rules.
    Ruleset {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: ruleset::Ruleset,
    },
    /// Show personal issues and pull requests across accessible repositories.
    Status {
        #[command(flatten)]
        options: Options,
        #[command(flatten)]
        feed: discovery::Inbox,
    },
    /// Search repositories, code, issues and pull requests.
    Search {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: Search,
    },
    /// Send an authenticated REST or GraphQL request to Crab Server.
    Api(api::Api),
}

#[derive(Args)]
pub struct Options {
    /// HTTPS host, optionally including a port.
    #[arg(long,global=true,value_parser=authority)]
    hostname: Option<String>,
    /// Print a versioned JSON result.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
pub enum Auth {
    /// Sign in through the browser or supply a personal access token.
    Login {
        /// Request browser approval, including from scripts.
        #[arg(short = 'w', long)]
        web: bool,
        /// Show the verification link and code without opening a browser.
        #[arg(long)]
        headless: bool,
        /// Read a token from stdin or a hidden terminal prompt.
        #[arg(long, conflicts_with_all = ["web", "headless"])]
        with_token: bool,
    },
    /// Verify the signed-in account and granted permissions online.
    Status,
    /// Activate a saved account after verifying its identity online.
    Switch {
        #[arg(long)]
        user: String,
    },
    /// Remove all local accounts and Crab's Git helper for this host.
    Logout,
    /// Install a Git credential helper for the selected HTTPS host.
    SetupGit,
    #[command(hide = true)]
    XetTransfer {
        #[arg(long)]
        generation: Uuid,
        #[arg(long)]
        repo: String,
    },
    #[command(hide = true)]
    GitCredential {
        #[arg(long)]
        generation: Option<Uuid>,
        operation: String,
    },
}

fn authority(value: &str) -> std::result::Result<String, &'static str> {
    let invalid = "expected an HTTPS hostname or hostname:port";
    if value.is_empty()
        || value.ends_with(':')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err(invalid);
    }
    let url = url::Url::parse(&format!("https://{value}")).map_err(|_| invalid)?;
    if url.port() == Some(0) || url.host_str().is_none() {
        return Err(invalid);
    }
    Ok(url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
}

fn select<'a>(
    accounts: &'a Accounts,
    hostname: Option<&'a str>,
) -> Result<(&'a str, &'a ServerLogin)> {
    let host = match hostname {
        Some(host) => host,
        None if accounts.len() > 1 => {
            return Err(Error::Input(
                "Multiple server logins. Specify --hostname HOST.",
            ));
        }
        None => accounts.keys().next().map_or("", String::as_str),
    };
    let login = accounts.get(host).ok_or(Error::Access(
        "No server login. Run crab auth login --hostname HOST.",
    ))?;
    Ok((host, login))
}

fn snapshot() -> Result<Accounts> {
    tokio::task::block_in_place(|| Ok(ServerLogins::open()?.snapshot()?))
}

fn replace(host: &str, expected: Option<Uuid>, login: Option<ServerLogin>) -> Result<()> {
    tokio::task::block_in_place(|| Ok(ServerLogins::open()?.replace(host, expected, login)?))
}

fn token_input(json: bool) -> Result<String> {
    let token = if !io::stdin().is_terminal() {
        let mut token = String::new();
        io::stdin().take(8193).read_to_string(&mut token)?;
        if token.len() > 8192 {
            return Err(Error::Input("Token input too large"));
        }
        token.trim_end_matches(['\r', '\n']).to_owned()
    } else if !json && io::stderr().is_terminal() {
        eprint!("Personal access token: ");
        console::Term::stderr().read_secure_line()?
    } else {
        return Err(Error::Input(
            "Pipe a personal access token to crab auth login --hostname HOST --with-token",
        ));
    };
    if token.is_empty() || token.len() > 8192 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Input("Expected one personal access token"));
    }
    Ok(token)
}

#[derive(Serialize)]
struct Identity<'a> {
    host: &'a str,
    login: &'a str,
    scopes: Vec<String>,
}

impl Options {
    fn print(
        &self,
        schema: &'static str,
        data: impl Serialize,
        text: impl FnOnce(),
    ) -> crate::core::error::Result<()> {
        if self.json {
            emit_json(schema, "1.0", data)
        } else {
            text();
            Ok(())
        }
    }
}

impl Command {
    pub fn output_mode(&self) -> OutputMode {
        match self {
            Self::Status { options, .. }
            | Self::Auth { options, .. }
            | Self::Repo { options, .. }
            | Self::Org { options, .. } => OutputMode::from_flags(options.json, false),
            Self::Label { target, .. }
            | Self::Issue { target, .. }
            | Self::Project { target, .. }
            | Self::Release { target, .. }
            | Self::Ruleset { target, .. }
            | Self::Pr { target, .. }
            | Self::Search { target, .. } => OutputMode::from_flags(target.options.json, false),
            Self::Api(_) => OutputMode::Text,
        }
    }

    pub fn schema(&self) -> &'static str {
        match self {
            Self::Auth { action, .. } => match action {
                Auth::Login { .. } => "server.auth.login",
                Auth::Switch { .. } => "server.auth.switch",
                Auth::Logout => "server.auth.logout",
                Auth::Status => "server.auth.status",
                Auth::SetupGit => "server.auth.setup-git",
                Auth::XetTransfer { .. } => "server.auth.xet-transfer",
                Auth::GitCredential { .. } => "server.auth.git-credential",
            },
            Self::Repo { action, .. } => action.schema(),
            Self::Org { .. } => "server.org.list",
            Self::Label { action, .. } => action.schema(),
            Self::Issue { action, .. } => action.schema(),
            Self::Pr { action, .. } => action.schema(),
            Self::Project { action, .. } => action.schema(),
            Self::Release { action, .. } => action.schema(),
            Self::Ruleset { action, .. } => action.schema(),
            Self::Search { action, .. } => action.schema(),
            Self::Status { .. } => "server.status",
            Self::Api(_) => "server.api",
        }
    }

    pub async fn run(self, cancel: &CancellationToken) -> crate::core::error::Result<()> {
        tokio::select! {
            biased;
            () = cancel.cancelled()=>Err(CrabError::Cancelled),
            result = self.execute()=>result,
        }
    }

    async fn execute(self) -> crate::core::error::Result<()> {
        let schema = self.schema();
        match self {
            Self::Auth { options, action } => action.run(&options, schema).await,
            Self::Repo { options, action } => action.run(&options, &snapshot()?).await,
            Self::Org { options, action } => action.run(&options, schema).await,
            Self::Label { target, action } => target.print(
                schema,
                action.run(&target.resolve(&snapshot()?).await?).await?,
            ),
            Self::Issue { target, action } => target.print(
                schema,
                action.run(&target.resolve(&snapshot()?).await?).await?,
            ),
            Self::Project {
                target,
                org,
                action,
            } => action.run(&target, org, schema).await,
            Self::Release { target, action } => action.run(&target, schema).await,
            Self::Ruleset { target, action } => action.run(&target, schema).await,
            Self::Search { target, action } => action.run(&target, schema).await,
            Self::Status { options, feed } => feed.run(&options, schema).await,
            Self::Pr { target, action } => action.run(&target, schema).await,
            Self::Api(api) => Ok(api.run().await?),
        }
    }
}

impl Auth {
    async fn run(self, options: &Options, schema: &'static str) -> crate::core::error::Result<()> {
        let hostname = options.hostname.as_deref();
        if let Self::XetTransfer { generation, repo } = self {
            let accounts = snapshot()?;
            let (host, login) = select(&accounts, hostname)?;
            if generation != login.generation {
                return Err(Error::Access("Login changed before Xet upload").into());
            }
            return Ok(xet::run(host, &repo, login).await?);
        }
        if let Self::GitCredential {
            operation,
            generation,
        } = self
        {
            return Ok(git::credential(hostname, generation, &operation)?);
        }
        if let Self::Switch { user } = self {
            let host = hostname.ok_or(Error::Input("Specify --hostname HOST"))?;
            let (generation, mut login) =
                tokio::task::block_in_place(|| ServerLogins::open()?.candidate(host, &user))
                    .map_err(Error::from)?
                    .ok_or(Error::Access(
                        "No saved login for that account on this host",
                    ))?;
            let viewer = Client::new(host, &login.token)?.verify(&login).await?;
            login.generation = Uuid::now_v7();
            replace(host, Some(generation), Some(login))?;
            return options.print(
                schema,
                Identity {
                    host,
                    login: &viewer.login,
                    scopes: viewer.scopes,
                },
                || println!("Switched to {} on {host}", viewer.login),
            );
        }
        if let Self::Login {
            web,
            headless,
            with_token,
        } = self
        {
            let host = hostname.ok_or(Error::Input(
                "Specify the Crab Server host with --hostname HOST",
            ))?;
            let accounts = snapshot()?;
            let token = if with_token {
                tokio::task::block_in_place(|| token_input(options.json))?
            } else if web
                || headless
                || (!options.json && io::stdin().is_terminal() && io::stderr().is_terminal())
            {
                device::login(host, headless).await?
            } else {
                return Err(Error::Input(
                    "Specify --web, --headless or --with-token for non-interactive login",
                )
                .into());
            };
            let viewer = Client::new(host, &token)?.viewer().await?;
            if !with_token && viewer.scopes != ["repo", "read:org"] {
                return Err(Error::Access(
                    "Browser login scopes differ from the approved request. Revoke the token in Settings.",
                )
                .into());
            }
            let login = ServerLogin {
                login: viewer.login.clone(),
                node_id: viewer.node_id,
                token,
                generation: Uuid::now_v7(),
            };
            replace(host, accounts.get(host).map(|l| l.generation), Some(login))?;
            let identity = Identity {
                host,
                login: &viewer.login,
                scopes: viewer.scopes,
            };
            return options.print(schema, &identity, || {
                println!("Signed in to {host} as {}", identity.login);
                println!("Scopes: {}", identity.scopes.join(", "));
            });
        }
        let accounts = snapshot()?;
        let (host, login) = select(&accounts, hostname)?;
        if matches!(self, Self::Logout) {
            replace(host, Some(login.generation), None)?;
            git::configure(host, false).await?;
            return options.print(
                schema,
                serde_json::json!({"host":host,"login":login.login}),
                || {
                    println!(
                        "Signed out of {host}. Revoke the token in Crab Server Settings if needed."
                    );
                },
            );
        }
        let viewer = Client::new(host, &login.token)?.verify(login).await?;
        let setup = matches!(self, Self::SetupGit);
        if setup {
            git::configure(host, true).await?;
        }
        let identity = Identity {
            host,
            login: &viewer.login,
            scopes: viewer.scopes,
        };
        options.print(schema, &identity, || {
            if setup {
                println!("Configured Git for {host}");
            }
            println!("{host}  {}  {}", identity.login, identity.scopes.join(", "));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_authority_canonicalizes_https_without_accepting_credentials_or_paths() {
        for (value, expected) in [
            ("HOST.test:443", "host.test"),
            ("host.test:8443", "host.test:8443"),
            ("[::1]:9443", "[::1]:9443"),
        ] {
            assert_eq!(authority(value).unwrap(), expected);
        }
        for value in [
            "",
            "http://host.test",
            "host.test/",
            "alice@host.test",
            "host.test?token",
            "host.test#",
            "host.test:0",
            "host.test:",
            "host.test:65536",
            "host.test%2fuser",
            "host.test\\user",
        ] {
            assert!(authority(value).is_err(), "{value}");
        }
    }

    #[test]
    fn only_a_single_server_login_can_be_inferred() {
        let mut accounts = Accounts::new();
        assert!(matches!(select(&accounts, None), Err(Error::Access(_))));
        let login = ServerLogin {
            login: "alice".into(),
            node_id: "u1".into(),
            token: "test".into(),
            generation: Uuid::now_v7(),
        };
        accounts.insert("host.test".into(), login.clone());
        assert_eq!(select(&accounts, None).unwrap().0, "host.test");
        assert!(matches!(
            select(&accounts, Some("host.test:8443")),
            Err(Error::Access(_))
        ));
        accounts.insert("host.test:8443".into(), login);
        assert!(matches!(select(&accounts, None), Err(Error::Input(_))));
        assert_eq!(
            select(&accounts, Some("host.test:8443")).unwrap().0,
            "host.test:8443"
        );
    }
}
