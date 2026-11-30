use super::{management_body, write};
use clap::Subcommand;
use crab_server::{Config, Result};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Subcommand)]
pub(in crate::cli) enum Command {
    /// Read the explicit policy as a current Tenant administrator.
    Policy {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Save policy using supplied policy and current administrator revisions.
    SetPolicy {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Inspect one bounded account page; returned facts do not authorize use.
    List {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        after: Option<Uuid>,
    },
    /// Recover one account's immutable request result as a current administrator.
    Result {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        request: Uuid,
    },
    /// Revoke with exact authorization and current administrator revision pins.
    Revoke {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        authorization: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<Vec<u8>> {
    match command {
        Command::Policy { tenant, actor } => {
            let path =
                format!("/internal/tenants/{tenant}/personal-credential-policy?actor={actor}");
            management_body(config, &path).await
        }
        Command::SetPolicy { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}/personal-credential-policy");
            write(config, reqwest::Method::PUT, &path, &input_file).await
        }
        Command::List {
            tenant,
            actor,
            account,
            after,
        } => {
            let mut path = format!(
                "/internal/tenants/{tenant}/accounts/{account}/credential-authorizations?actor={actor}"
            );
            if let Some(after) = after {
                path.push_str(&format!("&after={after}"));
            }
            management_body(config, &path).await
        }
        Command::Result {
            tenant,
            actor,
            account,
            request,
        } => {
            let path = format!(
                "/internal/tenants/{tenant}/accounts/{account}/credential-authorizations/requests/{request}?actor={actor}"
            );
            management_body(config, &path).await
        }
        Command::Revoke {
            tenant,
            authorization,
            input_file,
        } => {
            let path = format!(
                "/internal/tenants/{tenant}/credential-authorizations/{authorization}/revoke"
            );
            write(config, reqwest::Method::POST, &path, &input_file).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn personal_administration_requires_explicit_scope_and_input() {
        let tenant = Uuid::now_v7();
        let actor = Uuid::now_v7();
        let account = Uuid::now_v7();
        let request = Uuid::now_v7();
        for (command, extra) in [
            ("policy", vec!["--actor".into(), actor.to_string()]),
            (
                "set-policy",
                vec!["--input-file".into(), "policy.json".into()],
            ),
            (
                "list",
                vec![
                    "--actor".into(),
                    actor.to_string(),
                    "--account".into(),
                    account.to_string(),
                    "--after".into(),
                    request.to_string(),
                ],
            ),
            (
                "result",
                vec![
                    "--actor".into(),
                    actor.to_string(),
                    "--account".into(),
                    account.to_string(),
                    "--request".into(),
                    request.to_string(),
                ],
            ),
            (
                "revoke",
                vec![
                    "--authorization".into(),
                    request.to_string(),
                    "--input-file".into(),
                    "revoke.json".into(),
                ],
            ),
        ] {
            let mut args = vec![
                "crab-server".to_owned(),
                "--config".into(),
                "server.toml".into(),
                "tenants".into(),
                "personal-credentials".into(),
                command.into(),
                "--tenant".into(),
                tenant.to_string(),
            ];
            assert!(
                super::super::super::Arguments::try_parse_from(&args).is_err(),
                "{command}"
            );
            args.extend(extra);
            let parsed = super::super::super::Arguments::try_parse_from(args).unwrap();
            let Some(super::super::super::Command::Tenants {
                command: super::super::Command::PersonalCredentials { command: parsed },
            }) = parsed.command
            else {
                panic!("personal credential command was not selected")
            };
            match parsed {
                Command::Policy {
                    tenant: t,
                    actor: a,
                } => assert_eq!((t, a), (tenant, actor)),
                Command::SetPolicy {
                    tenant: t,
                    input_file,
                } => assert_eq!((t, input_file), (tenant, PathBuf::from("policy.json"))),
                Command::List {
                    tenant: t,
                    actor: a,
                    account: c,
                    after,
                } => assert_eq!((t, a, c, after), (tenant, actor, account, Some(request))),
                Command::Result {
                    tenant: t,
                    actor: a,
                    account: c,
                    request: r,
                } => assert_eq!((t, a, c, r), (tenant, actor, account, request)),
                Command::Revoke {
                    tenant: t,
                    authorization,
                    input_file,
                } => assert_eq!(
                    (t, authorization, input_file),
                    (tenant, request, PathBuf::from("revoke.json"))
                ),
            }
        }
    }
}
