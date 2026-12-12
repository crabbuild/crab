use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    app::{self, Error as AppError},
    auth::Principal,
    server::{Server, organization_membership},
};

use super::{
    BillingOverview, Error,
    history::{BillingInvoicePage, BillingRepositoryUsagePage, Cursor, PAGE},
    rating::Period,
};

pub(crate) fn owner_routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/organizations/{id}/billing", get(overview))
        .route("/api/organizations/{id}/billing/setup", post(setup))
        .route("/api/organizations/{id}/billing/portal", post(portal))
        .route("/api/organizations/{id}/billing/cancel", post(cancel))
        .route("/api/organizations/{id}/billing/invoices", get(invoices))
        .route(
            "/api/organizations/{id}/billing/invoices/payment",
            post(invoice_payment),
        )
        .route("/api/organizations/{id}/billing/usage", get(usage))
        .layer(DefaultBodyLimit::max(1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    after: Option<String>,
}

async fn invoices(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(query): Query<History>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    let cursor = Cursor::new(&server.cursor_key, id, None);
    let before = if let Some(after) = query.after {
        let Some(position) = cursor.decode(&after) else {
            return private(StatusCode::BAD_REQUEST);
        };
        Some(i64::from_be_bytes(position))
    } else {
        None
    };
    let mut items = match billing.invoice_history(id, before, PAGE + 1).await {
        Ok(items) => items,
        Err(error) => return private(unavailable(error)),
    };
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    let next = items
        .last()
        .filter(|_| more)
        .map(|row| cursor.encode(&row.period_start.to_be_bytes()));
    if let Err(error) = recheck_owner(&server, &principal, id).await {
        return private(error);
    }
    private(Json(BillingInvoicePage { items, next }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageHistory {
    period_start: Option<i64>,
    after: Option<String>,
}

async fn usage(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(query): Query<UsageHistory>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    let current = OffsetDateTime::now_utc();
    let timestamp = query
        .period_start
        .map_or(Ok(current), OffsetDateTime::from_unix_timestamp);
    let Ok(timestamp) = timestamp else {
        return private(StatusCode::BAD_REQUEST);
    };
    let Ok(period) = Period::at(timestamp) else {
        return private(StatusCode::BAD_REQUEST);
    };
    if timestamp > current
        || query
            .period_start
            .is_some_and(|start| start != period.start)
    {
        return private(StatusCode::BAD_REQUEST);
    }
    let cursor = Cursor::new(&server.cursor_key, id, Some(period.start));
    let after = if let Some(after) = query.after {
        let Some(position) = cursor.decode(&after) else {
            return private(StatusCode::BAD_REQUEST);
        };
        Some(Uuid::from_bytes(position))
    } else {
        None
    };
    let mut items = match billing.repository_usage(id, period, after).await {
        Ok(items) => items,
        Err(error) => return private(unavailable(error)),
    };
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    let next = items
        .last()
        .filter(|_| more)
        .map(|row| cursor.encode(row.repository.as_bytes()));
    if let Err(error) = recheck_owner(&server, &principal, id).await {
        return private(error);
    }
    private(Json(BillingRepositoryUsagePage {
        period_start: period.start,
        period_end: period.end,
        items,
        next,
    }))
}

pub(crate) fn webhook_route() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/billing/stripe/webhook", post(webhook))
        .layer(DefaultBodyLimit::max(256 * 1024))
}

async fn owner(server: &Server, principal: &Principal, id: Uuid) -> app::Result<Uuid> {
    let actor = organization_membership::actor(server, principal).await?;
    let cells = server.cells().ok_or(AppError::CellUnavailable)?;
    organization_membership::require_owner(&cells, organization_membership::target(id)?, actor)
        .await?;
    Ok(actor)
}

// The organization router checks the credential on entry. A ledger or
// Stripe round trip may outlive that tenant grant or the owner's role.
async fn recheck_owner(server: &Server, principal: &Principal, id: Uuid) -> app::Result<()> {
    if !crate::auth::tenant_access::organization(server, principal, id).await? {
        return Err(AppError::NotFound);
    }
    owner(server, principal, id).await.map(|_| ())
}

fn private(response: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], response).into_response()
}

async fn overview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let value = match &server.billing {
        Some(billing) => match billing.overview(&server, id).await {
            Ok(value) => value,
            Err(error) => return private(unavailable(error)),
        },
        None => BillingOverview::disabled(),
    };
    if let Err(error) = recheck_owner(&server, &principal, id).await {
        return private(error);
    }
    private(Json(value))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    accepted_pilot_pricing: bool,
}

async fn setup(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(input): Json<Setup>,
) -> Response {
    let actor = match owner(&server, &principal, id).await {
        Ok(actor) => actor,
        Err(error) => return private(error),
    };
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    if !input.accepted_pilot_pricing {
        return private(StatusCode::BAD_REQUEST);
    }
    let url = match billing.setup(id, actor).await {
        Ok(url) => url,
        Err(error) => return private(unavailable(error)),
    };
    return_url(&server, &principal, id, url, "checkout.stripe.com").await
}

async fn portal(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    let url = match billing.portal(id).await {
        Ok(url) => url,
        Err(error) => return private(unavailable(error)),
    };
    return_url(&server, &principal, id, url, "billing.stripe.com").await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvoicePayment {
    period_start: i64,
}

async fn invoice_payment(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(input): Json<InvoicePayment>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    let url = match billing.invoice_payment_url(id, input.period_start).await {
        Ok(url) => url,
        Err(error) => return private(unavailable(error)),
    };
    return_url(&server, &principal, id, url, "invoice.stripe.com").await
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(error) = owner(&server, &principal, id).await {
        return private(error);
    }
    let Some(billing) = &server.billing else {
        return private(StatusCode::NOT_FOUND);
    };
    let (cutoff, deadline) = match billing.schedule_cancellation(id).await {
        Ok(date) => date,
        Err(error) => return private(unavailable(error)),
    };
    if let Err(error) = recheck_owner(&server, &principal, id).await {
        return private(error);
    }
    private(Json(
        json!({ "cancellation_at": cutoff, "export_ends_at": deadline }),
    ))
}

pub(crate) fn repository_rejection(error: Error) -> Response {
    if matches!(error, Error::StorageLimit) {
        return private((
            StatusCode::INSUFFICIENT_STORAGE,
            Json(json!({"error": {
                "code": "storage_limit",
                "message": "Organization storage limit exceeded."
            }})),
        ));
    }
    if matches!(error, Error::ReadOnly) {
        return private((
            StatusCode::FORBIDDEN,
            Json(json!({"error": {
                "code": "repository_read_only",
                "message": "This repository is read-only."
            }})),
        ));
    }
    if matches!(error, Error::ExportExpired) {
        return private((
            StatusCode::FORBIDDEN,
            Json(json!({"error": {
                "code": "repository_export_expired",
                "message": "The repository's export window has ended."
            }})),
        ));
    }
    private(unavailable(error))
}

async fn return_url(
    server: &Server,
    principal: &Principal,
    id: Uuid,
    url: String,
    host: &str,
) -> Response {
    if let Err(error) = recheck_owner(server, principal, id).await {
        return private(error);
    }
    if !UrlCheck::valid(&url, host) {
        return private(unavailable(Error::StripeMismatch));
    }
    private(Json(json!({ "url": url })))
}

struct UrlCheck;

impl UrlCheck {
    fn valid(url: &str, host: &str) -> bool {
        url::Url::parse(url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some(host)
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
        })
    }
}

async fn webhook(State(server): State<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(billing) = &server.billing else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(signature) = headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match billing.enqueue(signature, &body).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(Error::InvalidSignature | Error::StripeMismatch | Error::StripeResponse(_)) => {
            StatusCode::BAD_REQUEST.into_response()
        }
        Err(error) => unavailable(error),
    }
}

fn unavailable(error: Error) -> Response {
    if matches!(error, Error::Conflict) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": { "message": "This billing action is unavailable in the current state." } })),
        )
        .into_response();
    }
    tracing::warn!(%error, "Billing operation unavailable");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": { "message": "Billing is temporarily unavailable. Try again shortly." } })),
    )
    .into_response()
}
