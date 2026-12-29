use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crab_git::receive_plan::RefUpdate;
use crab_metadata::capsule_protocol::{CapsulePlanReceipt, resolve_capsule_plan_receipt};
use futures_util::{StreamExt, stream};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::{Notify, Semaphore};
use url::{Host, Url};
use uuid::Uuid;

use crate::{
    WebhookDestination,
    app::{self, Error, Result},
    cells::repository::webhooks::{
        self as stored, ClaimBatchInput, Delivery, Event, FinishInput, HeadChange, Outcome,
        QueueStatsOutput, sync,
    },
    metrics::{WebhookAttemptStatus, WebhookHttpClass},
    repository::Repository,
    server::Server,
};

const MAX_CONCURRENT_DELIVERIES: usize = 32;
const CIRCUIT_FAILURE_THRESHOLD: u32 = 5;
const CIRCUIT_BASE_COOLDOWN_MS: u64 = 30_000;
const CIRCUIT_MAX_COOLDOWN_MS: u64 = 600_000;
const DISCOVERY_SWEEP_BATCH: usize = 16;
const DISCOVERY_SWEEP_INTERVAL: Duration = Duration::from_secs(10);

pub(crate) struct PublicDnsResolver;

impl reqwest::dns::Resolve for PublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addrs.is_empty() || addrs.iter().any(|addr| !is_global_ip(addr.ip())) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "webhook destination resolved to a non-public IP address",
                )
                .into());
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

struct CircuitState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

pub(crate) struct Sender {
    client: reqwest::Client,
    public_client: reqwest::Client,
    targets: BTreeMap<Uuid, BTreeMap<String, Url>>,
    signing_key: Option<[u8; 32]>,
    allow_private_http: bool,
    wake: Notify,
    dirty: Mutex<HashSet<Uuid>>,
    circuits: Mutex<HashMap<(Uuid, String), CircuitState>>,
    permits: Arc<Semaphore>,
}

impl Sender {
    pub(crate) fn new(
        config: &[WebhookDestination],
        signing_key: Option<[u8; 32]>,
        allow_private_http: bool,
    ) -> crate::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let public_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(PublicDnsResolver))
            .build()
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let mut targets = BTreeMap::<_, BTreeMap<_, _>>::new();
        for entry in config {
            targets
                .entry(entry.repository)
                .or_default()
                .insert(destination(&entry.url), entry.url.clone());
        }
        Ok(Self {
            client,
            public_client,
            targets,
            signing_key,
            allow_private_http,
            wake: Notify::new(),
            dirty: Mutex::new(HashSet::new()),
            circuits: Mutex::new(HashMap::new()),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DELIVERIES)),
        })
    }

    pub(crate) fn can_manage(&self) -> bool {
        self.signing_key.is_some()
    }

    pub(crate) fn allow_private_http(&self) -> bool {
        self.allow_private_http
    }

    pub(crate) fn notify_repo(&self, repository: Uuid) {
        if let Ok(mut dirty) = self.dirty.lock() {
            dirty.insert(repository);
        }
        self.wake.notify_one();
    }

    /// Repositories that asked for the sender since the last call.
    pub(super) fn take_dirty(&self) -> HashSet<Uuid> {
        self.dirty
            .lock()
            .map(|mut dirty| std::mem::take(&mut *dirty))
            .unwrap_or_default()
    }

    pub(crate) fn clear_cooldown(&self, repository: Uuid, destination: &str) {
        if let Ok(mut circuits) = self.circuits.lock() {
            circuits.remove(&(repository, destination.to_owned()));
        }
    }

    pub(crate) fn destination_cooldown_seconds(
        &self,
        repository: Uuid,
        destination: &str,
    ) -> Option<u64> {
        let now = Instant::now();
        let circuits = self.circuits.lock().ok()?;
        let until = circuits
            .get(&(repository, destination.to_owned()))?
            .cooldown_until?;
        (until > now).then(|| until.saturating_duration_since(now).as_secs().max(1))
    }

    fn cooled_down_destinations(&self, repository: Uuid) -> Vec<String> {
        let now = Instant::now();
        let Ok(circuits) = self.circuits.lock() else {
            return Vec::new();
        };
        circuits
            .iter()
            .filter(|((repo, _), state)| {
                *repo == repository && state.cooldown_until.is_some_and(|until| until > now)
            })
            .map(|((_, destination), _)| destination.clone())
            .collect()
    }

    fn earliest_cooldown_remaining(&self, repository: Uuid) -> Option<Duration> {
        let now = Instant::now();
        let circuits = self.circuits.lock().ok()?;
        circuits
            .iter()
            .filter_map(|((repo, _), state)| {
                (*repo == repository)
                    .then_some(state.cooldown_until)
                    .flatten()
                    .filter(|until| *until > now)
                    .map(|until| until.saturating_duration_since(now))
            })
            .min()
    }

    fn open_circuits_count(&self) -> usize {
        let now = Instant::now();
        self.circuits
            .lock()
            .map(|circuits| {
                circuits
                    .values()
                    .filter(|state| state.cooldown_until.is_some_and(|until| until > now))
                    .count()
            })
            .unwrap_or(0)
    }

    fn record_circuit_success(&self, repository: Uuid, destination: &str) {
        if let Ok(mut circuits) = self.circuits.lock() {
            circuits.remove(&(repository, destination.to_owned()));
        }
    }

    fn record_circuit_failure(&self, repository: Uuid, destination: &str) {
        let Ok(mut circuits) = self.circuits.lock() else {
            return;
        };
        let state = circuits
            .entry((repository, destination.to_owned()))
            .or_insert(CircuitState {
                consecutive_failures: 0,
                cooldown_until: None,
            });
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        if state.consecutive_failures >= CIRCUIT_FAILURE_THRESHOLD {
            let shift = state
                .consecutive_failures
                .saturating_sub(CIRCUIT_FAILURE_THRESHOLD)
                .min(10);
            let cooldown_ms = CIRCUIT_BASE_COOLDOWN_MS
                .saturating_mul(1_u64 << shift)
                .min(CIRCUIT_MAX_COOLDOWN_MS);
            state.cooldown_until = Some(Instant::now() + Duration::from_millis(cooldown_ms));
        }
    }

    pub(crate) fn validate_managed_url(&self, raw: &str) -> Result<Url> {
        validate_managed_url(raw, self.allow_private_http)
    }

    pub(crate) fn destinations(&self, repository: Uuid) -> Option<&BTreeMap<String, Url>> {
        self.targets.get(&repository)
    }

    pub(crate) fn target(&self, repository: Uuid, key: &str) -> Option<&Url> {
        self.destinations(repository)?.get(key)
    }

    async fn send(
        &self,
        metrics: &crate::metrics::Metrics,
        client: &reqwest::Client,
        target: &Url,
        id: Uuid,
        event: &str,
        secret: &str,
        payload: Value,
    ) -> Result<Outcome> {
        let body = serde_json::to_vec(&payload).map_err(Error::Json)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
            .map_err(|_| Error::CellContract("Invalid outbound webhook secret"))?;
        mac.update(&body);
        let digest = blake3::Hash::from_bytes(mac.finalize().into_bytes().into());
        let started = Instant::now();
        let response = client
            .post(target.clone())
            .header("content-type", "application/json")
            .header("x-crab-event", event)
            .header("x-crab-delivery", id.to_string())
            .header("x-hub-signature-256", format!("sha256={digest}"))
            .body(body)
            .send()
            .await;
        let elapsed = started.elapsed();
        let (outcome, metric_status, http_class) = match response {
            Ok(reply) if reply.status().is_success() => {
                let code = reply.status().as_u16();
                (
                    Outcome::Delivered(code),
                    WebhookAttemptStatus::Delivered,
                    WebhookHttpClass::from_status(Some(code), true),
                )
            }
            Ok(reply) => {
                let code = reply.status().as_u16();
                let transient = is_transient_status(code);
                let retry_after_ms = matches!(code, 429 | 503)
                    .then(|| parse_retry_after_ms(reply.headers(), SystemTime::now()))
                    .flatten();
                let metric_status = if transient {
                    WebhookAttemptStatus::TransientFailure
                } else {
                    WebhookAttemptStatus::PermanentFailure
                };
                (
                    Outcome::Failed {
                        http_status: Some(code),
                        permanent: !transient,
                        retry_after_ms,
                    },
                    metric_status,
                    WebhookHttpClass::from_status(Some(code), true),
                )
            }
            Err(_) => (
                Outcome::Failed {
                    http_status: None,
                    permanent: false,
                    retry_after_ms: None,
                },
                WebhookAttemptStatus::TransientFailure,
                WebhookHttpClass::Network,
            ),
        };
        metrics.record_webhook_attempt(metric_status, http_class, Some(elapsed));
        Ok(outcome)
    }
}

fn is_transient_status(code: u16) -> bool {
    code == 408 || code == 429 || (500..=599).contains(&code)
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap, now: SystemTime) -> Option<u64> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    let parsed =
        time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc2822).ok()?;
    let now_nanos = i128::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()?;
    let delta_nanos = parsed.unix_timestamp_nanos().saturating_sub(now_nanos);
    if delta_nanos <= 0 {
        return Some(0);
    }
    u64::try_from(delta_nanos / 1_000_000)
        .ok()
        .or(Some(u64::MAX))
}

pub(crate) fn is_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => is_global_v6(v6),
    }
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(octets[0] == 0
        || ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 198 && (octets[1] & 0b1111_1110) == 18)
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 240)
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_global_v4(mapped);
    }
    let segments = ip.segments();
    !(segments[0..6] == [0; 6]
        || ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
}

fn validate_managed_url(raw: &str, allow_private_http: bool) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(Error::Invalid(
            "Webhook URL must be 1–1024 characters without controls",
        ));
    }
    let url = Url::parse(trimmed).map_err(|_| Error::Invalid("Webhook URL is invalid"))?;
    let valid_scheme = if allow_private_http {
        matches!(url.scheme(), "https" | "http")
    } else {
        url.scheme() == "https"
    };
    if !valid_scheme {
        return Err(Error::Invalid(if allow_private_http {
            "Webhook URL must use http or https"
        } else {
            "Webhook URL must use https"
        }));
    }
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Invalid(
            "Webhook URL must have a host and no credentials or fragment",
        ));
    }
    if !allow_private_http {
        match url.host() {
            Some(Host::Ipv4(ip)) if !is_global_v4(ip) => {
                return Err(Error::Invalid(
                    "Webhook URL cannot target a private or local IP address",
                ));
            }
            Some(Host::Ipv6(ip)) if !is_global_v6(ip) => {
                return Err(Error::Invalid(
                    "Webhook URL cannot target a private or local IP address",
                ));
            }
            Some(Host::Domain(domain)) => {
                let lower = domain.trim_end_matches('.').to_ascii_lowercase();
                if lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                    || lower.ends_with(".internal")
                {
                    return Err(Error::Invalid(
                        "Webhook URL cannot target a local or internal host",
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(url)
}

pub(crate) fn destination(url: &Url) -> String {
    blake3::hash(url.as_str().as_bytes()).to_hex().to_string()
}

pub(crate) fn slot_destination(id: Uuid) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab/webhook-slot/v1\0");
    hash.update(id.as_bytes());
    hash.finalize().to_hex().to_string()
}

pub(crate) fn secret(server: &Server, repo: Uuid, id: Uuid) -> Option<String> {
    let key = server
        .auth
        .as_ref()
        .and_then(|auth| auth.webhook_key())
        .or_else(|| {
            server
                .webhook_sender
                .as_ref()
                .and_then(|sender| sender.signing_key.as_ref())
        })?;
    let mut hash = blake3::Hasher::new_keyed(key);
    hash.update(b"crab/outbound-webhook/v1");
    hash.update(repo.as_bytes());
    hash.update(id.as_bytes());
    Some(hash.finalize().to_hex().to_string())
}

pub(crate) fn is_public_ref(name: &str) -> bool {
    name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
}

pub(crate) async fn reserve_refs(
    server: &Server,
    repo: &Repository,
    plan: &str,
    updates: &[RefUpdate],
) -> Result<()> {
    let mut created = Vec::new();
    let mut deleted = Vec::new();
    for update in updates.iter().filter(|update| is_public_ref(&update.name)) {
        match (&update.old, &update.new) {
            (None, Some(_)) => created.push(update.name.clone()),
            (Some(_), None) => deleted.push(update.name.clone()),
            _ => {}
        }
    }
    let input = stored::Publication {
        plan: plan.to_owned(),
        created,
        deleted,
        updates: Vec::new(),
    };
    let cell = app::repository_cell(server, repo)?;
    app::command_output(
        cell.client
            .command::<stored::QueuePublication>(cell.target, app::mutation_identity()?, input)
            .await,
    )
}

/// Configured destinations for a push that queues its own deliveries, or nothing
/// if this server sends none for the repository.
pub(crate) fn audience(server: &Server, repo: &Repository) -> Option<Vec<String>> {
    let sender = server.webhook_sender.as_ref()?;
    let configured = sender.destinations(repo.id);
    (sender.can_manage() || configured.is_some()).then(|| {
        configured
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    })
}

/// Send the deliveries that a committed push queued.
pub(crate) fn wake(server: &Server, repo: &Repository) {
    if let Some(sender) = &server.webhook_sender {
        sender.notify_repo(repo.id);
    }
}

fn head_changed(update: &RefUpdate) -> bool {
    update.name.starts_with("refs/heads/") && update.new.is_some() && update.old != update.new
}

pub(crate) fn observes_publication(
    server: &Server,
    repo: &Repository,
    updates: &[RefUpdate],
) -> bool {
    let Some(sender) = &server.webhook_sender else {
        return false;
    };
    let local = sender.can_manage() || sender.destinations(repo.id).is_some();
    let upstream = repo
        .forked_from
        .is_some_and(|id| sender.can_manage() || sender.destinations(id).is_some());
    updates.iter().any(|update| {
        (local && update.old != update.new && is_public_ref(&update.name))
            || (upstream && head_changed(update))
    })
}

pub(crate) async fn reserve_publication(
    server: &Server,
    repo: &Repository,
    plan: &str,
    updates: &[RefUpdate],
) -> Result<()> {
    let Some(sender) = &server.webhook_sender else {
        return Ok(());
    };
    let ref_change = updates
        .iter()
        .any(|update| update.old != update.new && is_public_ref(&update.name));
    let synchronize = updates.iter().any(head_changed);
    // Even a rejected mutation persists its transport receipt. Sample the
    // local audience at reservation time, independently of the upstream.
    let local = if ref_change && (sender.can_manage() || sender.destinations(repo.id).is_some()) {
        let cell = app::repository_cell(server, repo)?;
        app::query_output(
            cell.client
                .query::<stored::HasSubscribers>(cell.target, None, ())
                .await,
        )?
    } else {
        false
    };
    if local {
        reserve_refs(server, repo, plan, updates).await?;
        sender.notify_repo(repo.id);
    }
    if synchronize && local {
        let keys = sender
            .destinations(repo.id)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        reserve_sync(server, repo, None, plan, keys).await?;
        sender.notify_repo(repo.id);
    }
    if synchronize
        && let Some(upstream) = repo.fork_source(server)
        && (sender.can_manage() || sender.destinations(upstream.id).is_some())
    {
        let keys = sender
            .destinations(upstream.id)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        reserve_sync(server, &upstream, Some(repo.id), plan, keys).await?;
        sender.notify_repo(upstream.id);
    }
    Ok(())
}

async fn reserve_sync(
    server: &Server,
    repo: &Repository,
    source: Option<Uuid>,
    plan: &str,
    destinations: Vec<String>,
) -> Result<()> {
    let cell = app::repository_cell(server, repo)?;
    app::command_output(
        cell.client
            .command::<sync::Reserve>(
                cell.target,
                app::mutation_identity()?,
                sync::Reservation {
                    plan: plan.to_owned(),
                    source,
                    destinations,
                    heads: BTreeMap::new(),
                },
            )
            .await,
    )
}

async fn committed_plan(repo: &Repository, plan: &str) -> Option<CapsulePlanReceipt> {
    match resolve_capsule_plan_receipt(&repo.store, &repo.layout, plan).await {
        Ok(receipt) => receipt,
        Err(error) => {
            tracing::warn!(repository = %repo.id, %error, "webhook ref publication receipt is unavailable");
            None
        }
    }
}

async fn resolve_sync(
    server: &Server,
    sender: &Sender,
    repo: &Repository,
    pending: &sync::Pending,
) -> sync::Resolution {
    if !pending.managed && sender.target(repo.id, &pending.destination).is_none() {
        return sync::Resolution::Discard;
    }
    if !pending.committed.is_empty() {
        return sync::Resolution::Committed(pending.committed.clone());
    }
    let fork = if let Some(id) = pending.source {
        let Some(fork) = server.repositories.by_id(id) else {
            return sync::Resolution::Wait;
        };
        if !fork
            .fork_source(server)
            .is_some_and(|source| source.id == repo.id)
        {
            return sync::Resolution::Discard;
        }
        Some(fork)
    } else {
        None
    };
    let source = fork.as_deref().unwrap_or(repo);
    let Some(receipt) = committed_plan(source, &pending.plan).await else {
        return sync::Resolution::Wait;
    };
    let changes = receipt
        .transaction()
        .edits()
        .iter()
        .filter_map(|edit| {
            let after = edit.new_oid()?;
            let before = edit.expected_old();
            (pending.heads.contains(edit.ref_name())
                && edit.ref_name().starts_with("refs/heads/")
                && before != Some(after))
            .then(|| {
                (
                    edit.ref_name().to_owned(),
                    HeadChange {
                        before: before.map(str::to_owned),
                        after: after.to_owned(),
                    },
                )
            })
        })
        .collect();
    sync::Resolution::Committed(changes)
}

async fn deliver(
    server: &Server,
    sender: &Sender,
    repo: &Repository,
    delivery: &Delivery,
) -> Result<Outcome> {
    let (client, target): (&reqwest::Client, Url) = if let Some(raw) = &delivery.subscription.url {
        let Ok(url) = sender.validate_managed_url(raw) else {
            server.metrics.record_webhook_attempt(
                WebhookAttemptStatus::Cancelled,
                WebhookHttpClass::None,
                None,
            );
            return Ok(Outcome::Cancelled);
        };
        let client = if sender.allow_private_http {
            &sender.client
        } else {
            &sender.public_client
        };
        (client, url)
    } else {
        let Some(url) = sender.target(repo.id, &delivery.subscription.destination) else {
            server.metrics.record_webhook_attempt(
                WebhookAttemptStatus::Cancelled,
                WebhookHttpClass::None,
                None,
            );
            return Ok(Outcome::Cancelled);
        };
        (&sender.client, url.clone())
    };
    let Some(secret) = secret(server, repo.id, delivery.subscription.signing_id()) else {
        server.metrics.record_webhook_attempt(
            WebhookAttemptStatus::Cancelled,
            WebhookHttpClass::None,
            None,
        );
        return Ok(Outcome::Cancelled);
    };
    let (name, event) = match &delivery.event {
        event @ (Event::Create {
            plan,
            ref_name,
            committed,
        }
        | Event::Delete {
            plan,
            ref_name,
            committed,
        }) => {
            let committed = if *committed {
                true
            } else {
                let Some(receipt) = committed_plan(repo, plan).await else {
                    server.metrics.record_webhook_attempt(
                        WebhookAttemptStatus::WaitingForPublication,
                        WebhookHttpClass::None,
                        None,
                    );
                    return Ok(Outcome::WaitingForPublication);
                };
                let created = matches!(event, Event::Create { .. });
                receipt.transaction().edits().iter().any(|edit| {
                    edit.ref_name() == ref_name
                        && if created {
                            edit.expected_old().is_none() && edit.new_oid().is_some()
                        } else {
                            edit.expected_old().is_some() && edit.new_oid().is_none()
                        }
                })
            };
            let reference = ref_name
                .strip_prefix("refs/heads/")
                .map(|name| (name, "branch"))
                .or_else(|| {
                    ref_name
                        .strip_prefix("refs/tags/")
                        .map(|name| (name, "tag"))
                });
            let Some((name, kind)) = reference.filter(|_| committed) else {
                server.metrics.record_webhook_attempt(
                    WebhookAttemptStatus::Cancelled,
                    WebhookHttpClass::None,
                    None,
                );
                return Ok(Outcome::Cancelled);
            };
            (event.name(), json!({"ref": name, "ref_type": kind}))
        }
        Event::Push { updates, .. } if !updates.is_empty() => ("push", json!({"updates":updates})),
        Event::Push { plan, .. } => {
            let Some(receipt) = committed_plan(repo, plan).await else {
                server.metrics.record_webhook_attempt(
                    WebhookAttemptStatus::WaitingForPublication,
                    WebhookHttpClass::None,
                    None,
                );
                return Ok(Outcome::WaitingForPublication);
            };
            let updates = receipt.transaction().edits().iter()
                .filter(|edit| edit.expected_old() != edit.new_oid() && is_public_ref(edit.ref_name()))
                .map(|edit| json!({"ref":edit.ref_name(),"before":edit.expected_old(),"after":edit.new_oid()}))
                .collect::<Vec<_>>();
            if updates.is_empty() {
                server.metrics.record_webhook_attempt(
                    WebhookAttemptStatus::Cancelled,
                    WebhookHttpClass::None,
                    None,
                );
                return Ok(Outcome::Cancelled);
            }
            ("push", json!({"updates":updates}))
        }
        event => (
            event.name(),
            serde_json::to_value(event).map_err(Error::Json)?,
        ),
    };
    let cell = app::repository_cell(server, repo)?;
    let active = app::query_output(
        cell.client
            .query::<stored::Current>(cell.target, None, delivery.subscription.clone())
            .await,
    )?;
    if !active {
        server.metrics.record_webhook_attempt(
            WebhookAttemptStatus::Cancelled,
            WebhookHttpClass::None,
            None,
        );
        return Ok(Outcome::Cancelled);
    }
    let body = json!({"repository":repo.id,"delivery":delivery.id,"occurred_at_ms":delivery.queued_at,"data":event});
    sender
        .send(
            &server.metrics,
            client,
            &target,
            delivery.id,
            name,
            &secret,
            body,
        )
        .await
}

async fn complete_delivery(
    server: &Server,
    sender: &Sender,
    repo: &Repository,
    cell: &crate::cells::RepositoryCell,
    delivery: Delivery,
) -> Result<()> {
    let permit = tokio::select! {
        () = server.cancellation.cancelled() => return Ok(()),
        acquired = sender.permits.clone().acquire_owned() => match acquired {
            Ok(permit) => permit,
            Err(_) => return Ok(()),
        }
    };
    let outcome = Box::pin(deliver(server, sender, repo, &delivery)).await;
    drop(permit);
    let outcome = outcome?;
    match &outcome {
        Outcome::Delivered(_) => {
            sender.record_circuit_success(repo.id, &delivery.subscription.destination);
        }
        Outcome::Failed {
            permanent: false, ..
        } => {
            sender.record_circuit_failure(repo.id, &delivery.subscription.destination);
        }
        _ => {}
    }
    app::command_output(
        cell.client
            .command::<stored::Finish>(
                cell.target,
                app::mutation_identity()?,
                FinishInput {
                    id: delivery.id,
                    version: delivery.version,
                    outcome,
                },
            )
            .await,
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn drain(server: &Server, repo: &Repository, sender: &Sender) -> Result<()> {
    drain_with_stats(server, repo, sender).await.map(|_| ())
}

async fn drain_with_stats(
    server: &Server,
    repo: &Repository,
    sender: &Sender,
) -> Result<QueueStatsOutput> {
    let cell = app::repository_cell(server, repo)?;
    for _ in 0..8 {
        if server.cancellation.is_cancelled() {
            return Ok(QueueStatsOutput::default());
        }
        let Some(pending) =
            app::query_output(cell.client.query::<sync::Next>(cell.target, None, ()).await)?
        else {
            break;
        };
        let resolution = Box::pin(resolve_sync(server, sender, repo, &pending)).await;
        app::command_output(
            cell.client
                .command::<sync::Advance>(
                    cell.target,
                    app::mutation_identity()?,
                    sync::Step {
                        id: pending.id,
                        due: pending.due,
                        cursor: pending.cursor,
                        through: pending.through,
                        resolution,
                    },
                )
                .await,
        )?;
    }
    for _ in 0..8 {
        if server.cancellation.is_cancelled() {
            break;
        }
        // An idle discovery tick and the end of a drained batch are reads.
        // ClaimBatch still arbitrates competing delivery workers.
        if !app::query_output(
            cell.client
                .query::<stored::HasWork>(cell.target, None, ())
                .await,
        )? {
            break;
        }
        let cooled_down = sender.cooled_down_destinations(repo.id);
        let claimed = app::command_output(
            cell.client
                .command::<stored::ClaimBatch>(
                    cell.target,
                    app::mutation_identity()?,
                    ClaimBatchInput {
                        cooled_down,
                        limit: 8,
                    },
                )
                .await,
        )?;
        if claimed.is_empty() {
            break;
        }
        let outcomes: Vec<Result<()>> = stream::iter(claimed)
            .map(|delivery| complete_delivery(server, sender, repo, &cell, delivery))
            .buffer_unordered(8)
            .collect()
            .await;
        for outcome in outcomes {
            outcome?;
        }
    }
    app::query_output(
        cell.client
            .query::<stored::QueueStats>(cell.target, None, ())
            .await,
    )
}

fn next_repo_wake_delay(
    sender: &Sender,
    repo_id: Uuid,
    stats: &QueueStatsOutput,
    now_ms: u64,
) -> Duration {
    if let Some(due_ms) = stats.oldest_due_ms {
        if due_ms > now_ms {
            return Duration::from_millis((due_ms - now_ms).clamp(1_000, 60_000));
        }
        if let Some(cooldown) = sender.earliest_cooldown_remaining(repo_id) {
            return cooldown.clamp(Duration::from_secs(1), Duration::from_secs(60));
        }
        return Duration::from_secs(1);
    }
    Duration::from_secs(10)
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let Some(sender) = &server.webhook_sender else {
        return Ok(());
    };
    let mut scheduled: HashMap<Uuid, Instant> = HashMap::new();
    let mut observed_queues: HashMap<Uuid, QueueStatsOutput> = HashMap::new();
    let mut sweep_cursor = 0usize;
    let mut last_discovery = Instant::now() - DISCOVERY_SWEEP_INTERVAL;
    loop {
        if server.cancellation.is_cancelled() {
            return Ok(());
        }
        let now = Instant::now();
        let mut due_ids: HashSet<Uuid> = sender.take_dirty();
        scheduled.retain(|repo_id, wake_at| {
            if *wake_at <= now {
                due_ids.insert(*repo_id);
                false
            } else {
                true
            }
        });
        if now.duration_since(last_discovery) >= DISCOVERY_SWEEP_INTERVAL {
            last_discovery = now;
            let mut candidate_ids: Vec<Uuid> = if sender.can_manage() {
                server
                    .repositories
                    .values()
                    .into_iter()
                    .map(|repo| repo.id)
                    .collect()
            } else {
                sender.targets.keys().copied().collect()
            };
            candidate_ids.sort_unstable();
            if !candidate_ids.is_empty() {
                let len = candidate_ids.len();
                let count = len.min(DISCOVERY_SWEEP_BATCH);
                for offset in 0..count {
                    due_ids.insert(candidate_ids[(sweep_cursor + offset) % len]);
                }
                sweep_cursor = (sweep_cursor + count) % len;
            }
        }
        if !due_ids.is_empty() {
            let repos: Vec<Arc<Repository>> = due_ids
                .iter()
                .filter_map(|id| server.repositories.by_id(*id))
                .collect();
            for id in &due_ids {
                if server.repositories.by_id(*id).is_none() {
                    observed_queues.remove(id);
                }
            }
            let server_ref = server.as_ref();
            let sweep = stream::iter(repos)
                .map(|repo| async move {
                    let repo_id = repo.id;
                    (
                        repo_id,
                        Box::pin(drain_with_stats(server_ref, &repo, sender)).await,
                    )
                })
                .buffer_unordered(8)
                .collect::<Vec<_>>();
            let results = tokio::select! {
                () = server.cancellation.cancelled() => return Ok(()),
                results = sweep => results,
            };
            let now_ms = u64::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
            .unwrap_or(u64::MAX);
            for (repo_id, result) in results {
                match result {
                    Ok(stats) if stats.depth == 0 => {
                        observed_queues.remove(&repo_id);
                        scheduled.remove(&repo_id);
                    }
                    Ok(stats) => {
                        let delay = next_repo_wake_delay(sender, repo_id, &stats, now_ms);
                        scheduled.insert(repo_id, Instant::now() + delay);
                        observed_queues.insert(repo_id, stats);
                    }
                    Err(error) => {
                        tracing::warn!(repository = %repo_id, %error, "outbound webhook queue will retry");
                        scheduled.insert(repo_id, Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            let total_depth: usize = observed_queues.values().map(|stats| stats.depth).sum();
            let oldest_due_age_seconds = observed_queues
                .values()
                .filter_map(|stats| stats.oldest_due_ms)
                .min()
                .map_or(0.0, |due_ms| now_ms.saturating_sub(due_ms) as f64 / 1_000.0);
            server.metrics.set_webhook_queue_state(
                total_depth,
                oldest_due_age_seconds,
                sender.open_circuits_count(),
            );
        }
        let next_scheduled = scheduled.values().copied().min();
        let discovery_due = last_discovery + DISCOVERY_SWEEP_INTERVAL;
        let sleep_until = next_scheduled.map_or(discovery_due, |at| at.min(discovery_due));
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(sleep_until)) => {}
            () = sender.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn unsubscribed_push_and_idle_delivery_sweep_issue_no_cell_commands() {
        let mut server = crate::tests::server::fixture().await;
        Arc::get_mut(&mut server).unwrap().webhook_sender =
            Some(Sender::new(&[], Some([1; 32]), true).unwrap());
        let sender = server.webhook_sender.as_ref().unwrap();
        let repo = &server.repositories.values()[0];
        let update = RefUpdate {
            name: "refs/heads/main".into(),
            old: Some("1".repeat(40).parse().unwrap()),
            new: Some("2".repeat(40).parse().unwrap()),
        };
        let cells = server.cells().unwrap();
        let commands = || cells.sent().iter().filter(|sent| sent.is_mutation).count();
        let before = commands();
        reserve_publication(&server, repo, &"a".repeat(64), &[update])
            .await
            .unwrap();
        drain(&server, repo, sender).await.unwrap();
        let after = commands();
        crate::tests::server::close(&server).await;
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn git_reads_do_not_queue_empty_delivery_claims() {
        use axum::{body::Body, extract::Request};
        use tower::ServiceExt;

        let mut server = crate::tests::server::fixture_without_cells().await;
        Arc::get_mut(&mut server).unwrap().webhook_sender =
            Some(Sender::new(&[], None, true).unwrap());
        let sender = server.webhook_sender.as_ref().unwrap();
        let app = crate::server::http::router(server.clone());
        for (path, content_type, body) in [
            (
                "/git/team/repo.git/git-upload-pack",
                "application/x-git-upload-pack-request",
                "0014command=ls-refs\n00010000",
            ),
            (
                "/team/repo.git/info/lfs/objects/batch",
                "application/vnd.git-lfs+json",
                r#"{"operation":"download","objects":[]}"#,
            ),
        ] {
            let request = Request::post(path)
                .header("host", "localhost:8788")
                .header("git-protocol", "version=2")
                .header("content-type", content_type)
                .body(Body::from(body))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert!(
                response.status().is_success(),
                "{path}: {}",
                response.status()
            );
            assert!(sender.take_dirty().is_empty(), "{path}");
        }
        crate::tests::server::close(&server).await;
    }

    #[test]
    fn managed_url_validation_blocks_ssrf_unless_local_loopback_mode() {
        for blocked in [
            "",
            "http://example.com/hook",
            "ftp://example.com/hook",
            "https://user:pass@example.com/hook",
            "https://example.com/hook#frag",
            "https://127.0.0.1:8080/hook",
            "https://10.0.0.1/hook",
            "https://172.16.5.4/hook",
            "https://192.168.1.1/hook",
            "https://169.254.169.254/latest/meta-data/",
            "https://0.0.0.0/hook",
            "https://100.64.0.1/hook",
            "https://[::1]/hook",
            "https://[::ffff:169.254.169.254]/hook",
            "https://[fe80::1]/hook",
            "https://[fc00::1]/hook",
            "https://localhost:8080/hook",
            "https://api.localhost/hook",
            "https://metadata.google.internal/hook",
            "https://printer.local/hook",
        ] {
            assert!(
                validate_managed_url(blocked, false).is_err(),
                "expected {blocked:?} to be rejected in strict mode"
            );
        }
        assert!(validate_managed_url("https://ci.example.com:8443/hooks?env=prod", false).is_ok());
        assert!(validate_managed_url("https://[2001:4860:4860::8888]/hooks", false).is_ok());

        assert!(validate_managed_url("http://127.0.0.1:9090/events", true).is_ok());
        assert!(validate_managed_url("http://webhook-sink:9090/events", true).is_ok());
        assert!(validate_managed_url("https://user@example.com/hook", true).is_err());
        assert!(validate_managed_url("https://example.com/hook#frag", true).is_err());
    }

    #[test]
    fn http_status_classification_and_retry_after_parsing() {
        assert!(!is_transient_status(200));
        assert!(!is_transient_status(302));
        assert!(!is_transient_status(400));
        assert!(!is_transient_status(401));
        assert!(!is_transient_status(403));
        assert!(!is_transient_status(404));
        assert!(!is_transient_status(410));
        assert!(is_transient_status(408));
        assert!(is_transient_status(429));
        assert!(is_transient_status(500));
        assert!(is_transient_status(503));

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "42".parse().unwrap());
        assert_eq!(
            parse_retry_after_ms(&headers, SystemTime::now()),
            Some(42_000)
        );

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // 30 seconds after 2023-11-14T22:13:20Z -> 22:13:50 GMT
        headers.insert(
            reqwest::header::RETRY_AFTER,
            "Tue, 14 Nov 2023 22:13:50 GMT".parse().unwrap(),
        );
        assert_eq!(parse_retry_after_ms(&headers, now), Some(30_000));
    }

    #[test]
    fn circuit_breaker_opens_after_five_failures_and_resets_on_success() {
        let sender = Sender::new(&[], None, false).unwrap();
        let repo = Uuid::now_v7();
        let dest = "a".repeat(64);
        for _ in 0..4 {
            sender.record_circuit_failure(repo, &dest);
            assert!(sender.cooled_down_destinations(repo).is_empty());
        }
        sender.record_circuit_failure(repo, &dest);
        assert_eq!(sender.cooled_down_destinations(repo), vec![dest.clone()]);
        assert!(sender.destination_cooldown_seconds(repo, &dest).is_some());
        sender.record_circuit_success(repo, &dest);
        assert!(sender.cooled_down_destinations(repo).is_empty());
        assert!(sender.destination_cooldown_seconds(repo, &dest).is_none());
    }
}
