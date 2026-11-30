use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use clap::{Args as ClapArgs, Subcommand, ValueEnum};
use crab_lfs::{
    LfsLockManager, LockAuthority,
    lock::preparation::{
        self, Certificate, CertificationAction, Certify, Frame, Operator, Retire, Retirement,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio_util::sync::CancellationToken;

use crate::{
    core::{
        config::Config,
        error::{Result, check_cancelled},
        output::{OutputMode, emit_json},
        project_config::ProjectConfig,
    },
    git::{url::CrabUrl, worktree::WorktreeContext},
};

const MAX_INPUT_BYTES: u64 = 64 * 1024;

/// Direct-storage lock maintenance commands.
#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

/// The exact lock namespace inspected or changed by the command.
#[derive(Clone, Copy, Debug, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Namespace {
    Lfs,
    Native,
}

/// Explicit preparation of one direct-storage lock namespace.
#[derive(Subcommand)]
pub enum Command {
    /// Read the cutover certificate without changing lock metadata.
    Status {
        #[arg(long, value_enum)]
        namespace: Namespace,
    },
    /// Inspect one bounded frame of original records.
    Inspect {
        #[arg(long, value_enum)]
        namespace: Namespace,
        #[arg(long)]
        after: Option<String>,
    },
    /// Retire an exactly reviewed frame; preserve original bytes and IDs.
    Retire {
        #[arg(long, value_enum)]
        namespace: Namespace,
        #[arg(long, value_name = "PATH")]
        input: PathBuf,
        #[arg(long)]
        reason: String,
        #[arg(long, required = true)]
        writers_drained: bool,
    },
    /// Advance or explicitly restart the complete inventory certificate.
    Certify {
        #[arg(long, value_enum)]
        namespace: Namespace,
        #[arg(long, value_name = "PATH")]
        input: PathBuf,
        #[arg(long)]
        reason: String,
        #[arg(long, required = true)]
        writers_drained: bool,
    },
}
impl Command {
    fn namespace(&self) -> Namespace {
        match self {
            Self::Status { namespace }
            | Self::Inspect { namespace, .. }
            | Self::Retire { namespace, .. }
            | Self::Certify { namespace, .. } => *namespace,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetirementInput {
    source: [u8; 32],
    after: Option<String>,
    expected_frame: [u8; 32],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CertificationInput {
    source: [u8; 32],
    expected_revision: u64,
    action: CertificationAction,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Report {
    Status {
        namespace: Namespace,
        source: [u8; 32],
        certificate: Option<Certificate>,
    },
    Inspect {
        namespace: Namespace,
        frame: Frame,
    },
    Retire {
        namespace: Namespace,
        retirement: Retirement,
    },
    Certify {
        namespace: Namespace,
        certificate: Certificate,
    },
}

fn input<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(preparation::Error::Invalid("reviewed lock input exceeds 64 KiB").into());
    }
    serde_json::from_slice(&bytes).map_err(|source| preparation::Error::Json(source).into())
}
fn operator(reason: String) -> Result<Operator> {
    let identity = crate::cmd::lfs::store_setup::git_user_identity()?;
    Ok(Operator {
        authority: LockAuthority::DirectStorageAdvisory { identity },
        reason,
    })
}

/// Execute reviewed lock preparation for the current direct-storage repository.
///
/// Errors preserve preparation, lease, configuration and storage causes.
pub async fn run(args: Args, mode: OutputMode, cancel: &CancellationToken) -> Result<()> {
    check_cancelled(cancel)?;
    let cwd = std::env::current_dir()?;
    let root = WorktreeContext::resolve_from_path(&cwd)?.current_worktree_root;
    let config = Config::resolve_for_repo(&root)?;
    let remote = CrabUrl::parse(&ProjectConfig::remote_url(&root)?)?;
    // This shared constructor rejects installed managed authorities before
    // direct credentials are selected; never reinterpret them as bucket names.
    let store = crate::auth::build_repository_url_store(
        &config,
        &remote,
        "doctor.lock-preparation",
        cancel,
    )
    .await?
    .into_storage();
    let namespace = args.command.namespace();
    let manager = match namespace {
        Namespace::Lfs => LfsLockManager::lfs(store, &remote.repo_path),
        Namespace::Native => LfsLockManager::native(store, &remote.repo_path),
    };
    let report = match args.command {
        Command::Status { .. } => Report::Status {
            namespace,
            source: manager.preparation_source()?,
            certificate: manager.preparation_status().await?,
        },
        Command::Inspect { after, .. } => Report::Inspect {
            namespace,
            frame: manager.inspect_preparation(after.as_deref()).await?,
        },
        Command::Retire {
            input: path,
            reason,
            writers_drained,
            ..
        } => {
            let reviewed: RetirementInput = input(&path)?;
            let request = Retire {
                source: reviewed.source,
                after: reviewed.after,
                expected_frame: reviewed.expected_frame,
                operator: operator(reason)?,
                writers_drained,
            };
            check_cancelled(cancel)?;
            // Await the lease owner through commit and release. Cancellation of
            // the command must not drop an in-flight retirement/cleanup future.
            let locks = &manager;
            let retirement = crate::lfs::locking::mutate(locks, || async move {
                Ok(locks.retire_preparation(request).await?)
            })
            .await?;
            Report::Retire {
                namespace,
                retirement,
            }
        }
        Command::Certify {
            input: path,
            reason,
            writers_drained,
            ..
        } => {
            let reviewed: CertificationInput = input(&path)?;
            let request = Certify {
                source: reviewed.source,
                expected_revision: reviewed.expected_revision,
                action: reviewed.action,
                operator: operator(reason)?,
                writers_drained,
            };
            check_cancelled(cancel)?;
            let locks = &manager;
            let certificate = crate::lfs::locking::mutate(locks, || async move {
                Ok(locks.certify_preparation(request).await?)
            })
            .await?;
            Report::Certify {
                namespace,
                certificate,
            }
        }
    };
    match mode {
        OutputMode::Json | OutputMode::Jsonl => emit_json("doctor.lock-preparation", "1.0", report),
        OutputMode::Text => {
            let text = serde_json::to_string_pretty(&report).map_err(preparation::Error::Json)?;
            println!("{text}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::CrabError;

    #[test]
    fn reviewed_inputs_cannot_claim_operator_authority_or_exceed_the_bounded_read() {
        let path = tempfile::NamedTempFile::new().unwrap();
        let valid =
            serde_json::json!({"source":vec![1_u8;32],"expected_revision":0,"action":"advance"});
        std::fs::write(path.path(), serde_json::to_vec(&valid).unwrap()).unwrap();
        assert!(input::<CertificationInput>(path.path()).is_ok());
        let mut claimed = valid;
        claimed["operator"] = serde_json::json!({"authority":{"kind":"account","account":uuid::Uuid::now_v7()},"reason":"Claim another authority"});
        std::fs::write(path.path(), serde_json::to_vec(&claimed).unwrap()).unwrap();
        assert!(matches!(
            input::<CertificationInput>(path.path()),
            Err(CrabError::LfsLockMetadata(
                crab_lfs::LfsLockError::Preparation(_)
            ))
        ));
        std::fs::write(path.path(), vec![b' '; MAX_INPUT_BYTES as usize + 1]).unwrap();
        assert!(input::<CertificationInput>(path.path()).is_err());
    }
}
