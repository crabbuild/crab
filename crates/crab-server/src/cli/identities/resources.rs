use super::{management_body, write};
use clap::Subcommand;
use crab_server::{Config, Result};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum LockNamespace {
    Lfs,
    Native,
}

impl LockNamespace {
    fn path(self) -> &'static str {
        match self {
            Self::Lfs => "lfs",
            Self::Native => "native",
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Read the catalog audit actor preparation certificate.
    CatalogAuditPreparation,
    /// Inspect one bounded retained catalog audit frame.
    InspectCatalogAudit {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Bind reviewed retained audit actors without rewriting their events.
    PrepareCatalogAudit {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Verify or restart the drained catalog audit inventory.
    CertifyCatalogAudit {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read a repository's retained publication reservation certificate.
    PublicationPreparation {
        #[arg(long)]
        repository: Uuid,
    },
    /// Inspect bounded retained publication outcomes without repairing them.
    InspectPublications {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Certify or restart a drained repository publication inventory.
    CertifyPublications {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },

    Inventory {
        #[arg(long)]
        input_file: PathBuf,
    },
    Certificate,
    Certify {
        #[arg(long)]
        input_file: PathBuf,
    },
    ActorPreparation {
        #[arg(long)]
        repository: Uuid,
    },
    InspectActors {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    PrepareActors {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    CertifyActors {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    WatchPreparation {
        #[arg(long)]
        repository: Uuid,
    },
    InspectWatches {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    PrepareWatches {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    EmailConsentPreparation,
    InspectEmailConsent {
        #[arg(long)]
        input_file: PathBuf,
    },
    PrepareEmailConsent {
        #[arg(long)]
        input_file: PathBuf,
    },
    DiscussionIndex {
        #[arg(long)]
        repository: Uuid,
    },
    RebuildDiscussionIndex {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    LockPreparation {
        #[arg(long)]
        repository: Uuid,
        #[arg(long, value_enum)]
        namespace: LockNamespace,
    },
    InspectLocks {
        #[arg(long)]
        repository: Uuid,
        #[arg(long, value_enum)]
        namespace: LockNamespace,
        #[arg(long)]
        input_file: PathBuf,
    },
    RetireLocks {
        #[arg(long)]
        repository: Uuid,
        #[arg(long, value_enum)]
        namespace: LockNamespace,
        #[arg(long)]
        input_file: PathBuf,
    },
    CertifyLocks {
        #[arg(long)]
        repository: Uuid,
        #[arg(long, value_enum)]
        namespace: LockNamespace,
        #[arg(long)]
        input_file: PathBuf,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<Vec<u8>> {
    let input_limit = 1024 * 1024;
    Ok(match command {
        Command::CatalogAuditPreparation => {
            management_body(config, "/internal/identities/catalog-audit").await?
        }
        Command::InspectCatalogAudit { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/catalog-audit",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareCatalogAudit { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/identities/catalog-audit",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::CertifyCatalogAudit { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/catalog-audit/certificate",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PublicationPreparation { repository } => {
            management_body(
                config,
                &format!("/internal/identities/repositories/{repository}/publication-previews"),
            )
            .await?
        }
        Command::InspectPublications {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!("/internal/identities/repositories/{repository}/publication-previews"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::CertifyPublications {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::PUT,
                &format!("/internal/identities/repositories/{repository}/publication-previews"),
                &input_file,
                input_limit,
            )
            .await?
        }

        Command::Inventory { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/resources",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::Certificate => {
            management_body(config, "/internal/identities/resources/certificate").await?
        }
        Command::Certify { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/identities/resources/certificate",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::ActorPreparation { repository } => {
            management_body(
                config,
                &format!("/internal/identities/repositories/{repository}/actors"),
            )
            .await?
        }
        Command::InspectActors {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!("/internal/identities/repositories/{repository}/actors"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareActors {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::PUT,
                &format!("/internal/identities/repositories/{repository}/actors"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::CertifyActors {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!("/internal/identities/repositories/{repository}/actors/certificate"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::WatchPreparation { repository } => {
            management_body(
                config,
                &format!("/internal/identities/repositories/{repository}/watches"),
            )
            .await?
        }
        Command::InspectWatches {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!("/internal/identities/repositories/{repository}/watches"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareWatches {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::PUT,
                &format!("/internal/identities/repositories/{repository}/watches"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::EmailConsentPreparation => {
            management_body(config, "/internal/identities/email-consent").await?
        }
        Command::InspectEmailConsent { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/email-consent",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareEmailConsent { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/identities/email-consent",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::DiscussionIndex { repository } => {
            management_body(
                config,
                &format!("/internal/identities/repositories/{repository}/discussion-index"),
            )
            .await?
        }
        Command::RebuildDiscussionIndex {
            repository,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!("/internal/identities/repositories/{repository}/discussion-index"),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::LockPreparation {
            repository,
            namespace,
        } => {
            management_body(
                config,
                &format!(
                    "/internal/identities/repositories/{repository}/locks/{}",
                    namespace.path()
                ),
            )
            .await?
        }
        Command::InspectLocks {
            repository,
            namespace,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!(
                    "/internal/identities/repositories/{repository}/locks/{}",
                    namespace.path()
                ),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::RetireLocks {
            repository,
            namespace,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::PUT,
                &format!(
                    "/internal/identities/repositories/{repository}/locks/{}",
                    namespace.path()
                ),
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::CertifyLocks {
            repository,
            namespace,
            input_file,
        } => {
            write(
                config,
                reqwest::Method::POST,
                &format!(
                    "/internal/identities/repositories/{repository}/locks/{}/certificate",
                    namespace.path()
                ),
                &input_file,
                input_limit,
            )
            .await?
        }
    })
}
