use std::collections::BTreeMap;

use axum::extract::Query;
use serde::Deserialize;

use super::*;
use crate::{
    cells::repository::{
        collaboration::{Subject, SubjectKind},
        webhooks as hooks,
    },
    server::webhooks,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/api/repos/{owner}/{name}/settings/webhooks",
        get(settings)
            .post(change)
            .layer(DefaultBodyLimit::max(4096)),
    )
}

fn destinations<'a>(
    server: &'a Server,
    repo: &Repository,
) -> Option<&'a BTreeMap<String, url::Url>> {
    server.webhook_sender.as_ref()?.destinations(repo.id)
}

fn default_active() -> bool {
    true
}

fn subscription_json(hook: &hooks::Subscription) -> Value {
    json!({
        "id": hook.id,
        "active": hook.active,
        "push": hook.push,
        "create": hook.create,
        "delete": hook.delete,
        "pull_request": hook.pull_request,
        "issues": hook.issues,
        "issue_comment": hook.issue_comment,
        "pull_request_review": hook.pull_request_review,
        "release": hook.release,
        "release_asset": hook.release_asset,
        "label": hook.label,
        "milestone": hook.milestone,
        "status": hook.status,
        "check_run": hook.check_run,
        "pull_request_review_comment": hook.pull_request_review_comment,
        "pull_request_review_thread": hook.pull_request_review_thread,
        "operations": hook.operations,
    })
}

struct ReceiverEntry {
    id: String,
    url: Option<String>,
    managed: bool,
    subscription: Option<hooks::Subscription>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    destination: Option<String>,
}

async fn settings(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(selection): Query<Selection>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &key)?;
    let cell = app::repository_cell(&server, &repo)?;
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    require_admin(&server, &principal, &repo).await?;
    let approved = destinations(&server, &repo);
    let mut operator_entries: BTreeMap<String, ReceiverEntry> = approved
        .into_iter()
        .flat_map(|map| map.iter())
        .map(|(id, url)| {
            (
                id.clone(),
                ReceiverEntry {
                    id: id.clone(),
                    url: Some(url.to_string()),
                    managed: false,
                    subscription: None,
                },
            )
        })
        .collect();
    let mut managed_entries = Vec::new();
    for hook in &snapshot.subscriptions {
        if hook.is_managed() {
            managed_entries.push(ReceiverEntry {
                id: hook.destination.clone(),
                url: hook.url.clone(),
                managed: true,
                subscription: Some(hook.clone()),
            });
        } else {
            operator_entries
                .entry(hook.destination.clone())
                .and_modify(|entry| entry.subscription = Some(hook.clone()))
                .or_insert_with(|| ReceiverEntry {
                    id: hook.destination.clone(),
                    url: None,
                    managed: false,
                    subscription: Some(hook.clone()),
                });
        }
    }
    for delivery in &snapshot.deliveries {
        if !delivery.subscription.is_managed() {
            operator_entries
                .entry(delivery.subscription.destination.clone())
                .or_insert_with(|| ReceiverEntry {
                    id: delivery.subscription.destination.clone(),
                    url: None,
                    managed: false,
                    subscription: None,
                });
        }
    }
    managed_entries.sort_by_key(|entry| entry.subscription.as_ref().map(|hook| hook.id));
    let mut receivers: Vec<ReceiverEntry> = operator_entries.into_values().collect();
    receivers.extend(managed_entries);

    let selected = selection
        .destination
        .filter(|id| receivers.iter().any(|entry| &entry.id == id))
        .or_else(|| receivers.first().map(|entry| entry.id.clone()));
    let selected_entry = selected
        .as_deref()
        .and_then(|id| receivers.iter().find(|entry| entry.id == id));
    let target = selected_entry.and_then(|entry| entry.url.as_deref());
    let current = selected_entry.and_then(|entry| entry.subscription.as_ref());
    let active = current.is_some_and(|hook| hook.active) && target.is_some();
    let deliveries = snapshot.deliveries.into_iter()
        .filter(|delivery| Some(&delivery.subscription.destination) == selected.as_ref())
        .map(|delivery| {
        use hooks::Event;
        let event = delivery.event.name();
        let reference = match &delivery.event {
            Event::Create { ref_name, .. } | Event::Delete { ref_name, .. } => Some(ref_name.clone()),
            _ => None,
        };
        let thread = match &delivery.event {
            Event::PullRequestReviewComment { thread, .. } | Event::PullRequestReviewThread { thread, .. } => Some(*thread),
            _ => None,
        };
        let detail = match &delivery.event {
            Event::Release { number, tag_name, .. } => Some(format!("Release #{number} · {tag_name}")),
            Event::ReleaseAsset { release, name, .. } => Some(format!("Release #{release} · {name}")),
            Event::Label { name, .. } => Some(format!("Label · {name}")),
            Event::Milestone { number, title, .. } => Some(format!("Milestone #{number} · {title}")),
            Event::Status { oid, context, .. } => Some(format!("{context} · {oid}")),
            Event::CheckRun { name, oid, .. } => Some(format!("{name} · {oid}")),
            _ => None,
        };
        let (action, subject, comment, head_change, review) = match delivery.event {
            Event::Push { .. } | Event::Create { .. } | Event::Delete { .. } => (Value::Null, None, None, None, Value::Null),
            Event::PullRequest { action, number, head_change, .. } => {
                (json!(action), Some(Subject {kind: SubjectKind::Pull, number}), None, head_change, Value::Null)
            }
            Event::Issues { action, number, .. } => (
                json!(action), Some(Subject {kind: SubjectKind::Issue, number}), None, None, Value::Null,
            ),
            Event::IssueComment { action, subject, comment, .. } => (
                json!(action), Some(subject), Some(comment), None, Value::Null,
            ),
            Event::Release { action, .. } => (json!(action), None, None, None, Value::Null),
            Event::ReleaseAsset { action, .. } | Event::Label { action, .. } => (json!(action), None, None, None, Value::Null),
            Event::Milestone { action, .. } => (json!(action), None, None, None, Value::Null),
            Event::Status { state, .. } => (json!(state), None, None, None, Value::Null),
            Event::CheckRun { action, .. } => (json!(action), None, None, None, Value::Null),
            Event::PullRequestReviewComment { action, pull, .. } => (json!(action), Some(Subject { kind: SubjectKind::Pull, number: pull }), None, None, Value::Null),
            Event::PullRequestReviewThread { action, pull, .. } => (json!(action), Some(Subject { kind: SubjectKind::Pull, number: pull }), None, None, Value::Null),
            Event::PullRequestReview { action, pull, review, commit_oid, .. } => (
                json!(action), Some(Subject { kind: SubjectKind::Pull, number: pull }), None, None,
                json!({"number":review,"commit_oid":commit_oid}),
            ),
        };
        let issue = subject.filter(|value| value.kind == SubjectKind::Issue).map(|value| value.number);
        let pull = subject.filter(|value| value.kind == SubjectKind::Pull).map(|value| value.number);
        json!({
            "id":delivery.id,"event":event,"ref":reference,"thread":thread,"detail":detail,"action":action,"issue":issue,"pull":pull,"comment":comment,"review":review,"head_change":head_change,"queued_at":delivery.queued_at,
            "status":delivery.status,"attempts":delivery.attempts,"http_status":delivery.http_status,
            "version":delivery.version,"recent_attempts":delivery.recent_attempts,
            "can_redeliver":active && current == Some(&delivery.subscription) && matches!(delivery.status, hooks::Status::Failed | hooks::Status::Delivered),
        })
    }).collect::<Vec<_>>();
    let subscription = current.map(subscription_json);
    let receivers_json: Vec<_> = receivers
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "url": entry.url,
                "managed": entry.managed,
                "active": entry.subscription.as_ref().is_some_and(|hook| hook.active) && entry.url.is_some(),
                "subscription": entry.subscription.as_ref().map(subscription_json),
            })
        })
        .collect();
    let can_manage = server
        .webhook_sender
        .as_ref()
        .is_some_and(webhooks::Sender::can_manage);
    let allow_http = server
        .webhook_sender
        .as_ref()
        .is_some_and(webhooks::Sender::allow_private_http);
    let failed_deliveries = selected
        .as_deref()
        .and_then(|id| snapshot.failed_by_destination.get(id).copied())
        .unwrap_or(0);
    let circuit_cooldown_seconds = selected.as_deref().and_then(|id| {
        server
            .webhook_sender
            .as_ref()?
            .destination_cooldown_seconds(repo.id, id)
    });
    Ok(Json(json!({
        "event_types": hooks::catalog::TYPES,
        "can_manage": can_manage,
        "allow_http": allow_http,
        "destinations": receivers_json,
        "selected": selected,
        "destination": target,
        "subscription": subscription,
        "active": active,
        "failed_deliveries": failed_deliveries,
        "circuit_cooldown_seconds": circuit_cooldown_seconds,
        "deliveries": deliveries,
    })))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Create {
        id: Uuid,
        url: String,
        #[serde(default = "default_active")]
        active: bool,
        #[serde(default)]
        create: bool,
        #[serde(default)]
        delete: bool,
        push: bool,
        pull_request: bool,
        #[serde(default)]
        issues: bool,
        #[serde(default)]
        issue_comment: bool,
        #[serde(default)]
        pull_request_review: bool,
        #[serde(default)]
        release: bool,
        #[serde(default)]
        release_asset: bool,
        #[serde(default)]
        label: bool,
        #[serde(default)]
        milestone: bool,
        #[serde(default)]
        status: bool,
        #[serde(default)]
        check_run: bool,
        #[serde(default)]
        pull_request_review_comment: bool,
        #[serde(default)]
        pull_request_review_thread: bool,
        #[serde(default)]
        operations: BTreeMap<String, std::collections::BTreeSet<String>>,
    },
    Update {
        expected: Uuid,
        id: Uuid,
        url: String,
        #[serde(default = "default_active")]
        active: bool,
        #[serde(default)]
        rotate_secret: bool,
        #[serde(default)]
        create: bool,
        #[serde(default)]
        delete: bool,
        push: bool,
        pull_request: bool,
        #[serde(default)]
        issues: bool,
        #[serde(default)]
        issue_comment: bool,
        #[serde(default)]
        pull_request_review: bool,
        #[serde(default)]
        release: bool,
        #[serde(default)]
        release_asset: bool,
        #[serde(default)]
        label: bool,
        #[serde(default)]
        milestone: bool,
        #[serde(default)]
        status: bool,
        #[serde(default)]
        check_run: bool,
        #[serde(default)]
        pull_request_review_comment: bool,
        #[serde(default)]
        pull_request_review_thread: bool,
        #[serde(default)]
        operations: BTreeMap<String, std::collections::BTreeSet<String>>,
    },
    Delete {
        expected: Uuid,
    },
    Configure {
        expected: Option<Uuid>,
        id: Uuid,
        #[serde(default)]
        create: bool,
        #[serde(default)]
        delete: bool,
        push: bool,
        pull_request: bool,
        #[serde(default)]
        issues: bool,
        #[serde(default)]
        issue_comment: bool,
        #[serde(default)]
        pull_request_review: bool,
        #[serde(default)]
        release: bool,
        #[serde(default)]
        release_asset: bool,
        #[serde(default)]
        label: bool,
        #[serde(default)]
        milestone: bool,
        #[serde(default)]
        status: bool,
        #[serde(default)]
        check_run: bool,
        #[serde(default)]
        pull_request_review_comment: bool,
        #[serde(default)]
        pull_request_review_thread: bool,
        #[serde(default)]
        operations: BTreeMap<String, std::collections::BTreeSet<String>>,
    },
    Disable {
        expected: Uuid,
    },
    Redeliver {
        id: Uuid,
        version: u64,
    },
    RedeliverFailed {
        #[serde(default)]
        since_hours: Option<u32>,
    },
}

async fn require_admin(server: &Server, principal: &Principal, repo: &Repository) -> Result<()> {
    if !app::membership(server, principal, repo)
        .await?
        .principal
        .can_admin(repo.id)
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

fn resolve_operator_destination(
    selection: Option<String>,
    approved: Option<&BTreeMap<String, url::Url>>,
) -> Result<String> {
    match selection {
        Some(id) if blake3::Hash::from_hex(&id).is_ok() => Ok(id),
        Some(_) => Err(Error::Invalid("Invalid webhook destination")),
        None => {
            let destinations = approved.ok_or(Error::NotFound)?;
            if destinations.len() != 1 {
                return Err(Error::Invalid("Select a webhook destination"));
            }
            destinations.keys().next().cloned().ok_or(Error::NotFound)
        }
    }
}

fn resolve_managed_destination(
    selection: Option<String>,
    snapshot: &hooks::Snapshot,
) -> Result<String> {
    match selection {
        Some(id) if blake3::Hash::from_hex(&id).is_ok() => Ok(id),
        Some(_) => Err(Error::Invalid("Invalid webhook destination")),
        None => {
            let mut managed = snapshot
                .subscriptions
                .iter()
                .filter(|hook| hook.is_managed());
            let first = managed.next().ok_or(Error::NotFound)?;
            if managed.next().is_some() {
                return Err(Error::Invalid("Select a webhook destination"));
            }
            Ok(first.destination.clone())
        }
    }
}

fn duplicate_url(
    url: &str,
    exclude_destination: Option<&str>,
    approved: Option<&BTreeMap<String, url::Url>>,
    snapshot: &hooks::Snapshot,
) -> bool {
    approved.is_some_and(|map| map.values().any(|item| item.as_str() == url))
        || snapshot.subscriptions.iter().any(|hook| {
            exclude_destination.is_none_or(|excluded| hook.destination != excluded)
                && hook.url.as_deref() == Some(url)
        })
}

async fn commit_configure(
    cell: &crate::cells::RepositoryCell,
    destination: String,
    expected: Option<Uuid>,
    subscription: Option<hooks::Subscription>,
) -> Result<()> {
    let saved = app::command_output(
        cell.client
            .command::<hooks::Configure>(
                cell.target,
                app::mutation_identity()?,
                hooks::ConfigureInput {
                    destination,
                    expected,
                    subscription,
                },
            )
            .await,
    )?;
    if !saved {
        return Err(Error::PageChanged);
    }
    Ok(())
}

async fn change(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(selection): Query<Selection>,
    Json(input): Json<Change>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &key)?;
    require_admin(&server, &principal, &repo).await?;
    let cell = app::repository_cell(&server, &repo)?;
    let approved = destinations(&server, &repo);
    match input {
        Change::Create { .. } => {
            Box::pin(create_webhook(&server, &repo, &cell, approved, input)).await
        }
        Change::Update { .. } => {
            Box::pin(update_webhook(
                &server,
                &repo,
                &cell,
                approved,
                selection.destination,
                input,
            ))
            .await
        }
        Change::Delete { expected } => {
            Box::pin(delete_webhook(&cell, selection.destination, expected)).await
        }
        Change::Redeliver { id, version } => {
            Box::pin(redeliver_webhook(
                &server,
                &repo,
                &cell,
                approved,
                selection.destination,
                id,
                version,
            ))
            .await
        }
        Change::RedeliverFailed { since_hours } => {
            Box::pin(redeliver_failed_webhooks(
                &server,
                &repo,
                &cell,
                approved,
                selection.destination,
                since_hours,
            ))
            .await
        }
        Change::Configure { .. } => {
            Box::pin(configure_webhook(
                &server,
                &repo,
                &cell,
                approved,
                selection.destination,
                input,
            ))
            .await
        }
        Change::Disable { expected } => {
            Box::pin(disable_webhook(
                &cell,
                approved,
                selection.destination,
                expected,
            ))
            .await
        }
    }
}

async fn create_webhook(
    server: &Server,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    input: Change,
) -> Result<Json<Value>> {
    let Change::Create {
        id,
        url,
        active,
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    } = input
    else {
        return Err(Error::PageChanged);
    };
    let sender = server
        .webhook_sender
        .as_ref()
        .filter(|sender| sender.can_manage())
        .ok_or(Error::NotFound)?;
    if id.is_nil() {
        return Err(Error::Invalid("Webhook request ID is invalid"));
    }
    let validated_url = sender.validate_managed_url(&url)?;
    let destination = webhooks::slot_destination(id);
    let subscription = hooks::Subscription {
        id,
        destination: destination.clone(),
        url: Some(validated_url.to_string()),
        active,
        secret_id: Some(id),
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    };
    if !subscription.has_events() {
        return Err(Error::Invalid("Choose at least one webhook event"));
    }
    if !subscription.valid_operations() {
        return Err(Error::Invalid(
            "Choose valid operations for selected webhook events",
        ));
    }
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    let secret = webhooks::secret(server, repo.id, id).ok_or(Error::NotFound)?;
    if snapshot
        .subscriptions
        .iter()
        .any(|hook| hook == &subscription)
    {
        return Ok(Json(json!({"destination": destination, "secret": secret})));
    }
    if duplicate_url(validated_url.as_str(), None, approved, &snapshot) {
        return Err(Error::Invalid("A webhook with this URL already exists"));
    }
    if snapshot.subscriptions.len() >= crate::config::MAX_OUTBOUND_WEBHOOKS {
        return Err(Error::Invalid("A repository can have at most 20 webhooks"));
    }
    commit_configure(cell, destination.clone(), None, Some(subscription)).await?;
    Ok(Json(json!({"destination": destination, "secret": secret})))
}

async fn update_webhook(
    server: &Server,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    input: Change,
) -> Result<Json<Value>> {
    let Change::Update {
        expected,
        id,
        url,
        active,
        rotate_secret,
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    } = input
    else {
        return Err(Error::PageChanged);
    };
    let sender = server
        .webhook_sender
        .as_ref()
        .filter(|sender| sender.can_manage())
        .ok_or(Error::NotFound)?;
    if id.is_nil() {
        return Err(Error::Invalid("Webhook request ID is invalid"));
    }
    let validated_url = sender.validate_managed_url(&url)?;
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    let destination = resolve_managed_destination(selection, &snapshot)?;
    let current = snapshot
        .subscriptions
        .iter()
        .find(|hook| hook.destination == destination);
    if let Some(hook) = current
        && hook.id == id
    {
        let secret_id = if rotate_secret { id } else { hook.signing_id() };
        let replay = hooks::Subscription {
            id,
            destination: destination.clone(),
            url: Some(validated_url.to_string()),
            active,
            secret_id: Some(secret_id),
            create,
            delete,
            push,
            pull_request,
            issues,
            issue_comment,
            pull_request_review,
            release,
            release_asset,
            label,
            milestone,
            status,
            check_run,
            pull_request_review_comment,
            pull_request_review_thread,
            operations: operations.clone(),
        };
        if hook == &replay {
            let secret = if rotate_secret {
                Some(webhooks::secret(server, repo.id, secret_id).ok_or(Error::NotFound)?)
            } else {
                None
            };
            return Ok(Json(json!({"destination": destination, "secret": secret})));
        }
    }
    let current = current.ok_or(Error::NotFound)?;
    if !current.is_managed() {
        return Err(Error::NotFound);
    }
    if current.id != expected {
        return Err(Error::PageChanged);
    }
    if duplicate_url(
        validated_url.as_str(),
        Some(&destination),
        approved,
        &snapshot,
    ) {
        return Err(Error::Invalid("A webhook with this URL already exists"));
    }
    let secret_id = if rotate_secret {
        id
    } else {
        current.signing_id()
    };
    let secret = if rotate_secret {
        Some(webhooks::secret(server, repo.id, secret_id).ok_or(Error::NotFound)?)
    } else {
        None
    };
    let subscription = hooks::Subscription {
        id,
        destination: destination.clone(),
        url: Some(validated_url.to_string()),
        active,
        secret_id: Some(secret_id),
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    };
    if !subscription.has_events() {
        return Err(Error::Invalid("Choose at least one webhook event"));
    }
    if !subscription.valid_operations() {
        return Err(Error::Invalid(
            "Choose valid operations for selected webhook events",
        ));
    }
    commit_configure(
        cell,
        destination.clone(),
        Some(expected),
        Some(subscription),
    )
    .await?;
    sender.clear_cooldown(repo.id, &destination);
    sender.notify_repo(repo.id);
    Ok(Json(json!({"destination": destination, "secret": secret})))
}

async fn delete_webhook(
    cell: &crate::cells::RepositoryCell,
    selection: Option<String>,
    expected: Uuid,
) -> Result<Json<Value>> {
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    let destination = resolve_managed_destination(selection, &snapshot)?;
    let current = snapshot
        .subscriptions
        .iter()
        .find(|hook| hook.destination == destination);
    if let Some(hook) = current
        && !hook.is_managed()
    {
        return Err(Error::NotFound);
    }
    commit_configure(cell, destination, Some(expected), None).await?;
    Ok(Json(json!({"deleted": true})))
}

fn resolve_active_redeliver_destination(
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    snapshot: &hooks::Snapshot,
) -> Result<String> {
    let destination = match selection {
        Some(id) if blake3::Hash::from_hex(&id).is_ok() => id,
        Some(_) => return Err(Error::Invalid("Invalid webhook destination")),
        None => {
            if let Some(destinations) = approved
                && destinations.len() == 1
                && let Some(key) = destinations.keys().next()
            {
                key.clone()
            } else {
                resolve_managed_destination(None, snapshot)?
            }
        }
    };
    let operator_approved = approved.is_some_and(|map| map.contains_key(&destination));
    let managed_active = snapshot
        .subscriptions
        .iter()
        .any(|hook| hook.destination == destination && hook.is_managed() && hook.active);
    if !operator_approved && !managed_active {
        return Err(Error::NotFound);
    }
    Ok(destination)
}

async fn redeliver_webhook(
    server: &Server,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    id: Uuid,
    version: u64,
) -> Result<Json<Value>> {
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    let destination = resolve_active_redeliver_destination(approved, selection, &snapshot)?;
    let saved = app::command_output(
        cell.client
            .command::<hooks::Retry>(
                cell.target,
                app::mutation_identity()?,
                (id, version, destination.clone()),
            )
            .await,
    )?;
    if !saved {
        return Err(Error::PageChanged);
    }
    if let Some(sender) = &server.webhook_sender {
        sender.clear_cooldown(repo.id, &destination);
        sender.notify_repo(repo.id);
    }
    Ok(Json(json!({"queued": true})))
}

async fn redeliver_failed_webhooks(
    server: &Server,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    since_hours: Option<u32>,
) -> Result<Json<Value>> {
    if since_hours.is_some_and(|hours| !(1..=168).contains(&hours)) {
        return Err(Error::Invalid(
            "Redelivery window must be between 1 and 168 hours",
        ));
    }
    let snapshot = app::query_output(
        cell.client
            .query::<hooks::View>(cell.target, None, ())
            .await,
    )?;
    let destination = resolve_active_redeliver_destination(approved, selection, &snapshot)?;
    let requeued = app::command_output(
        cell.client
            .command::<hooks::BulkRetry>(
                cell.target,
                app::mutation_identity()?,
                hooks::BulkRetryInput {
                    destination: destination.clone(),
                    since_hours,
                },
            )
            .await,
    )?;
    if let Some(sender) = &server.webhook_sender {
        sender.clear_cooldown(repo.id, &destination);
        sender.notify_repo(repo.id);
    }
    Ok(Json(json!({"requeued": requeued})))
}

async fn configure_webhook(
    server: &Server,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    input: Change,
) -> Result<Json<Value>> {
    let Change::Configure {
        expected,
        id,
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    } = input
    else {
        return Err(Error::PageChanged);
    };
    let destination = resolve_operator_destination(selection, approved)?;
    if !approved.is_some_and(|map| map.contains_key(&destination)) {
        return Err(Error::NotFound);
    }
    let subscription = hooks::Subscription {
        id,
        destination: destination.clone(),
        url: None,
        active: true,
        secret_id: None,
        create,
        delete,
        push,
        pull_request,
        issues,
        issue_comment,
        pull_request_review,
        release,
        release_asset,
        label,
        milestone,
        status,
        check_run,
        pull_request_review_comment,
        pull_request_review_thread,
        operations,
    };
    if !subscription.valid_operations() {
        return Err(Error::Invalid(
            "Choose valid operations for selected webhook events",
        ));
    }
    if !subscription.has_events() || id.is_nil() {
        return Err(Error::Invalid("Choose at least one webhook event"));
    }
    let secret = webhooks::secret(server, repo.id, id).ok_or(Error::NotFound)?;
    commit_configure(cell, destination, expected, Some(subscription)).await?;
    Ok(Json(json!({"secret": secret})))
}

async fn disable_webhook(
    cell: &crate::cells::RepositoryCell,
    approved: Option<&BTreeMap<String, url::Url>>,
    selection: Option<String>,
    expected: Uuid,
) -> Result<Json<Value>> {
    let destination = resolve_operator_destination(selection, approved)?;
    commit_configure(cell, destination, Some(expected), None).await?;
    Ok(Json(json!({"secret": Value::Null})))
}
