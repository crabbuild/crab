use super::views::{AgentLimits, AgentProfileView};
use crate::{AgentProfile, AgentProvider, Error, Result, repository::Repository, server::Server};
use std::collections::{HashMap, HashSet};

impl AgentProvider {
    pub(super) fn model(self) -> &'static str {
        match self {
            Self::DeepSeekFlash => "deepseek-flash",
            Self::Gpt53Codex => "gpt-5.3-codex",
            Self::ClaudeSonnet46 => "claude-sonnet-4-6",
        }
    }

    pub(super) fn endpoint(self) -> &'static str {
        match self {
            Self::DeepSeekFlash => "https://api.deepseek.com/chat/completions",
            Self::Gpt53Codex => "https://api.openai.com/v1/responses",
            Self::ClaudeSonnet46 => "https://api.anthropic.com/v1/messages",
        }
    }
}

const TOOLS: [&str; 3] = ["search_code", "read_file", "read_issue"];

impl crate::AgentExecution {
    pub(super) fn command_seconds(&self) -> Option<u16> {
        self.sandbox_catalog
            .as_ref()
            .map(|_| self.command_seconds.unwrap_or(30))
    }
}

pub(crate) fn validate(profiles: &[AgentProfile]) -> Result<()> {
    let mut seen = HashSet::new();
    let mut policies = HashMap::new();
    let mut credentials = HashMap::new();
    let mut organizations = HashMap::new();
    for p in profiles {
        if p.repository.is_nil()
            || p.id.is_empty()
            || p.id.len() > 64
            || !p
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !seen.insert((p.repository, &p.id))
            || !p.credential_file.is_absolute()
            || p.retention.trim().is_empty()
            || p.retention.len() > 512
            || p.retention.chars().any(char::is_control)
            || !(1..=200_000).contains(&p.max_input_tokens)
            || !(1..=16_000).contains(&p.max_output_tokens)
            || !(1..=crate::app::MAX_NUMBER).contains(&p.max_spend_microusd)
            || !(1..=64).contains(&p.max_tool_calls)
            || p.execution.as_ref().is_some_and(|e| {
                // The ledger and review-context discovery are repository-wide.
                // Changing models cannot raise the shared ceiling or change consent.
                let policy = (
                    e.actor_spend_microusd,
                    e.repository_spend_microusd,
                    e.organization_budget,
                    e.review_context,
                );
                policies
                    .insert(p.repository, policy)
                    .is_some_and(|old| old != policy)
                    || credentials
                        .insert(&p.credential_file, p.provider.endpoint())
                        .is_some_and(|endpoint| endpoint != p.provider.endpoint())
                    || e.session_minutes
                        .is_some_and(|m| !crate::cells::agents::SESSION_MINUTES.contains(&m))
                    || ((e.browser_preview || e.command_seconds.is_some())
                        && e.sandbox_catalog.is_none())
                    || e.command_seconds
                        .is_some_and(|s| !crate::cells::agents::COMMAND_SECONDS.contains(&s))
                    || e.sandbox_catalog.as_ref().is_some_and(|s| {
                        !e.review_edits
                            || s.len() != 64
                            || !s
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    })
                    || !e.node.is_absolute()
                    || !e.worker_directory.is_absolute()
                    || e.worker_directory
                        .to_str()
                        .is_none_or(|s| s.contains(['*', ',']))
                    || e.rate_version.trim().is_empty()
                    || e.rate_version.len() > 128
                    || !(1..=1_000_000_000_000).contains(&e.input_microusd_per_million)
                    || !(1..=1_000_000_000_000).contains(&e.output_microusd_per_million)
                    || !(p.max_spend_microusd..=e.repository_spend_microusd)
                        .contains(&e.actor_spend_microusd)
                    || e.repository_spend_microusd > crate::app::MAX_NUMBER
                    || e.organization_budget.is_some_and(|policy| {
                        !policy.valid()
                            || organizations
                                .insert(policy.id, policy)
                                .is_some_and(|other| other != policy)
                    })
            })
        {
            return Err(Error::Config("invalid or duplicate agent profile"));
        }
    }
    Ok(())
}

pub(super) fn available<'a>(
    server: &'a Server,
    repo: &Repository,
) -> impl Iterator<Item = &'a AgentProfile> {
    server.agent_profiles.iter().filter(|p| {
        p.repository == repo.id
            && p.owner_epoch == repo.ownership_epoch
            && (p.execution.is_none() || server.auth.as_ref().and_then(|a| a.agent_key()).is_some())
            && p.execution
                .as_ref()
                .is_none_or(|exec| exec.organization_budget.map(|b| b.id) == repo.organization)
    })
}

impl AgentProfile {
    pub(super) fn session_minutes(&self) -> u16 {
        self.execution
            .as_ref()
            .and_then(|e| e.session_minutes)
            .unwrap_or(crate::cells::agents::QUEUE_MINUTES)
    }

    pub(super) async fn ready(&self) -> bool {
        if let Some(exec) = &self.execution
            && !super::worker::installed(exec).await
        {
            return false;
        }
        // Only preflight the reference. The provider gateway owns secret bytes.
        tokio::fs::metadata(&self.credential_file)
            .await
            .is_ok_and(|m| m.is_file() && (1..=4096).contains(&m.len()))
    }

    pub(super) fn digest(&self) -> crate::app::Result<String> {
        let bytes = serde_json::to_vec(&(
            "ask-sources/v1",
            "pi@1.4.0",
            self.provider.endpoint(),
            TOOLS,
            self,
        ))?;
        let mut hash = blake3::Hasher::new();
        hash.update(&bytes);
        if self.execution.is_some() {
            hash.update(super::worker::SCRIPT.as_bytes());
            hash.update(super::worker::LOCK);
            if self.execution.as_ref().is_some_and(|e| e.browser_preview) {
                hash.update(include_bytes!("preview.rs"));
                hash.update(include_bytes!("../../cells/agents/preview.cjs"));
            }
            hash.update(include_bytes!("gateway.rs"));
            hash.update(include_bytes!("providers.rs"));
            hash.update(include_bytes!("streaming.rs"));
            hash.update(include_bytes!("disclosure.rs"));
            hash.update(include_bytes!("tools.rs"));
            hash.update(include_bytes!("excerpt.rs"));
            hash.update(include_bytes!("attachment.rs"));
            hash.update(include_bytes!("workspace.rs"));
            hash.update(include_bytes!("payload.rs"));
            if self
                .execution
                .as_ref()
                .is_some_and(|e| e.sandbox_catalog.is_some())
            {
                hash.update(include_bytes!("../../cells/agents/guest.py"));
            }
        }
        Ok(hash.finalize().to_string())
    }

    pub(super) fn capabilities(&self) -> AgentProfileView {
        let command_seconds = self
            .execution
            .as_ref()
            .and_then(crate::AgentExecution::command_seconds);
        let shared = self.execution.as_ref().and_then(|e| e.organization_budget);
        AgentProfileView {
            id: self.id.clone(),
            model: self.provider.model().into(),
            destination: self.provider.endpoint().into(),
            retention: self.retention.clone(),
            tools: TOOLS
                .into_iter()
                .chain(self.execution.as_ref().map(|_| "ask_user"))
                .chain(
                    [
                        "list_files",
                        "read_workspace",
                        "edit_files",
                        "propose_changes",
                    ]
                    .into_iter()
                    .filter(|_| self.execution.as_ref().is_some_and(|e| e.review_edits)),
                )
                .chain(
                    command_seconds
                        .into_iter()
                        .flat_map(|_| ["run_command", "import_files"]),
                )
                .map(str::to_owned)
                .collect(),
            model_execution: self.execution.is_some(),
            limits: AgentLimits {
                input_tokens: self.max_input_tokens,
                output_tokens: self.max_output_tokens,
                spend_microusd: self.max_spend_microusd,
                organization_spend_microusd: shared.map(|b| b.spend_microusd),
                organization_actor_spend_microusd: shared.map(|b| b.actor_spend_microusd),
                tool_calls: self.max_tool_calls,
                prompt_bytes: crate::cells::agents::PROMPT_BYTES,
                page_bytes: 32768,
                queued_seconds: u32::from(crate::cells::agents::QUEUE_MINUTES) * 60,
                session_minutes: self.session_minutes(),
                command_seconds,
            },
        }
    }
}
