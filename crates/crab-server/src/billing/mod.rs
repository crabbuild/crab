use crate::cells::billing::checkout::{ByPayer, Change};
use crate::cells::billing::service::{self, Account};
use crate::cells::{Address, CellClient, MutationIdentity, application::Mutation};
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
pub(crate) mod capacity;
mod checkout;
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
mod migration;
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
pub(crate) mod stripe;
#[cfg(test)]
mod tests;
mod transfer_capture;
pub(crate) mod uploads;

pub(crate) use current_usage::BillingCurrentUsage;
pub(crate) use rating::Period;
use rating::{Charges, GIB};
use stripe::Stripe;

pub(crate) const RECOVERY_SECONDS: i64 = 23 * 60 * 60;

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
    #[error("invalid billing meter import")]
    MeterImport(#[source] serde_json::Error),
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
    PublicationFrontier(#[source] crab_metadata::error::MetadataError),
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
    #[error("organization storage limit exceeded")]
    StorageLimit,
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
    worker: Uuid,
    pool: PgPool,
    cells: std::sync::Arc<crate::cells::CellClient>,
    stripe: Stripe,
    public_url: Url,
}

pub(crate) fn service_deadlines(now: i64) -> Option<(i64, i64)> {
    let end = Period::at(OffsetDateTime::from_unix_timestamp(now).ok()?)
        .ok()?
        .end;
    Some((end, end.checked_add(rating::TEAM.export_days * 86_400)?))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct UsageRow {
    pub(crate) period_start: i64,
    pub(crate) period_end: i64,
    pub(crate) active_start: i64,
    pub(crate) active_end: i64,
    pub(crate) stored_byte_seconds: String,
    pub(crate) downloaded_bytes: i64,
    pub(crate) measured_through: i64,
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

#[derive(Serialize, Deserialize)]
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

async fn write<C: Mutation>(
    cells: &CellClient,
    input: C::Input,
) -> Result<crate::cells::Committed<C::Output>, Error> {
    let issued_at_ms = crate::cells::unix_now_ms()?;
    let identity = MutationIdentity {
        request_id: uuid::Uuid::now_v7(),
        issued_at_ms,
        expires_at_ms: issued_at_ms
            .checked_add(60_000)
            .ok_or(Error::InvalidPeriod)?,
    };
    Ok(cells
        .command::<C>(Address::Billing, identity, input)
        .await?)
}

impl Billing {
    async fn read<Q: crate::cells::application::Read>(
        &self,
        input: Q::Input,
    ) -> Result<Q::Output, Error> {
        Ok(self
            .cells
            .query::<Q>(Address::Billing, None, input)
            .await?
            .output)
    }

    pub(crate) async fn open(
        config: &BillingConfig,
        cells: std::sync::Arc<crate::cells::CellClient>,
    ) -> Result<Self, Error> {
        crate::config::validate_identity_url(&config.public_url, true)
            .map_err(|_| Error::Config("invalid billing public URL"))?;
        if config.public_url.path() != "/"
            || config.public_url.query().is_some()
            || config.public_url.fragment().is_some()
        {
            return Err(Error::Config("billing public URL must be an origin"));
        }
        use crate::cells::billing::payments::{BindMerchant, Startup};
        cells.initialize(Address::Billing).await?;
        let merchant = cells
            .query::<Startup>(Address::Billing, None, ())
            .await?
            .output;
        if merchant
            .as_ref()
            .is_some_and(|m| m.account != config.stripe_account)
        {
            return Err(Error::Config(
                "billing Cell belongs to another Stripe account",
            ));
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
            migrations: vec![Migration::new(
                1,
                "managed billing".into(),
                MigrationType::Simple,
                SqlStr::from_static(include_str!("schema.sql")),
                false,
            )]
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
        let inventory_merchant: String =
            sqlx::query_scalar::query_scalar("SELECT stripe_account FROM crab_billing_merchant")
                .fetch_one(&pool)
                .await?;
        if inventory_merchant != config.stripe_account {
            return Err(Error::Config(
                "billing database belongs to another Stripe account",
            ));
        }
        let worker = Uuid::now_v7();
        tracing::info!(%worker, "Started managed billing worker");
        let billing = Self {
            worker,
            pool,
            cells,
            stripe,
            public_url: config.public_url.clone(),
        };
        // A restart after an interrupted copy resumes at the first unsealed
        // source. A fully imported Cell needs no write or replay on restart.
        if !merchant.is_some_and(|m| m.ready) {
            let bound = write::<BindMerchant>(&billing.cells, inventory_merchant).await?;
            billing.import_traffic(bound.receipt).await?;
        }
        Ok(billing)
    }

    async fn payers(&self) -> Result<std::collections::HashSet<Uuid>, Error> {
        let mut cursor = None;
        let mut payers = std::collections::HashSet::new();
        loop {
            let page = self.read::<service::Payers>(cursor).await?;
            cursor = page.last().copied();
            let done = page.len() < crate::cells::billing::webhooks::PAGE;
            payers.extend(page);
            if done {
                return Ok(payers);
            }
        }
    }

    async fn account(&self, organization: Uuid) -> Result<Option<Account>, Error> {
        Ok(self
            .cells
            .query::<service::Status>(Address::Billing, None, organization)
            .await?
            .output)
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
        let Some(account) = self.account(organization).await? else {
            return Ok(false);
        };
        let at = account.observed_at;
        if account.export_ends_at.is_some_and(|end| end <= at) {
            return Err(Error::ExportExpired);
        }
        if write && account.cancellation_at.is_some_and(|end| end <= at) {
            return Err(Error::ReadOnly);
        }
        Ok(true)
    }

    pub(crate) async fn expired_organizations(
        &self,
        organizations: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>, Error> {
        let mut expired = std::collections::HashSet::new();
        for page in organizations.chunks(256) {
            expired.extend(
                self.cells
                    .query::<service::Expired>(Address::Billing, None, page.to_vec())
                    .await?
                    .output,
            );
        }
        Ok(expired)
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
        let usage = self
            .read::<crate::cells::billing::collection::Latest>((organization, period.start))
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
            accepted_plan_revision: account.as_ref().map(|_| 1),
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

    fn checkout(&self) -> checkout::Checkout<'_> {
        checkout::Checkout {
            cells: &self.cells,
            stripe: &self.stripe,
        }
    }

    // Usage and activation still reference the account row. Serialize projections
    // and re-read Cellar under the lock so an expired attempt cannot overwrite its successor.
    async fn project_checkout(&self, organization: Uuid, session: &str) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query::query(
            "SELECT organization FROM crab_billing_accounts WHERE organization=$1 FOR UPDATE",
        )
        .bind(organization)
        .fetch_one(&mut *tx)
        .await?;
        let setup = self
            .cells
            .query::<ByPayer>(Address::Billing, None, organization)
            .await?
            .output
            .filter(|s| s.session.as_deref() == Some(session))
            .ok_or(Error::Conflict)?;
        let changed=sqlx::query::query(
            "UPDATE crab_billing_accounts SET setup_attempt=$2,created_at=$3,stripe_customer=$4,
                checkout_session=$5,payment_ready=$6,
                payment_ready_at=CASE WHEN $6 THEN COALESCE(payment_ready_at,clock_timestamp()) ELSE payment_ready_at END
             WHERE organization=$1 AND authorizing_actor=$7 AND (stripe_customer IS NULL OR stripe_customer=$4)
                AND (NOT payment_ready OR ($6 AND setup_attempt=$2 AND checkout_session=$5))",
        ).bind(organization).bind(setup.attempt).bind(setup.created).bind(setup.customer)
            .bind(session).bind(setup.ready).bind(setup.actor).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tx.commit().await?;
        if setup.ready {
            self.checkout()
                .change(
                    organization,
                    setup.attempt,
                    Change::Projected(session.to_owned()),
                )
                .await?;
        }
        Ok(())
    }

    async fn setup(&self, organization: Uuid, actor: Uuid) -> Result<String, Error> {
        let account = self.checkout().begin(organization, actor).await?;
        sqlx::query::query(
            "INSERT INTO crab_billing_accounts (organization, authorizing_actor, setup_attempt, created_at, plan_revision)
                VALUES ($1, $2, $3, $4, 1) ON CONFLICT (organization) DO NOTHING",
        )
        .bind(organization)
        .bind(actor)
        .bind(account.attempt)
        .bind(account.created)
        .execute(&self.pool)
        .await?;
        let (session, url) = self
            .checkout()
            .session(account, &self.return_url(organization))
            .await?;
        self.project_checkout(organization, &session).await?;
        Ok(url)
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
