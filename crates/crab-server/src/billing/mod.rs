use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx_core::{
    self as sqlx,
    from_row::FromRow,
    migrate::{Migration, MigrationType, Migrator},
    row::Row,
    sql_str::SqlStr,
};
use sqlx_postgres::{PgPool, PgPoolOptions, PgRow};
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;

pub(crate) mod activation;
mod adjustments;
mod asset_projection;
mod assets;
mod close;
mod collection;
mod credit_notes;
mod current_usage;
pub(crate) mod delivery;
pub(crate) mod delivery_coverage;
pub(crate) mod delivery_waiver;
mod egress;
pub(crate) mod history;
pub(crate) mod history_retirement;
pub(crate) mod http;
mod import_capture;
mod inception;
mod invoicing;
mod lfs;
mod lifecycle;
mod observability;
mod payload_projection;
mod payloads;
mod publication;
mod rating;
mod restoration_capture;
mod retirement_capture;
pub(crate) mod root_transitions;
pub(crate) mod storage;
pub(crate) mod storage_coverage;
mod stripe;
#[cfg(test)]
mod tests;
mod transfer_capture;

pub(crate) use current_usage::BillingCurrentUsage;
use rating::{Charges, GIB, Period};
use stripe::{Id, Session, Stripe, valid_id};

const RECOVERY_SECONDS: i64 = 23 * 60 * 60;

/// Credentials and public Stripe return origin for the managed billing pilot.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingConfig {
    pub database_url_file: PathBuf,
    pub stripe_key_file: PathBuf,
    pub stripe_webhook_secret_file: PathBuf,
    pub stripe_account: String,
    pub public_url: Url,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("invalid billing configuration: {0}")]
    Config(&'static str),
    #[error("could not read billing secret file")]
    Secret(#[source] std::io::Error),
    #[error("billing storage unavailable")]
    Database(#[from] sqlx::error::Error),
    #[error("could not initialize billing storage")]
    Schema(#[from] sqlx::migrate::MigrateError),
    #[error("could not read native billing evidence")]
    NativeEvidence(#[from] crate::cells::Error),
    #[error("could not verify the catalog placement for billing evidence")]
    AssetCatalog(#[source] crate::catalog::CatalogError),
    #[error("could not verify a retained asset at its origin")]
    AssetStorage(#[source] crab_storage::StorageError),
    #[error("could not read the provider's Git publication evidence")]
    PublicationStorage(#[source] crab_storage::StorageError),
    #[error("could not inspect retained repository payloads")]
    PayloadRead(#[from] crab_read::ReadError),
    #[error("could not process a native Git publication record")]
    PublicationRecord(#[source] crab_metadata::error::MetadataError),
    #[error("could not reconcile a retained Git ref frontier")]
    PublicationFrontier(#[source] crab_write::WriteError),
    #[error("could not issue a managed root command")]
    RootMutation(#[source] Box<crate::app::Error>),
    #[error("another Git or checkpoint publication has the repository reserved")]
    RootPublicationBusy,
    #[error("could not bind managed history retirement to its publisher")]
    HistoryConfiguration(#[source] Box<crate::Error>),
    #[error("could not publish managed history retirement")]
    HistoryWrite(#[source] crab_write::WriteError),
    #[error("could not hold exclusive admission for retired history capture cleanup")]
    HistoryCleanupLease(#[source] crab_coordination::CoordinationError),
    #[error("could not encode or decode the durable history sweep")]
    HistorySweepPlan(#[source] serde_json::Error),
    #[error("could not reclaim retired repository objects")]
    HistorySweep(#[from] crab_remote::repository_gc::Error),
    #[error("could not encode or decode native asset evidence")]
    AssetReceiptEncoding(#[source] serde_json::Error),
    #[error("could not encode or decode catalog lifecycle cursor")]
    LifecycleEncoding(#[source] serde_json::Error),
    #[error("Stripe HTTP request failed")]
    StripeHttp(#[source] reqwest::Error),
    #[error("Stripe responded with HTTP {0}")]
    StripeStatus(u16),
    #[cfg(test)]
    #[error("test discarded a successful Stripe reply")]
    LostStripeReply,
    #[error("Stripe response was invalid")]
    StripeResponse(#[source] serde_json::Error),
    #[error("Stripe response did not match the expected billing operation")]
    StripeMismatch,
    #[error("Stripe webhook signature is invalid")]
    InvalidSignature,
    #[error("billing period or usage is invalid")]
    InvalidPeriod,
    #[error("billing operation requires reconciliation")]
    Reconcile,
    #[error("retained-storage audit manifest could not be decoded or encoded")]
    StorageManifest(#[source] serde_json::Error),
    #[error("billing activation evidence could not be encoded")]
    ActivationEncoding(#[source] serde_json::Error),
    #[error("could not establish billing activation authority")]
    ActivationAuthority(#[source] Box<crate::app::Error>),
    #[error("could not resolve managed repository inception placement")]
    InceptionPlacement(#[source] Box<crate::Error>),
    #[error("billing state does not allow this action")]
    Conflict,
    #[error("the organization is in its billing export period")]
    ReadOnly,
    #[error("the organization's billing export period has ended")]
    ExportExpired,
}

impl Error {
    fn http(source: reqwest::Error) -> Self {
        Self::StripeHttp(source.without_url())
    }
}

pub(crate) struct Billing {
    pool: PgPool,
    stripe: Stripe,
    public_url: Url,
}

struct Account {
    authorizing_actor: Uuid,
    setup_attempt: Uuid,
    created_at: i64,
    plan_revision: i32,
    stripe_customer: Option<String>,
    checkout_session: Option<String>,
    payment_ready: bool,
    activated_at: Option<i64>,
    cancellation_at: Option<i64>,
    export_ends_at: Option<i64>,
}

struct UsageRow {
    period_start: i64,
    period_end: i64,
    active_start: i64,
    active_end: i64,
    stored_byte_seconds: String,
    downloaded_bytes: i64,
    measured_through: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub(crate) enum BillingStatus {
    Disabled,
    Available,
    SetupPending,
    MeteringPending,
    Active,
    Export,
    Canceled,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingOverview {
    status: BillingStatus,
    pub plan: Option<BillingPlan>,
    pub usage: Option<BillingUsage>,
    pub invoices: Vec<BillingInvoice>,
    pub can_manage_payment: bool,
    pub can_set_up: bool,
    pub collection_paused: bool,
    pub pending_period: Option<history::BillingPendingPeriod>,
    pub cancellation_at: Option<i64>,
    pub export_ends_at: Option<i64>,
    pub accepted_plan_revision: Option<i32>,
    pub activated_at: Option<i64>,
    pub current_usage: Option<BillingCurrentUsage>,
    pub export_download_gib: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingPlan {
    pub team_cents: i64,
    pub storage_cents_per_gib_month: i64,
    pub download_cents_per_gib: i64,
    pub included_storage_gib_months: i64,
    pub included_download_gib: i64,
    pub export_days: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingUsage {
    pub period_start: i64,
    pub period_end: i64,
    pub measured_through: i64,
    pub storage_gib_months: String,
    pub download_gib: String,
    pub estimate_cents: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingInvoice {
    pub period_start: i64,
    pub period_end: i64,
    pub status: String,
    pub total_cents: i64,
    pub credited_cents: i64,
    pub standalone_refund_cents: i64,
    pub dispute_status: Option<String>,
    pub disputed_cents: Option<i64>,
    pub next_payment_at: Option<i64>,
    pub payment_issue: Option<String>,
}

impl BillingOverview {
    pub fn disabled() -> Self {
        Self {
            status: BillingStatus::Disabled,
            plan: None,
            usage: None,
            invoices: Vec::new(),
            can_manage_payment: false,
            can_set_up: false,
            collection_paused: false,
            pending_period: None,
            cancellation_at: None,
            export_ends_at: None,
            accepted_plan_revision: None,
            activated_at: None,
            current_usage: None,
            export_download_gib: None,
        }
    }
}

impl Billing {
    pub(crate) async fn open(config: &BillingConfig) -> Result<Self, Error> {
        crate::config::validate_identity_url(&config.public_url, true)
            .map_err(|_| Error::Config("invalid billing public URL"))?;
        if config.public_url.path() != "/"
            || config.public_url.query().is_some()
            || config.public_url.fragment().is_some()
        {
            return Err(Error::Config("billing public URL must be an origin"));
        }
        let database_url = secret(&config.database_url_file).await?;
        let stripe = Stripe::new(
            secret(&config.stripe_key_file).await?,
            secret(&config.stripe_webhook_secret_file).await?,
            config.stripe_account.clone(),
        )?;
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(3))
            .connect(&database_url)
            .await?;
        Migrator {
            migrations: vec![
                Migration::new(
                    202612110001,
                    "billing".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110001_billing.sql")),
                    false,
                ),
                Migration::new(
                    202612110002,
                    "native storage observations".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110002_native_storage.sql")),
                    false,
                ),
                Migration::new(
                    202612110003,
                    "billing usage integrity".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110003_usage_integrity.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110004,
                    "monthly native storage observations".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110004_storage_history.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110005,
                    "certified billing period sources".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110005_period_sources.sql")),
                    false,
                ),
                Migration::new(
                    202612110006,
                    "native Git billing receipts".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110006_git_publications.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110007,
                    "Stripe invoice payment status".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110007_invoice_payment_status.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110008,
                    "retained object reference intervals".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110008_retained_objects.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110009,
                    "native asset retention receipts".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110009_asset_retention.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110010,
                    "Stripe credit note evidence".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110010_credit_notes.sql")),
                    false,
                ),
                Migration::new(
                    202612110011,
                    "native Git activation observations".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110011_git_activations.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110012,
                    "native Git activation frontiers".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110012_git_frontiers.sql")),
                    false,
                ),
                Migration::new(
                    202612110013,
                    "Stripe refund and dispute evidence".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110013_adjustments.sql")),
                    false,
                ),
                Migration::new(
                    202612110014,
                    "managed export access and waived delivery".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110014_exports.sql")),
                    false,
                ),
                Migration::new(
                    202612110015,
                    "native asset retention baselines".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110015_asset_baselines.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110016,
                    "retained Git Xet and LFS baselines".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110016_payload_baselines.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110017,
                    "asset retained reference intervals".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110017_asset_intervals.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110018,
                    "catalog repository lifecycle for storage evidence".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110018_repository_lifecycle.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110019,
                    "native Git position for retained payload baselines".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110019_payload_source_anchor.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110020,
                    "Git publication payload intervals".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110020_payload_intervals.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110021,
                    "provider evidence for Git root transitions".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110021_root_transitions.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110022,
                    "ordered Git and checkpoint payload replay".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110022_payload_root_replay.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110023,
                    "superseded managed root decisions".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110023_root_decisions.sql")),
                    false,
                ),
                Migration::new(
                    202612110024,
                    "managed Git history retirement".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110024_history_retirement.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110025,
                    "audited delivery period coverage".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110025_delivery_coverage.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110026,
                    "audited retained-storage coverage".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110026_storage_coverage.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110027,
                    "managed billing activation".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110027_billing_activation.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110028,
                    "empty managed repository inception".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110028_repository_inception.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110029,
                    "prepublication repository restoration".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110029_restoration_capture.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110030,
                    "verified managed repository retirement".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110030_repository_retirement.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110031,
                    "managed import publication cutover".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110031_import_cutover.sql")),
                    false,
                ),
                Migration::new(
                    202612110032,
                    "managed repository payer transfer".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110032_payer_transfer.sql")),
                    false,
                ),
                Migration::new(
                    202612110033,
                    "durable source clock observation bounds".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110033_source_clock_bounds.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110034,
                    "managed history capture cleanup".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110034_history_capture_cleanup.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110035,
                    "restartable managed repository sweeps".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110035_history_sweeps.sql")),
                    false,
                ),
                Migration::new(
                    202612110036,
                    "managed LFS upload protection".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110036_lfs_upload_protection.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110037,
                    "bounded unlinked LFS upload expiry".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110037_lfs_upload_expiry.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110038,
                    "applied payload clock view".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110038_payload_clock_view.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110039,
                    "durable Stripe invoice operations".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110039_invoice_operations.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110040,
                    "billing monitoring ages".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110040_billing_monitoring.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110041,
                    "recovered Stripe invoice items".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110041_invoice_line_recovery.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110042,
                    "reviewed delivery tail waivers".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!(
                        "migrations/202612110042_delivery_waivers.sql"
                    )),
                    false,
                ),
                Migration::new(
                    202612110043,
                    "shared organization egress budgets".into(),
                    MigrationType::Simple,
                    SqlStr::from_static(include_str!("migrations/202612110043_egress.sql")),
                    false,
                ),
            ]
            .into(),
            ..Migrator::DEFAULT
        }
        .run(&pool)
        .await?;
        let existing: Option<String> =
            sqlx::query_scalar::query_scalar("SELECT stripe_account FROM crab_billing_merchant")
                .fetch_optional(&pool)
                .await?;
        if existing.is_none() {
            // Bind the database only after proving a newly configured Stripe
            // account. A typo must not strand initial provisioning.
            stripe.verify_account().await?;
            sqlx::query::query(
                "INSERT INTO crab_billing_merchant (stripe_account) VALUES ($1)
                 ON CONFLICT (test_mode) DO NOTHING",
            )
            .bind(&config.stripe_account)
            .execute(&pool)
            .await?;
        }
        let merchant: String =
            sqlx::query_scalar::query_scalar("SELECT stripe_account FROM crab_billing_merchant")
                .fetch_one(&pool)
                .await?;
        if merchant != config.stripe_account {
            return Err(Error::Config(
                "billing database belongs to another Stripe account",
            ));
        }
        Ok(Self {
            pool,
            stripe,
            public_url: config.public_url.clone(),
        })
    }

    async fn account(&self, organization: Uuid) -> Result<Option<Account>, Error> {
        sqlx::query_as::query_as(
            "SELECT authorizing_actor, setup_attempt, created_at, plan_revision, stripe_customer, checkout_session,
                payment_ready, activated_at, cancellation_at, export_ends_at FROM crab_billing_accounts
                WHERE organization = $1",
        )
        .bind(organization)
        .fetch_optional(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Authorize repository changes and return whether to record managed usage.
    pub(crate) async fn require_writable(&self, organization: Uuid) -> Result<bool, Error> {
        self.require_repository_access(organization, true).await
    }

    /// Enforce managed access after ordinary repository authorization.
    pub(crate) async fn require_repository_access(
        &self,
        organization: Uuid,
        write: bool,
    ) -> Result<bool, Error> {
        let access: Option<(bool, bool)> = sqlx::query_as::query_as(
            "SELECT COALESCE(cancellation_at <= EXTRACT(epoch FROM statement_timestamp()), false),
                    COALESCE(export_ends_at <= EXTRACT(epoch FROM statement_timestamp()), false)
             FROM crab_billing_accounts WHERE organization = $1",
        )
        .bind(organization)
        .fetch_optional(&self.pool)
        .await?;
        match access {
            Some((_, true)) => Err(Error::ExportExpired),
            Some((true, false)) if write => Err(Error::ReadOnly),
            Some(_) => Ok(true),
            None => Ok(false),
        }
    }

    pub(crate) async fn expired_organizations(
        &self,
        organizations: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>, Error> {
        if organizations.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        Ok(sqlx::query_scalar::query_scalar(
            "SELECT organization FROM crab_billing_accounts
             WHERE organization = ANY($1) AND export_ends_at <= EXTRACT(epoch FROM statement_timestamp())",
        )
        .bind(organizations)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect())
    }

    async fn schedule_cancellation(&self, organization: Uuid) -> Result<(i64, i64), Error> {
        sqlx::query_as::query_as(
            "WITH cutoff AS (
                SELECT EXTRACT(epoch FROM (date_trunc('month', statement_timestamp() AT TIME ZONE 'UTC')
                    + INTERVAL '1 month') AT TIME ZONE 'UTC')::bigint AS next_month
             )
             UPDATE crab_billing_accounts
             SET cancellation_at = COALESCE(cancellation_at, cutoff.next_month),
                 export_ends_at = COALESCE(export_ends_at, cutoff.next_month + $2)
             FROM cutoff
             WHERE organization = $1 AND activated_at <= EXTRACT(epoch FROM statement_timestamp())
             RETURNING cancellation_at, export_ends_at",
        )
        .bind(organization)
        .bind(rating::TEAM.export_days * 86_400)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::Conflict)
    }

    async fn overview(
        &self,
        server: &crate::server::Server,
        organization: Uuid,
    ) -> Result<BillingOverview, Error> {
        let account = self.account(organization).await?;
        let timestamp = OffsetDateTime::now_utc();
        let status = match &account {
            None => BillingStatus::Available,
            Some(account) if !account.payment_ready => BillingStatus::SetupPending,
            Some(account) if account.activated_at.is_none() => BillingStatus::MeteringPending,
            Some(account)
                if account
                    .export_ends_at
                    .is_some_and(|end| end <= timestamp.unix_timestamp()) =>
            {
                BillingStatus::Canceled
            }
            Some(account)
                if account
                    .cancellation_at
                    .is_some_and(|end| end <= timestamp.unix_timestamp()) =>
            {
                BillingStatus::Export
            }
            Some(_) => BillingStatus::Active,
        };
        let period = Period::at(timestamp)?;
        let (current_usage, export_download_gib) = self
            .current_usage(
                server,
                organization,
                period,
                timestamp.unix_timestamp(),
                account.as_ref(),
            )
            .await?;
        let usage = sqlx::query_as::query_as::<_, UsageRow>(
            "SELECT period_start, period_end, active_start, active_end,
                stored_byte_seconds::text AS stored_byte_seconds,
                downloaded_bytes, measured_through FROM crab_billing_periods
                WHERE organization = $1 AND period_start < $2 AND coverage_digest IS NOT NULL
                ORDER BY period_start DESC LIMIT 1",
        )
        .bind(organization)
        .bind(period.start)
        .fetch_optional(&self.pool)
        .await?
        .map(UsageRow::summarize)
        .transpose()?;
        let invoices = self.invoice_history(organization, None, 12).await?;
        let activated_at = account.as_ref().and_then(|account| account.activated_at);
        let collection_paused = activated_at.is_some() && self.collection_paused().await?;
        let pending_period = if activated_at.is_some_and(|start| start < period.start) {
            self.pending_period(organization, period.start).await?
        } else {
            None
        };
        Ok(BillingOverview {
            can_set_up: matches!(
                status,
                BillingStatus::Available | BillingStatus::SetupPending
            ),
            status,
            plan: Some(rating::TEAM),
            usage,
            invoices,
            can_manage_payment: account
                .as_ref()
                .is_some_and(|account| account.payment_ready),
            collection_paused,
            pending_period,
            cancellation_at: account.as_ref().and_then(|account| account.cancellation_at),
            export_ends_at: account.as_ref().and_then(|account| account.export_ends_at),
            accepted_plan_revision: account.as_ref().map(|account| account.plan_revision),
            activated_at,
            current_usage,
            export_download_gib,
        })
    }

    fn return_url(&self, organization: Uuid) -> String {
        let mut url = self.public_url.clone();
        url.set_path(&format!("/-/organizations/{organization}"));
        url.set_query(Some("tab=billing"));
        url.into()
    }

    async fn setup(&self, organization: Uuid, actor: Uuid) -> Result<String, Error> {
        sqlx::query::query(
            "INSERT INTO crab_billing_accounts (organization, authorizing_actor, setup_attempt, created_at, plan_revision)
                VALUES ($1, $2, $3, $4, 1) ON CONFLICT (organization) DO NOTHING",
        )
        .bind(organization)
        .bind(actor)
        .bind(Uuid::now_v7())
        .bind(now())
        .execute(&self.pool)
        .await?;
        let mut account = self.account(organization).await?.ok_or(Error::Conflict)?;
        if account.payment_ready || account.authorizing_actor != actor {
            return Err(Error::Conflict);
        }
        if let Some(existing) = &account.checkout_session {
            let session: Session = self
                .stripe
                .get(&format!("checkout/sessions/{existing}"))
                .await?;
            if session.id != *existing
                || session.livemode
                || session.mode != "setup"
                || account.stripe_customer.as_deref() != Some(session.customer.as_str())
            {
                return Err(Error::StripeMismatch);
            }
            match session.status.as_str() {
                "open" => return session.url.ok_or(Error::StripeMismatch),
                "expired" => {}
                _ => return Err(Error::Conflict),
            }
            // Stripe confirmed that the old session can no longer accept consent.
            // Compare the previous session so parallel retries share one new attempt.
            let attempt = Uuid::now_v7();
            let created = now();
            let changed = sqlx::query::query(
                "UPDATE crab_billing_accounts
                    SET setup_attempt = $3, created_at = $4, checkout_session = NULL
                  WHERE organization = $1 AND checkout_session = $2 AND NOT payment_ready",
            )
            .bind(organization)
            .bind(existing)
            .bind(attempt)
            .bind(created)
            .execute(&self.pool)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
            account.setup_attempt = attempt;
            account.created_at = created;
        }
        if now().saturating_sub(account.created_at) >= RECOVERY_SECONDS {
            return Err(Error::Reconcile);
        }
        let customer = if let Some(customer) = account.stripe_customer {
            customer
        } else {
            let customer: Id = self
                .stripe
                .post(
                    "customers",
                    Some(&format!("crab-customer-{organization}")),
                    &[("metadata[crab_organization]", &organization.to_string())],
                )
                .await?;
            if !valid_id(&customer.id, "cus_") {
                return Err(Error::StripeMismatch);
            }
            sqlx::query::query("UPDATE crab_billing_accounts SET stripe_customer = $2 WHERE organization = $1 AND stripe_customer IS NULL")
                .bind(organization).bind(&customer.id).execute(&self.pool).await?;
            customer.id
        };
        let return_url = self.return_url(organization);
        let session: Session = self
            .stripe
            .post(
                "checkout/sessions",
                Some(&format!("crab-checkout-{}", account.setup_attempt)),
                &[
                    ("mode", "setup"),
                    ("currency", "usd"),
                    ("allowed_payment_method_types[]", "card"),
                    ("customer", &customer),
                    ("success_url", &return_url),
                    ("cancel_url", &return_url),
                    ("metadata[crab_attempt]", &account.setup_attempt.to_string()),
                ],
            )
            .await?;
        if session.livemode
            || session.customer != customer
            || session.mode != "setup"
            || session.status != "open"
            || !valid_id(&session.id, "cs_test_")
        {
            return Err(Error::StripeMismatch);
        }
        let changed = sqlx::query::query(
            "UPDATE crab_billing_accounts SET checkout_session = $2, setup_refresh_after = NOW()
                WHERE organization = $1 AND setup_attempt = $3
                AND (checkout_session IS NULL OR checkout_session = $2)",
        )
        .bind(organization)
        .bind(&session.id)
        .bind(account.setup_attempt)
        .execute(&self.pool)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        session.url.ok_or(Error::StripeMismatch)
    }

    async fn portal(&self, organization: Uuid) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct Portal {
            url: String,
        }
        let customer = self
            .account(organization)
            .await?
            .filter(|account| account.payment_ready)
            .and_then(|account| account.stripe_customer)
            .ok_or(Error::Conflict)?;
        let response: Portal = self
            .stripe
            .post(
                "billing_portal/sessions",
                None,
                &[
                    ("customer", &customer),
                    ("return_url", &self.return_url(organization)),
                ],
            )
            .await?;
        Ok(response.url)
    }
}

impl UsageRow {
    fn summarize(self) -> Result<BillingUsage, Error> {
        let period = Period {
            start: self.period_start,
            end: self.period_end,
        };
        let stored: i128 = self
            .stored_byte_seconds
            .parse()
            .map_err(|_| Error::InvalidPeriod)?;
        let charges = rating::rate(
            period,
            self.active_start,
            self.active_end,
            stored,
            self.downloaded_bytes,
        )?;
        Ok(BillingUsage {
            period_start: period.start,
            period_end: period.end,
            measured_through: self.measured_through,
            storage_gib_months: quantity(stored, GIB * i128::from(period.end - period.start))?,
            download_gib: quantity(i128::from(self.downloaded_bytes), GIB)?,
            estimate_cents: charges.total()?,
        })
    }
}

fn quantity(value: i128, denominator: i128) -> Result<String, Error> {
    let thousandths = value.checked_mul(1000).ok_or(Error::InvalidPeriod)? / denominator;
    Ok(format!("{}.{:03}", thousandths / 1000, thousandths % 1000))
}

async fn secret(path: &PathBuf) -> Result<String, Error> {
    let value = tokio::fs::read_to_string(path)
        .await
        .map_err(Error::Secret)?;
    let value = value.trim();
    if value.is_empty() || value.len() > 4096 {
        return Err(Error::Config("empty or oversized billing secret"));
    }
    Ok(value.to_owned())
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

impl FromRow<'_, PgRow> for Account {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::error::Error> {
        Ok(Self {
            authorizing_actor: row.try_get("authorizing_actor")?,
            setup_attempt: row.try_get("setup_attempt")?,
            created_at: row.try_get("created_at")?,
            plan_revision: row.try_get("plan_revision")?,
            stripe_customer: row.try_get("stripe_customer")?,
            checkout_session: row.try_get("checkout_session")?,
            payment_ready: row.try_get("payment_ready")?,
            activated_at: row.try_get("activated_at")?,
            cancellation_at: row.try_get("cancellation_at")?,
            export_ends_at: row.try_get("export_ends_at")?,
        })
    }
}

impl FromRow<'_, PgRow> for UsageRow {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::error::Error> {
        Ok(Self {
            period_start: row.try_get("period_start")?,
            period_end: row.try_get("period_end")?,
            active_start: row.try_get("active_start")?,
            active_end: row.try_get("active_end")?,
            stored_byte_seconds: row.try_get("stored_byte_seconds")?,
            downloaded_bytes: row.try_get("downloaded_bytes")?,
            measured_through: row.try_get("measured_through")?,
        })
    }
}

impl FromRow<'_, PgRow> for BillingInvoice {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::error::Error> {
        Ok(Self {
            period_start: row.try_get("period_start")?,
            period_end: row.try_get("period_end")?,
            status: row.try_get("status")?,
            total_cents: row.try_get("total_cents")?,
            credited_cents: row.try_get("credited_cents")?,
            standalone_refund_cents: row.try_get("standalone_refund_cents")?,
            dispute_status: row.try_get("dispute_status")?,
            disputed_cents: row.try_get("disputed_cents")?,
            next_payment_at: row.try_get("next_payment_at")?,
            payment_issue: row.try_get("payment_issue")?,
        })
    }
}
