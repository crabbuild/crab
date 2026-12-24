//! Signed approvals of the deployment authority: which runs they cover and what
//! the jobs of these runs may do. Operators change them while the server runs.
use super::{
    Error, Result,
    action_logs::Visible,
    actions::Run,
    network::Endpoint,
    repository::actions::{
        pull::Activity,
        push::{Policy, Workflow},
    },
    unix_now_ms,
};
use crate::actions::plan::{Cron, TagPattern, runner_label};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// One event charges a queue place for each workflow that it starts, and a
/// branch rule can require as many of them.
const MAX_WORKFLOWS: usize = 16;
const MAX_TIMES: usize = 16;
const MAX_DOCUMENTS: usize = 256;
const MAX_BYTES: u64 = 16 * 1024;
const POLL: Duration = Duration::from_secs(5);
/// Stands for the plan of every version of a workflow file. Whoever can change
/// the trusted branch already decides what the scripts of its jobs do.
const ANY: &str = "any";

// `id` covers each field that is serialized, so only the expiry is left out.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    #[serde(default = "crate::config::default_actions_slots")]
    slots: u8,
    profile: String,
    catalog_sha256: String,
    #[serde(default)]
    log_lines: Vec<String>,
    #[serde(default)]
    log_text: bool,
    #[serde(default)]
    network: Vec<Endpoint>,
    #[serde(default)]
    actions: Vec<Uuid>,
    #[serde(default)]
    runner_labels: Vec<String>,
    repository: Uuid,
    owner_epoch: u32,
    commit: Option<String>,
    trusted_branch: Option<TrustedBranch>,
    plan_digest: String,
    executor: String,
    image: String,
    fence_image: String,
    #[serde(skip_serializing)]
    expires_ms: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrustedBranch {
    reference: String,
    path: String,
    #[serde(default)]
    on_push: bool,
    #[serde(default)]
    on_pull_request: bool,
    #[serde(default)]
    include_updates: bool,
    /// The cron lines of the workflow at which the server starts it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    schedule: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<TagPattern>,
    push_plan_digest: Option<String>,
    merge_group_plan_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule_plan_digest: Option<String>,
}

pub(super) fn hex(value: &str, n: usize) -> bool {
    value.len() == n
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn plan(digest: &str) -> bool {
    digest == ANY || hex(digest, 64)
}

impl TrustedBranch {
    fn on_git(&self) -> bool {
        self.on_push || self.on_pull_request || !self.tags.is_empty()
    }
}

impl Approval {
    /// Names the terms of this approval. Runs, results, caches and sandboxes
    /// are bound to them, so a renewal that only moves the expiry keeps all.
    fn id(&self) -> serde_json::Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }

    /// The trusted branch, if its events start runs without a request.
    fn automatic(&self) -> Option<&TrustedBranch> {
        let branch = self.trusted_branch.as_ref()?;
        (branch.on_git() || !branch.schedule.is_empty()).then_some(branch)
    }

    fn covers(&self, run: &Run, now: i64) -> bool {
        let plan = self.plan_for(run);
        run.key.repository == self.repository
            && run.owner_epoch == self.owner_epoch
            && plan.is_some_and(|plan| plan == ANY || plan == run.plan_digest)
            && self.expires_ms > now
    }

    // Labels have no case.
    fn names(&self, label: &str) -> bool {
        let mut labels = self.runner_labels.iter();
        labels.any(|known| known.eq_ignore_ascii_case(label))
    }

    fn valid_source(&self) -> bool {
        match (&self.commit, &self.trusted_branch) {
            (Some(commit), None) => hex(commit, 40) && hex(&self.plan_digest, 64),
            (None, Some(branch)) => {
                // Keep the primary digest on the PR whenever it is enabled.
                // Each additional event must have its own reviewed plan.
                let combined = branch.on_push && branch.on_pull_request;
                let (push, group) = (&branch.push_plan_digest, &branch.merge_group_plan_digest);
                let (lines, timed) = (&branch.schedule, &branch.schedule_plan_digest);
                let mut reviewed = BTreeSet::new();
                let own = Some(&self.plan_digest);
                let mut plans = [own, push.as_ref(), group.as_ref(), timed.as_ref()]
                    .into_iter()
                    .flatten();
                plans.all(|digest| plan(digest) && (digest == ANY || reviewed.insert(digest)))
                    // Tags can point outside the branch history. Never let a
                    // branch approval (even "any") authorize those writers.
                    && (branch.tags.is_empty() || (branch.tags.len() <= 16
                        && !branch.on_push && !branch.on_pull_request && lines.is_empty()))
                    && push.is_some() == combined
                    && timed.is_some() == (branch.on_git() && !lines.is_empty())
                    && lines.len() <= MAX_TIMES
                    && lines
                        .iter()
                        .all(|line| Cron::parse(line).and_then(|cron| cron.after(0)).is_some())
                    && (!branch.include_updates || branch.on_pull_request)
                    && (group.is_none() || branch.include_updates)
                    && branch.reference.starts_with("refs/heads/")
                    && crab_git::validate_push_refname(&branch.reference).is_ok()
                    && branch
                        .path
                        .strip_prefix(".github/workflows/")
                        .is_some_and(crate::actions::workflow_filename)
            }
            _ => false,
        }
    }

    fn plan_for(&self, run: &Run) -> Option<&str> {
        let Some(branch) = &self.trusted_branch else {
            return (run.requested() && self.commit.as_ref() == Some(&run.commit))
                .then_some(&self.plan_digest);
        };
        if run.path != branch.path
            || !hex(&run.commit, 40)
            || (run.automatic() && run.schedule.is_some())
        {
            return None;
        }
        // Match the captured full ref, never a prefix or a live branch lookup.
        // Reject mixed provenance even when both events have signed plans.
        match (&run.push, &run.pull) {
            (Some(_), None) if !branch.tags.is_empty() => {
                let tag = run.reference.strip_prefix("refs/tags/")?;
                branch
                    .tags
                    .iter()
                    .any(|p| p.matches(tag))
                    .then_some(&self.plan_digest)
            }
            (Some(_), None) if branch.on_push && run.reference == branch.reference => {
                if branch.on_pull_request {
                    branch.push_plan_digest.as_deref()
                } else {
                    Some(&self.plan_digest)
                }
            }
            (None, Some(pull))
                if branch.on_pull_request
                    && pull.base_ref == branch.reference
                    && run.reference == pull.reference()
                    && (branch.include_updates || pull.activity == Activity::Opened) =>
            {
                if pull.group().is_some() {
                    branch.merge_group_plan_digest.as_deref()
                } else {
                    Some(&self.plan_digest)
                }
            }
            (None, None) if run.reference == branch.reference => match &run.schedule {
                Some(line) if !branch.schedule.contains(line) => None,
                Some(_) if branch.on_git() => branch.schedule_plan_digest.as_deref(),
                None if self.automatic().is_some() => None,
                _ => Some(&self.plan_digest),
            },
            _ => None,
        }
    }
}

/// What every approval of a server must name.
pub(super) struct Terms {
    pub issuer: VerifyingKey,
    pub catalog_sha256: String,
    pub executor: String,
    pub image: String,
    pub fence_image: String,
    pub slots: u8,
    /// When the release catalog expires.
    pub expires_ms: i64,
}

impl Terms {
    // Returns the approval of a signed document, or why the server ignores it.
    fn accept(
        &self,
        document: &[u8],
        signature: &[u8],
    ) -> std::result::Result<(String, Approval), String> {
        let signature = Signature::from_slice(signature);
        if !signature.is_ok_and(|s| self.issuer.verify_strict(document, &s).is_ok()) {
            return Err("the issuer has not signed it".into());
        }
        let parsed = serde_json::from_slice::<Approval>(document);
        let approval = parsed.map_err(|error| error.to_string())?;
        let lines = &approval.log_lines;
        let printable =
            |line: &String| (1..=128).contains(&line.len()) && !line.chars().any(char::is_control);
        for (valid, reason) in [
            (
                approval.profile == "crab-steps-v6",
                "its profile must be crab-steps-v6",
            ),
            (
                approval.catalog_sha256 == self.catalog_sha256,
                "it names another release catalog",
            ),
            (
                approval.expires_ms <= self.expires_ms,
                "it ends after the release catalog",
            ),
            (
                approval.executor == self.executor,
                "it names another executor key",
            ),
            (
                approval.slots == self.slots,
                "it names another number of slots",
            ),
            (
                approval.image == self.image,
                "it names another runner image than this server uses",
            ),
            (
                approval.fence_image == self.fence_image,
                "it names another fence image than the release",
            ),
            (
                lines.len() <= 16 && lines.iter().all(printable),
                "log_lines takes up to 16 printable lines of 1 to 128 bytes",
            ),
            (
                !approval.log_text || lines.is_empty(),
                "it can show the text of a log or single lines, not both",
            ),
            (
                approval.network.len() <= 16 && approval.network.iter().all(Endpoint::valid),
                "network takes up to 16 HTTPS servers by their full host names, none of them of GitHub",
            ),
            (
                approval.actions.len() <= 16 && !approval.actions.iter().any(Uuid::is_nil),
                "actions takes the IDs of up to 16 private repositories",
            ),
            (
                approval.runner_labels.len() <= 16
                    && approval
                        .runner_labels
                        .iter()
                        .all(|label| runner_label(label)),
                "runner_labels takes up to 16 labels, none of Windows or macOS",
            ),
            (
                !approval.repository.is_nil() && approval.valid_source(),
                "its commit or trusted branch does not match its events, schedule and plan digests",
            ),
        ] {
            if !valid {
                return Err(reason.into());
            }
        }
        let id = approval.id().map_err(|error| error.to_string())?;
        Ok((id, approval))
    }

    // A document that the server cannot use approves nothing. It must stop
    // neither Git nor the other workflows, so only the log names the reason.
    fn approvals(&self, files: &Files) -> Approvals {
        let mut accepted = Vec::new();
        for (name, file) in files {
            let approval = match file {
                Ok((document, signature)) => self.accept(document, signature),
                Err(reason) => Err(reason.clone()),
            };
            match approval {
                Ok(approval) => {
                    if unix_now_ms().is_ok_and(|now| approval.1.expires_ms <= now) {
                        tracing::warn!(approval = %name, "the Actions approval has expired; its workflow cannot run until an operator renews it");
                    }
                    accepted.push(approval);
                }
                Err(reason) => {
                    tracing::error!(approval = %name, %reason, "Actions approval not used");
                }
            }
        }
        // Two documents with the same terms are a renewal, so the last end counts.
        accepted.sort_by_key(|(_, approval)| approval.expires_ms);
        let approvals = accepted.into_iter().collect();
        Approvals {
            policies: policies(&approvals),
            approvals,
        }
    }
}

// Several approvals can name one workflow, so that an operator can approve its
// next version before the branch has it. The plan of a run tells them apart.
fn policies(approvals: &BTreeMap<String, Approval>) -> BTreeMap<Uuid, Arc<Policy>> {
    let automatic = approvals.iter();
    let mut automatic: Vec<_> = automatic
        .filter_map(|(id, approval)| Some((id, approval, approval.automatic()?)))
        .collect();
    // Publications match one branch of the current owner. The approval of the
    // latest owner that ends last decides which branch that is.
    automatic.sort_by_key(|(_, approval, _)| Reverse((approval.owner_epoch, approval.expires_ms)));
    let mut policies = BTreeMap::<Uuid, Policy>::new();
    for (id, approval, branch) in automatic {
        let policy = policies
            .entry(approval.repository)
            .or_insert_with(|| Policy {
                repository: approval.repository,
                epoch: approval.owner_epoch,
                reference: branch.reference.clone(),
                workflows: Vec::new(),
            });
        let paths: BTreeSet<_> = policy.workflows.iter().map(|w| &w.path).collect();
        if policy.epoch != approval.owner_epoch
            || policy.reference != branch.reference
            || (paths.len() == MAX_WORKFLOWS && !paths.contains(&branch.path))
        {
            tracing::error!(repository = %approval.repository, path = %branch.path, "no event starts this workflow, because the approvals of a repository must name its current owner, one trusted branch and at most 16 workflows");
            continue;
        }
        // Several versions of a workflow share one bounded timetable.
        let previous = policy.workflows.iter().filter(|w| w.path == branch.path);
        let lines = previous.flat_map(|w| &w.schedule).chain(&branch.schedule);
        if lines.collect::<BTreeSet<_>>().len() > MAX_TIMES {
            tracing::error!(repository = %approval.repository, path = %branch.path, "too many scheduled times across approvals of one workflow");
            continue;
        }
        policy.workflows.push(Workflow {
            path: branch.path.clone(),
            enrollment: id.clone(),
            on_push: branch.on_push,
            on_pull_request: branch.on_pull_request,
            include_updates: branch.include_updates,
            merge_group: branch.merge_group_plan_digest.is_some(),
            schedule: branch.schedule.clone(),
            tags: branch.tags.clone(),
            expires_ms: approval.expires_ms,
        });
    }
    let policies = policies.into_iter();
    policies
        .map(|(id, policy)| (id, Arc::new(policy)))
        .collect()
}

/// The approvals that a server uses at one moment.
#[derive(Default)]
pub(crate) struct Approvals {
    // By their `id`.
    approvals: BTreeMap<String, Approval>,
    policies: BTreeMap<Uuid, Arc<Policy>>,
}

impl Approvals {
    /// What starts runs of each repository without a request.
    pub fn policies(&self) -> impl Iterator<Item = &Policy> {
        self.policies.values().map(Arc::as_ref)
    }

    pub fn policy(&self, repository: Uuid) -> Option<Arc<Policy>> {
        self.policies.get(&repository).cloned()
    }

    /// Lets tests of a publication start runs without a signed document.
    #[cfg(test)]
    pub fn of(policy: Policy) -> watch::Receiver<Arc<Self>> {
        let policies = [(policy.repository, Arc::new(policy))].into();
        let approvals = Default::default();
        watch::channel(Arc::new(Self {
            approvals,
            policies,
        }))
        .1
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &String> {
        self.approvals.keys()
    }

    /// The approval that covers this run for the longest time, and its end. It
    /// must also name these labels of the runner.
    pub(super) fn approve(
        &self,
        run: &Run,
        labels: &BTreeSet<&str>,
        now: i64,
    ) -> Option<(String, i64)> {
        let covers = |a: &Approval| a.covers(run, now) && labels.iter().all(|label| a.names(label));
        let covering = self.approvals.iter().filter(|(_, a)| covers(a));
        let (id, approval) = covering.max_by_key(|(_, a)| a.expires_ms)?;
        Some((id.clone(), approval.expires_ms))
    }

    // The approval that admitted this run, unless an operator has removed it.
    fn admitted(&self, run: &Run) -> Option<&Approval> {
        self.approvals.get(run.enrollment.as_ref()?)
    }

    /// When the approval of this run ends, if it still covers the run.
    pub(super) fn authorized_until(&self, run: &Run, now: i64) -> Option<i64> {
        let approval = self.admitted(run).filter(|a| a.covers(run, now))?;
        Some(approval.expires_ms)
    }

    // Without its approval nothing says which text of a run may be shown.
    pub(super) fn visible(&self, run: &Run) -> Visible {
        match self.admitted(run) {
            Some(approval) if approval.log_text => Visible::Text,
            Some(approval) => Visible::Lines(approval.log_lines.clone()),
            None => Visible::Lines(Vec::new()),
        }
    }

    /// The servers that the jobs of this approval can reach.
    pub(super) fn network(&self, id: &str) -> Option<&[Endpoint]> {
        Some(&self.approvals.get(id)?.network)
    }

    /// The private repositories whose actions the jobs of this approval can use.
    pub(super) fn actions(&self, id: &str) -> Option<&[Uuid]> {
        Some(&self.approvals.get(id)?.actions)
    }

    /// Whether some approval lets jobs of `repository` use the actions of
    /// `other`. Planning cannot know which one will cover the run.
    pub fn shares(&self, repository: Uuid, other: Uuid) -> bool {
        let mut approvals = self.approvals.values();
        approvals.any(|a| a.repository == repository && a.actions.contains(&other))
    }
}

/// The document and signature of each approval, or why one is missing.
type Files = BTreeMap<String, std::result::Result<(Vec<u8>, Vec<u8>), String>>;

fn bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path)?;
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

// Reads each approval `NAME.json` and its signature `NAME.sig`.
fn read(directory: &Path) -> std::io::Result<Files> {
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(directory)? {
        let file = entry?.file_name();
        if let Some(name) = file.to_str().and_then(|name| name.strip_suffix(".json"))
            && !name.starts_with('.')
        {
            names.insert(name.to_owned());
        }
    }
    let mut files = Files::new();
    for name in names {
        if files.len() == MAX_DOCUMENTS {
            let reason = "a server uses only the first 256 approvals of its directory";
            files.insert(name, Err(reason.into()));
            break;
        }
        let part = |suffix| {
            let file = format!("{name}.{suffix}");
            bounded(&directory.join(&file)).map_err(|error| format!("{file}: {error}"))
        };
        let pair = part("json").and_then(|document| Ok((document, part("sig")?)));
        files.insert(name, pair);
    }
    Ok(files)
}

/// Where an operator keeps the approvals of a server.
pub(crate) struct Directory {
    path: PathBuf,
    terms: Terms,
    applied: Mutex<Files>,
    current: watch::Sender<Arc<Approvals>>,
}

impl Directory {
    pub(super) async fn open(path: PathBuf, terms: Terms) -> Result<Self> {
        let files = Self::read(&path).await.map_err(Error::sdk)?;
        let current = watch::Sender::new(Arc::new(terms.approvals(&files)));
        Ok(Self {
            path,
            terms,
            applied: Mutex::new(files),
            current,
        })
    }

    async fn read(path: &Path) -> std::io::Result<Files> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || read(&path)).await?
    }

    pub fn current(&self) -> Arc<Approvals> {
        self.current.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<Approvals>> {
        self.current.subscribe()
    }

    /// Applies each change of the directory until the server stops.
    pub async fn watch(&self, stop: &CancellationToken) {
        let mut seen = None;
        while let Some(()) = stop.run_until_cancelled(tokio::time::sleep(POLL)).await {
            seen = self.refresh(seen).await;
        }
    }

    // An operator copies a document and its signature one after the other. So
    // a change counts once two reads agree, and this returns the first one.
    async fn refresh(&self, seen: Option<Files>) -> Option<Files> {
        let files = match Self::read(&self.path).await {
            Ok(files) => files,
            Err(error) => {
                tracing::warn!(%error, "the directory of the Actions approvals is unreadable, so the server keeps the last ones");
                return None;
            }
        };
        let mut applied = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        if files == *applied {
            return None;
        }
        if seen.as_ref() != Some(&files) {
            return Some(files);
        }
        let approvals = self.terms.approvals(&files);
        tracing::info!(
            approvals = approvals.approvals.len(),
            "Actions approvals changed"
        );
        self.current.send_replace(Arc::new(approvals));
        *applied = files;
        None
    }

    /// Applies what the directory holds now, as its next two reads would.
    #[cfg(test)]
    pub async fn reload(&self) {
        let seen = self.refresh(None).await;
        self.refresh(seen).await;
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
