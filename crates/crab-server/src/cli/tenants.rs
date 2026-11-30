use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crab_server::{Config, Result};
use uuid::Uuid;

use super::{management_body, management_request};

mod credentials;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Inspect or administer explicit personal credential approvals; no enforcement switch.
    PersonalCredentials {
        #[command(subcommand)]
        command: credentials::Command,
    },
    /// Explicitly prepare, disable or re-enable a tenant at its expected revision.
    SetAvailability {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Save a versioned provider draft; this does not enable sign-in.
    SetConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read a provider draft as a current tenant administrator.
    Connection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Start browser OIDC qualification for this draft; sign-in remains disabled.
    TestConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read redacted qualification status as a current tenant administrator.
    ConnectionStatus {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Read one redacted earned test receipt as a current tenant administrator.
    ConnectionTest {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        test: Uuid,
    },
    /// Read the explicit SSO policy as a current tenant administrator.
    SsoPolicy {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Set the SSO assurance policy with exact policy and administrator revisions.
    SetSsoPolicy {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read redacted approved SSO connection lifecycle; this is not platform login.
    SsoConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Approve an earned OIDC receipt for tenant SSO after provider revalidation.
    ApproveSsoConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Disable tenant SSO at exact connection and administrator revisions.
    DisableSsoConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read one bounded, redacted page of verified tenant identity-source events.
    SsoSourceAudit {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
    /// Permanently bind an existing organization to a tenant as an owner and administrator.
    BindOrganization {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        organization: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Read an organization's immutable tenant binding as a tenant administrator.
    Organization {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        organization: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Explicitly create a tenant with its first qualified administrator.
    Bootstrap {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read tenant state as a current tenant administrator.
    Status {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Read the current revision and incarnation of a tenant account.
    Account {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        account: Uuid,
    },
    /// Change a registered account's tenant eligibility at its expected version.
    SetAccount {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read one bounded page of committed tenant security events.
    Audit {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<()> {
    let body = match command {
        Command::PersonalCredentials { command } => credentials::run(config, command).await?,
        Command::SetAvailability { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}/availability");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::SetConnection {
            tenant,
            connection,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/connections/{connection}");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::Connection {
            tenant,
            connection,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/connections/{connection}?actor={actor}"),
            )
            .await?
        }
        Command::TestConnection {
            tenant,
            connection,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/connections/{connection}/test");
            write(config, reqwest::Method::POST, &path, &input_file).await?
        }
        Command::ConnectionStatus {
            tenant,
            connection,
            actor,
        } => management_body(
            config,
            &format!(
                "/internal/tenants/{tenant}/connections/{connection}/qualification?actor={actor}"
            ),
        )
        .await?,
        Command::ConnectionTest {
            tenant,
            connection,
            actor,
            test,
        } => {
            management_body(
                config,
                &format!(
                    "/internal/tenants/{tenant}/connections/{connection}/tests/{test}?actor={actor}"
                ),
            )
            .await?
        }
        Command::SsoPolicy { tenant, actor } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/sso-policy?actor={actor}"),
            )
            .await?
        }
        Command::SetSsoPolicy { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}/sso-policy");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::SsoConnection {
            tenant,
            connection,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/connections/{connection}/sso?actor={actor}"),
            )
            .await?
        }
        Command::ApproveSsoConnection {
            tenant,
            connection,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/connections/{connection}/approve-sso");
            write(config, reqwest::Method::POST, &path, &input_file).await?
        }
        Command::DisableSsoConnection {
            tenant,
            connection,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/connections/{connection}/disable-sso");
            write(config, reqwest::Method::POST, &path, &input_file).await?
        }
        Command::SsoSourceAudit {
            tenant,
            actor,
            after,
        } => {
            let mut path = format!("/internal/tenants/{tenant}/sso-source-audit?actor={actor}");
            if let Some(after) = after {
                path.push_str(&format!("&after={after}"));
            }
            management_body(config, &path).await?
        }
        Command::BindOrganization {
            tenant,
            organization,
            actor,
        } => management_request(
            config,
            reqwest::Method::POST,
            &format!("/internal/tenants/{tenant}/organizations/{organization}"),
            Some(&serde_json::json!({"actor": actor})),
        )
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec(),
        Command::Organization {
            tenant,
            organization,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/organizations/{organization}?actor={actor}"),
            )
            .await?
        }
        Command::Bootstrap { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}");
            write(config, reqwest::Method::POST, &path, &input_file).await?
        }
        Command::Status { tenant, actor } => {
            management_body(config, &format!("/internal/tenants/{tenant}?actor={actor}")).await?
        }
        Command::Account {
            tenant,
            actor,
            account,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/accounts/{account}?actor={actor}"),
            )
            .await?
        }
        Command::SetAccount {
            tenant,
            account,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/accounts/{account}");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::Audit {
            tenant,
            actor,
            after,
        } => {
            let mut path = format!("/internal/tenants/{tenant}/audit?actor={actor}");
            if let Some(after) = after {
                path.push_str(&format!("&after={after}"));
            }
            management_body(config, &path).await?
        }
    };
    let mut output = std::io::stdout().lock();
    output.write_all(&body)?;
    output.write_all(b"\n")?;
    Ok(())
}

async fn write(
    config: &Config,
    method: reqwest::Method,
    path: &str,
    input_file: &Path,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(input_file)?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Err(crab_server::Error::Config("Tenant input exceeds 16 KiB"));
    }
    let input: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(management_request(config, method, path, Some(&input))
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec())
}

#[cfg(test)]
#[test]
fn tenant_connection_qualification_commands_require_explicit_scope() {
    use clap::Parser;

    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let test = Uuid::now_v7();
    for (command, arguments) in [
        (
            "test-connection",
            vec!["--input-file".into(), "test.json".into()],
        ),
        (
            "connection-status",
            vec!["--actor".into(), actor.to_string()],
        ),
        (
            "connection-test",
            vec![
                "--actor".into(),
                actor.to_string(),
                "--test".into(),
                test.to_string(),
            ],
        ),
    ] {
        let mut input = vec![
            "crab-server".into(),
            "--config".into(),
            "server.toml".into(),
            "tenants".into(),
            command.into(),
            "--tenant".into(),
            tenant.to_string(),
            "--connection".into(),
            connection.to_string(),
        ];
        assert!(super::Arguments::try_parse_from(&input).is_err());
        input.extend(arguments);
        let parsed = super::Arguments::try_parse_from(input).unwrap();
        let Some(super::Command::Tenants { command }) = parsed.command else {
            panic!("tenant command was not selected");
        };
        match command {
            Command::TestConnection {
                tenant: actual_tenant,
                connection: actual_connection,
                input_file,
            } => assert_eq!(
                (actual_tenant, actual_connection, input_file),
                (tenant, connection, PathBuf::from("test.json"))
            ),
            Command::ConnectionStatus {
                tenant: actual_tenant,
                connection: actual_connection,
                actor: actual_actor,
            } => assert_eq!(
                (actual_tenant, actual_connection, actual_actor),
                (tenant, connection, actor)
            ),
            Command::ConnectionTest {
                tenant: actual_tenant,
                connection: actual_connection,
                actor: actual_actor,
                test: actual_test,
            } => assert_eq!(
                (actual_tenant, actual_connection, actual_actor, actual_test),
                (tenant, connection, actor, test)
            ),
            _ => panic!("unexpected tenant command"),
        }
    }
    assert_eq!(
        super::Arguments::try_parse_from([
            "crab-server",
            "--config",
            "server.toml",
            "tenants",
            "activate-connection",
        ])
        .err()
        .unwrap()
        .kind(),
        clap::error::ErrorKind::InvalidSubcommand
    );
}

#[cfg(test)]
#[test]
fn tenant_sso_commands_require_explicit_authority_and_scope() {
    use clap::Parser;

    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let actor = Uuid::now_v7();
    for (command, scoped, read) in [
        ("sso-policy", false, true),
        ("set-sso-policy", false, false),
        ("sso-connection", true, true),
        ("approve-sso-connection", true, false),
        ("disable-sso-connection", true, false),
        ("sso-source-audit", false, true),
    ] {
        let mut args = vec![
            "crab-server".to_owned(),
            "--config".into(),
            "server.toml".into(),
            "tenants".into(),
            command.into(),
            "--tenant".into(),
            tenant.to_string(),
        ];
        if scoped {
            args.extend(["--connection".into(), connection.to_string()]);
        }
        assert!(
            super::Arguments::try_parse_from(&args).is_err(),
            "{command}"
        );
        args.extend(if read {
            ["--actor".into(), actor.to_string()]
        } else {
            ["--input-file".into(), "sso.json".into()]
        });
        if command == "sso-source-audit" {
            args.extend(["--after".into(), "7".into()]);
        }
        let parsed = super::Arguments::try_parse_from(args).unwrap();
        let Some(super::Command::Tenants { command: parsed }) = parsed.command else {
            panic!("tenant command was not selected");
        };
        match parsed {
            Command::SsoPolicy {
                tenant: actual,
                actor: operator,
            } => {
                assert_eq!((actual, operator), (tenant, actor));
            }
            Command::SetSsoPolicy {
                tenant: actual,
                input_file,
            } => {
                assert_eq!((actual, input_file), (tenant, PathBuf::from("sso.json")));
            }
            Command::SsoConnection {
                tenant: actual,
                connection: id,
                actor: operator,
            } => {
                assert_eq!((actual, id, operator), (tenant, connection, actor));
            }
            Command::ApproveSsoConnection {
                tenant: actual,
                connection: id,
                input_file,
            }
            | Command::DisableSsoConnection {
                tenant: actual,
                connection: id,
                input_file,
            } => {
                assert_eq!(
                    (actual, id, input_file),
                    (tenant, connection, PathBuf::from("sso.json"))
                );
            }
            Command::SsoSourceAudit {
                tenant: actual,
                actor: operator,
                after,
            } => {
                assert_eq!((actual, operator, after), (tenant, actor, Some(7)));
            }
            _ => panic!("unexpected tenant command"),
        }
    }
}
