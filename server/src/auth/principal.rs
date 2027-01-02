use std::sync::Arc;
use uuid::Uuid;

use super::{GitToken, Identity, Session};
use crate::{RepositoryAccess, RepositoryConfig, RepositoryGroup, RepositoryMember};

pub(super) fn group_access(
    claims: &[String],
    grants: &[RepositoryGroup],
) -> Option<RepositoryAccess> {
    grants
        .iter()
        .filter(|grant| claims.binary_search(&grant.group).is_ok())
        .map(|grant| grant.access)
        .max()
}

#[derive(Clone)]
enum Credential {
    Anonymous,
    Local,
    User(Arc<Session>),
    Token(Arc<super::personal_tokens::PersonalToken>),
    S3(Arc<super::s3_keys::S3Key>),
    Git(Arc<GitToken>),
    Automation(Arc<super::automation::Credential>),
    Deploy(Arc<super::deploy_tokens::Credential>),
    // A receive grant owns a repository whose push queue holds principals.
    // Check Send + Sync at construction to break that cycle for every handler.
    Import(Arc<dyn std::borrow::Borrow<crate::git_import::ReceiveGrant> + Send + Sync>),
    AutoMerge(Identity),
    TableMaintenance(Identity),
    TableQuery(Identity),
}

#[derive(Clone, Copy)]
struct Grant {
    repository: Uuid,
    access: RepositoryAccess,
    role: RepositoryAccess,
}

#[derive(Clone, Copy)]
enum RepositoryScope {
    Unrestricted,
    Target(Uuid),
    Denied,
}

#[derive(Clone)]
pub(crate) struct Principal {
    credential: Credential,
    grant: Option<Grant>,
    repository_scope: RepositoryScope,
    allow_public_reads: bool,
    public_read: Option<Uuid>,
    repository_owner: Option<Arc<crate::server::http::owner::Admission>>,
}

impl Principal {
    pub(crate) fn with_repository_owner(
        mut self,
        owner: Option<Arc<crate::server::http::owner::Admission>>,
    ) -> Self {
        self.repository_owner = owner;
        self
    }

    pub(crate) fn repository_owner(&self) -> Option<&crate::server::http::owner::Admission> {
        self.repository_owner.as_deref()
    }

    pub(crate) fn anonymous() -> Self {
        Self {
            credential: Credential::Anonymous,
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn local() -> Self {
        Self {
            credential: Credential::Local,
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(super) fn user(session: Arc<Session>) -> Self {
        Self {
            credential: Credential::User(session),
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(super) fn token(token: Arc<super::personal_tokens::PersonalToken>) -> Self {
        Self {
            credential: Credential::Token(token),
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(super) fn s3_key(key: Arc<super::s3_keys::S3Key>) -> Self {
        Self {
            credential: Credential::S3(key),
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn account_s3_key(&self) -> Option<&super::s3_keys::S3Key> {
        match &self.credential {
            Credential::S3(key) if key.active() => Some(key),
            _ => None,
        }
    }

    /// The personal access token that authenticated this request, if any.
    pub(crate) fn personal_token(&self) -> Option<&super::personal_tokens::PersonalToken> {
        match &self.credential {
            Credential::Token(token) if token.active() => Some(token),
            _ => None,
        }
    }

    /// Whether an interactive browser session made this request. Credential
    /// issuance requires one, so a leaked token cannot mint further tokens.
    pub(crate) fn has_browser_session(&self) -> bool {
        self.user_session().is_some()
    }

    pub(crate) fn download_session(&self) -> Option<[u8; 32]> {
        self.user_session().map(|session| session.session_key)
    }

    pub(super) fn git(token: Arc<GitToken>) -> Self {
        Self {
            credential: Credential::Git(token),
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(super) fn automation(credential: super::automation::Credential) -> Self {
        Self {
            credential: Credential::Automation(Arc::new(credential)),
            grant: None,
            repository_scope: RepositoryScope::Unrestricted,
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn automation_credential(&self) -> Option<&super::automation::Credential> {
        match &self.credential {
            Credential::Automation(credential) => Some(credential),
            _ => None,
        }
    }

    pub(super) fn with_automation_access(
        &self,
        repository: Uuid,
        access: RepositoryAccess,
    ) -> Self {
        Self {
            credential: self.credential.clone(),
            grant: Some(Grant {
                repository,
                access,
                role: access,
            }),
            ..self.clone()
        }
    }

    pub(super) fn deploy(credential: super::deploy_tokens::Credential) -> Self {
        let repository = credential.repository;
        Self {
            credential: Credential::Deploy(Arc::new(credential)),
            grant: Some(Grant {
                repository,
                access: RepositoryAccess::Read,
                role: RepositoryAccess::Read,
            }),
            repository_scope: RepositoryScope::Target(repository),
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn deploy_credential(&self) -> Option<&super::deploy_tokens::Credential> {
        match &self.credential {
            Credential::Deploy(credential) => Some(credential),
            _ => None,
        }
    }

    pub(crate) fn import(grant: Arc<crate::git_import::ReceiveGrant>) -> Self {
        let repository = grant.repository.id;
        Self {
            credential: Credential::Import(grant),
            grant: Some(Grant {
                repository,
                access: RepositoryAccess::Write,
                role: RepositoryAccess::Write,
            }),
            repository_scope: RepositoryScope::Target(repository),
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn import_grant(&self) -> Option<&crate::git_import::ReceiveGrant> {
        match &self.credential {
            Credential::Import(grant) => Some(grant.as_ref().borrow()),
            _ => None,
        }
    }

    pub(crate) fn auto_merge(repository: Uuid, actor: Identity) -> Self {
        Self {
            credential: Credential::AutoMerge(actor),
            grant: None,
            repository_scope: RepositoryScope::Target(repository),
            allow_public_reads: false,
            public_read: None,
            repository_owner: None,
        }
    }

    pub(crate) fn table_maintenance(repository: Uuid, actor: Identity) -> Self {
        Self {
            credential: Credential::TableMaintenance(actor),
            ..Self::anonymous().scoped_to_repository(Some(repository))
        }
    }

    pub(crate) fn table_query(repository: Uuid, actor: Identity) -> Self {
        Self {
            credential: Credential::TableQuery(actor),
            ..Self::anonymous().scoped_to_repository(Some(repository))
        }
    }

    pub(crate) fn is_table_query(&self) -> bool {
        matches!(self.credential, Credential::TableQuery(_))
    }

    // Peer scans only get Read. Preserve the durable role solely for deciding
    // whether they need a separate compute grant.
    pub(crate) fn table_query_admin(&self, repository: Uuid) -> bool {
        (self.has_browser_session() && self.can_admin(repository))
            || (self.is_table_query()
                && self.can_read(repository)
                && self
                    .grant
                    .is_some_and(|grant| grant.role == RepositoryAccess::Admin))
    }

    pub(crate) fn is_persisted_actor(&self) -> bool {
        matches!(
            self.credential,
            Credential::AutoMerge(_) | Credential::TableMaintenance(_) | Credential::TableQuery(_)
        )
    }

    pub(crate) fn is_auto_merge(&self) -> bool {
        matches!(self.credential, Credential::AutoMerge(_))
    }

    pub(crate) fn is_local(&self) -> bool {
        matches!(self.credential, Credential::Local)
    }

    pub(crate) fn allow_public_reads(&mut self) {
        self.allow_public_reads = self.is_anonymous() || self.is_user();
    }

    pub(crate) fn permits_public_reads(&self) -> bool {
        self.allow_public_reads
    }

    pub(crate) fn without_public_reads(mut self) -> Self {
        self.allow_public_reads = false;
        self.public_read = None;
        self
    }

    pub(crate) fn with_public_visibility(mut self, repository: Uuid, public: bool) -> Self {
        self.public_read = (self.allow_public_reads && public).then_some(repository);
        self
    }

    /// Whether the repository is public to a principal that allowed public
    /// reads before its membership was resolved.
    pub(crate) fn reads_public(&self, repository: Uuid) -> bool {
        self.public_read == Some(repository)
    }

    pub(crate) fn is_public_reader(&self, repository: Uuid) -> bool {
        self.public_read == Some(repository) && self.grant.is_none()
    }

    pub(crate) fn member_identity(&self, repository: Uuid) -> Option<Identity> {
        (!self.is_public_reader(repository))
            .then(|| self.identity())
            .flatten()
    }

    /// Restrict repository access; an absent identity denies all repository access.
    #[must_use]
    pub(crate) fn scoped_to_repository(mut self, repository: Option<Uuid>) -> Self {
        // Current grants may refresh during a request. They cannot widen its
        // admitted target, including the otherwise unrestricted local principal.
        self.repository_scope = match (self.repository_scope, repository) {
            (RepositoryScope::Unrestricted, Some(target)) => RepositoryScope::Target(target),
            (RepositoryScope::Target(current), Some(target)) if current == target => {
                RepositoryScope::Target(current)
            }
            _ => RepositoryScope::Denied,
        };
        self
    }

    pub(crate) fn related_read(&self, origin: Uuid, related: Uuid) -> Option<Self> {
        Some(
            self.related_catalog(origin)?
                .scoped_to_repository(Some(related)),
        )
    }

    // Only publication can exchange an opted-in Git credential for the
    // issuing account's live grant on a specific issue repository.
    pub(crate) fn related_issue_writer(&self, origin: Uuid, related: Uuid) -> Option<Self> {
        if !self.can_write(origin) {
            return None;
        }
        match &self.credential {
            Credential::Git(token) if token.close_related_issues && token.active() => Some(
                Self::user(Arc::clone(&token.session))
                    .scoped_to_repository(Some(related))
                    .with_repository_owner(self.repository_owner.clone()),
            ),
            Credential::AutoMerge(actor) => Some(
                Self::auto_merge(related, actor.clone())
                    .with_repository_owner(self.repository_owner.clone()),
            ),
            _ => self.related_read(origin, related),
        }
    }

    pub(crate) fn related_catalog(&self, origin: Uuid) -> Option<Self> {
        if !self.can_read(origin) {
            return None;
        }
        // Resolve an independent grant from the browser credential. A Git
        // token or worker scoped to the origin cannot read another repository.
        let related = if let Some(session) = self.user_session() {
            Some(Self::user(Arc::clone(session)))
        } else if let Credential::Token(token) = &self.credential {
            Some(Self::token(Arc::clone(token)))
        } else if let Credential::S3(key) = &self.credential {
            Some(Self::s3_key(Arc::clone(key)))
        } else if self.is_local() {
            Some(Self::local())
        } else {
            None
        }?;
        Some(related.with_repository_owner(self.repository_owner.clone()))
    }

    /// Whether a human account is acting, through a browser session or one
    /// of its own personal access tokens or S3 access keys.
    pub(crate) fn is_user(&self) -> bool {
        self.user_session().is_some()
            || self.personal_token().is_some()
            || matches!(&self.credential, Credential::S3(key) if key.active())
    }

    pub(crate) fn is_git(&self) -> bool {
        matches!(
            self.credential,
            Credential::Git(_) | Credential::Deploy(_) | Credential::Automation(_)
        )
    }

    pub(super) fn is_service(&self) -> bool {
        matches!(
            self.credential,
            Credential::Deploy(_) | Credential::Automation(_) | Credential::Import(_)
        )
    }

    pub(crate) fn is_anonymous(&self) -> bool {
        matches!(self.credential, Credential::Anonymous)
    }

    pub(super) fn tenant_sign_in(&self) -> Option<uuid::Uuid> {
        match &self.credential {
            Credential::Git(token) if token.active() => Some(token.session.sign_in_id),
            _ => self.user_session().map(|session| session.sign_in_id),
        }
    }

    pub(super) fn user_session(&self) -> Option<&Arc<Session>> {
        match &self.credential {
            Credential::User(session) if session.active() => Some(session),
            _ => None,
        }
    }

    pub(crate) fn github_login(&self) -> Option<&str> {
        self.user_session()?.github_login.as_deref()
    }

    /// Whether a new request could still present this credential.
    ///
    /// A push can outlast the check that admitted it, so it asks again before it
    /// commits. Automation, deploy and import credentials and the accounts of
    /// background jobs are absent here, because every membership read checks them.
    pub(crate) async fn is_admitted(&self, server: &crate::server::Server) -> bool {
        let Some(auth) = &server.auth else {
            return true;
        };
        match &self.credential {
            Credential::User(session) => auth.verified_account_revision(session).await.is_some(),
            Credential::Git(token) => auth.load_git_token(token.key).await.is_some(),
            Credential::Token(token) => auth.is_personal_token_live(token).await,
            Credential::S3(key) => {
                let id = key.access_key_id();
                key.is_fresh() || matches!(auth.s3_credential(id).await, Ok(Some(_)))
            }
            Credential::Anonymous
            | Credential::Local
            | Credential::Automation(_)
            | Credential::Deploy(_)
            | Credential::Import(_)
            | Credential::AutoMerge(_)
            | Credential::TableMaintenance(_)
            | Credential::TableQuery(_) => true,
        }
    }

    pub(crate) fn authenticated(&self) -> bool {
        match &self.credential {
            Credential::Anonymous => false,
            Credential::Local
            | Credential::Import(_)
            | Credential::AutoMerge(_)
            | Credential::TableMaintenance(_)
            | Credential::TableQuery(_) => true,
            Credential::User(session) => session.active(),
            Credential::Token(token) => token.active(),
            Credential::S3(key) => key.active(),
            Credential::Git(token) => token.active(),
            Credential::Automation(credential) => credential.active(),
            Credential::Deploy(credential) => {
                super::now_epoch().is_ok_and(|now| now < credential.expires_at)
            }
        }
    }

    pub(crate) fn identity(&self) -> Option<Identity> {
        match &self.credential {
            Credential::User(session) if session.active() => Some(session.identity.clone()),
            Credential::Token(token) if token.active() => Some(token.identity().clone()),
            Credential::S3(key) if key.active() => Some(key.identity().clone()),
            Credential::Git(token) if token.active() => Some(token.session.identity.clone()),
            Credential::Automation(credential) if credential.active() => {
                Some(credential.identity())
            }
            Credential::AutoMerge(actor)
            | Credential::TableMaintenance(actor)
            | Credential::TableQuery(actor) => Some(actor.clone()),
            Credential::Import(_) => Some(Identity {
                issuer: "urn:crab:git-import".into(),
                subject: "import-worker".into(),
                name: "Git import worker".into(),
            }),
            Credential::Local => Some(Identity {
                issuer: "urn:crab:local".into(),
                subject: "operator".into(),
                name: "Local operator".into(),
            }),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_membership(
        &self,
        repository: Uuid,
        config: &RepositoryConfig,
        issuer: &str,
        organization_access: Option<RepositoryAccess>,
    ) -> Self {
        self.with_catalog_membership(repository, config, issuer, organization_access, false, None)
    }

    pub(crate) fn with_catalog_membership(
        &self,
        repository: Uuid,
        config: &RepositoryConfig,
        issuer: &str,
        organization_access: Option<RepositoryAccess>,
        renamed: bool,
        fork_owner: Option<&crate::catalog::MembershipActor>,
    ) -> Self {
        let account = match &self.credential {
            // Deploy credentials are checked against the repository's Cell
            // on each transport request. Catalog refresh cannot widen their UUID scope.
            Credential::Local | Credential::Deploy(_) => return self.clone(),
            Credential::User(session) if session.active() => Some((
                &session.identity,
                session.groups.as_slice(),
                RepositoryAccess::Admin,
            )),
            // Tokens never carry provider group evidence. Without `repo`
            // scope they hold no member grant and read only public data.
            Credential::Token(token) if token.active() => token
                .ceiling()
                .map(|ceiling| (token.identity(), &[][..], ceiling)),
            // S3 keys carry no provider group evidence either; their scope
            // caps the account's current role.
            Credential::S3(key) if key.active() => Some((key.identity(), &[][..], key.ceiling())),
            Credential::Git(token)
                if token.active()
                    && token.repository_id == repository
                    && token.owner == config.owner
                    // The current catalog can attest to a rename of this UUID.
                    // The issuance address alone cannot establish that identity.
                    && (token.repository == config.name || renamed)
                    && token.session.active() =>
            {
                Some((
                    &token.session.identity,
                    token.session.groups.as_slice(),
                    token.access,
                ))
            }
            Credential::TableQuery(actor) => Some((actor, &[][..], RepositoryAccess::Read)),
            // A background job can outlive the scheduling session. Only
            // current durable repository and organization grants qualify it.
            Credential::AutoMerge(actor) | Credential::TableMaintenance(actor) => {
                Some((actor, &[][..], RepositoryAccess::Write))
            }
            _ => None,
        };
        let grant = account.and_then(|(identity, groups, ceiling)| {
            if identity.issuer != issuer {
                return None;
            }
            let owns_fork = fork_owner.is_some_and(|owner| {
                owner.issuer == identity.issuer && owner.subject == identity.subject
            });
            let individual = if fork_owner.is_none() || owns_fork {
                RepositoryMember::access_for(&config.members, &identity.subject)
            } else {
                None
            };
            let group = group_access(groups, &config.groups);
            individual
                .into_iter()
                .chain(group)
                .chain(organization_access)
                .max()
                // Every publication revalidation must preserve the durable
                // administrator grant that authorized the schedule.
                .filter(|role| {
                    !matches!(self.credential, Credential::TableMaintenance(_))
                        || *role == RepositoryAccess::Admin
                })
                .map(|role| {
                    // The fork owner needs upstream access before getting
                    // write access to their own copy. Keep Git token ceilings.
                    let role = if owns_fork {
                        role.max(RepositoryAccess::Write)
                    } else {
                        role
                    };
                    Grant {
                        repository,
                        role,
                        access: role.min(ceiling),
                    }
                })
        });
        Self {
            grant,
            public_read: None,
            ..self.clone()
        }
    }

    fn access(&self, repository: Uuid) -> Option<RepositoryAccess> {
        match self.repository_scope {
            RepositoryScope::Denied => return None,
            RepositoryScope::Target(target) if target != repository => return None,
            _ => (),
        }
        if self.is_local() {
            return Some(RepositoryAccess::Admin);
        }
        // Credentials can expire or be revoked after admission. A grant remains
        // tied to its stable repository ID, never a reused route or cached config.
        self.grant
            .filter(|grant| grant.repository == repository && self.authenticated())
            .map(|grant| grant.access)
            .or_else(|| {
                (self.public_read == Some(repository) && (self.is_anonymous() || self.is_user()))
                    .then_some(RepositoryAccess::Read)
            })
    }

    pub(crate) fn write_role(&self, repository: Uuid) -> Option<RepositoryAccess> {
        // A write-scoped Git token preserves the account role for rulesets
        // without gaining access to repository administration endpoints.
        // Automation pushes participate in protection without human role bypass.
        if !self.can_write(repository) || self.automation_credential().is_some() {
            return None;
        }
        if self.is_local() {
            return Some(RepositoryAccess::Admin);
        }
        self.grant.map(|grant| grant.role)
    }

    pub(crate) fn can_read(&self, repository: Uuid) -> bool {
        self.access(repository).is_some()
    }

    pub(crate) fn can_triage(&self, repository: Uuid) -> bool {
        self.access(repository)
            .is_some_and(|access| access >= RepositoryAccess::Triage)
    }

    pub(crate) fn can_moderate(&self, repository: Uuid) -> bool {
        self.access(repository)
            .is_some_and(|access| access >= RepositoryAccess::Moderate)
    }

    pub(crate) fn can_write(&self, repository: Uuid) -> bool {
        self.access(repository)
            .is_some_and(|access| access >= RepositoryAccess::Write)
    }

    pub(crate) fn can_maintain(&self, repository: Uuid) -> bool {
        self.access(repository)
            .is_some_and(|access| access >= RepositoryAccess::Maintain)
    }

    pub(crate) fn can_admin(&self, repository: Uuid) -> bool {
        self.access(repository) == Some(RepositoryAccess::Admin)
    }
}

#[cfg(test)]
#[path = "principal_tests.rs"]
mod tests;
