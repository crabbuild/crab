use super::*;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Create {
        id: Uuid,
        name: String,
        template: String,
    },
    Edit {
        project: Uuid,
        version: u64,
        definition: planning::Definition,
        archived: bool,
    },
    ColumnLimit {
        project: Uuid,
        version: u64,
        column: planning::grouping::ColumnLimit,
    },
    ReorderViews {
        project: Uuid,
        version: u64,
        order: Vec<Uuid>,
    },
    SetAccess {
        project: Uuid,
        version: u64,
        target: AccessTarget,
        #[serde(deserialize_with = "Option::<AccessRole>::deserialize")]
        role: Option<AccessRole>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_version: Option<u64>,
    },
    LinkTeam {
        project: Uuid,
        version: u64,
        team: Uuid,
    },
    LinkRepository {
        project: Uuid,
        version: u64,
        repository: Uuid,
    },
    SetDefaultRepository {
        project: Uuid,
        version: u64,
        #[serde(deserialize_with = "Option::<Uuid>::deserialize")]
        repository: Option<Uuid>,
    },
    SetDefaultAccess {
        version: u64,
        role: AccessRole,
        scope: String,
    },
    Planning {
        project: Uuid,
        version: u64,
        properties: Properties,
    },
    Repository {
        project: Uuid,
        version: u64,
        repository: Uuid,
        linked: bool,
    },
    Item {
        project: Uuid,
        version: u64,
        repository: Option<Uuid>,
        item: planning::Item,
    },
    BulkFields {
        project: Uuid,
        items: Vec<ledger::bulk::Edit>,
    },
    CreateIssue {
        project: Uuid,
        repository: Uuid,
        item: planning::Item,
        type_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_version: Option<u64>,
    },
    Remove {
        project: Uuid,
        version: u64,
        item: Uuid,
    },
}

impl Command {
    pub(super) fn project(&self) -> Option<Uuid> {
        match self {
            Self::Create { .. } | Self::SetDefaultAccess { .. } => None,
            Self::Edit { project, .. }
            | Self::ColumnLimit { project, .. }
            | Self::ReorderViews { project, .. }
            | Self::SetAccess { project, .. }
            | Self::LinkTeam { project, .. }
            | Self::LinkRepository { project, .. }
            | Self::SetDefaultRepository { project, .. }
            | Self::Planning { project, .. }
            | Self::Repository { project, .. }
            | Self::Item { project, .. }
            | Self::BulkFields { project, .. }
            | Self::CreateIssue { project, .. }
            | Self::Remove { project, .. } => Some(*project),
        }
    }

    fn version(&self) -> u64 {
        match self {
            Self::Create { .. } | Self::CreateIssue { .. } | Self::BulkFields { .. } => 0,
            Self::Edit { version, .. }
            | Self::ColumnLimit { version, .. }
            | Self::ReorderViews { version, .. }
            | Self::SetAccess { version, .. }
            | Self::LinkTeam { version, .. }
            | Self::LinkRepository { version, .. }
            | Self::SetDefaultRepository { version, .. }
            | Self::SetDefaultAccess { version, .. }
            | Self::Planning { version, .. }
            | Self::Repository { version, .. }
            | Self::Item { version, .. }
            | Self::Remove { version, .. } => *version,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub actor: AccessActor,
    pub request_id: Uuid,
    pub command: Command,
    pub cancel: bool,
    // Repository access is checked by HTTP, independently of project ownership.
    // It is excluded from the digest so a lost reply can recover after revocation.
    pub source_allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<AttachmentCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_epoch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_outside: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttachmentCheck {
    pub project_version: u64,
    pub already_linked: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Outcome {
    Applied {
        project: Option<Uuid>,
        version: u64,
    },
    Cancelled,
    Rejected {
        reason: String,
    },
    ItemConflict {
        project: Uuid,
        item: Uuid,
        version: u64,
    },
    RequestConflict,
    PendingIssue {
        issue: issue_creation::PendingIssue,
    },
    IssueAlreadyLinked {
        project: Uuid,
        version: u64,
    },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Saved {
    digest: String,
    pub(super) outcome: Outcome,
}

fn digest(input: &Request) -> Result<String> {
    Ok(
        blake3::hash(&serde_json::to_vec(&(input.actor.id(), &input.command))?)
            .to_hex()
            .to_string(),
    )
}

fn key(id: Uuid) -> String {
    format!("organization/projects/v1/submissions/{id}")
}

impl Saved {
    pub(super) fn load(context: &Transaction<'_>, id: Uuid) -> Result<Option<Self>> {
        actor(id)?;
        context.document(&key(id))
    }

    pub(super) fn write(&self, context: &Transaction<'_>, id: Uuid) -> Result<()> {
        context.put_document(&key(id), self)
    }
}

pub(super) fn recover(context: &Transaction<'_>, input: &Request) -> Result<Option<Outcome>> {
    let expected = digest(input)?;
    Ok(Saved::load(context, input.request_id)?.map(|saved| {
        if expected == saved.digest {
            saved.outcome
        } else {
            Outcome::RequestConflict
        }
    }))
}

fn rejected(reason: &str) -> MutationResult<Outcome> {
    MutationResult::Rejected(Outcome::Rejected {
        reason: reason.into(),
    })
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 31;
    type Input = Request;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, input: Request) -> Result<MutationResult<Outcome>> {
        ensure_ready(context)?;
        actor(input.actor.id())?;
        actor(input.request_id)?;
        if let Some(outcome) = recover(context, &input)? {
            return Ok(MutationResult::Success(outcome));
        }
        let outcome = if input.cancel {
            Outcome::Cancelled
        } else {
            match context.apply(|context| apply(context, &input))? {
                MutationResult::Success(outcome) | MutationResult::Rejected(outcome) => outcome,
            }
        };
        Saved {
            digest: digest(&input)?,
            outcome: outcome.clone(),
        }
        .write(context, input.request_id)?;
        Ok(MutationResult::Success(outcome))
    }
}

fn apply(context: &mut Transaction<'_>, input: &Request) -> Result<MutationResult<Outcome>> {
    apply_command(context, input, &input.command, false)
}

pub(super) fn apply_published_issue(
    context: &mut Transaction<'_>,
    input: &Request,
) -> Result<MutationResult<Outcome>> {
    apply_command(context, input, &input.command, true)
}

fn apply_command(
    context: &mut Transaction<'_>,
    input: &Request,
    command: &Command,
    finalizing_issue: bool,
) -> Result<MutationResult<Outcome>> {
    if let Command::SetDefaultAccess {
        version,
        role,
        scope,
    } = command
    {
        return match policy::change(context, input.actor.id(), *version, *role, scope)? {
            Some(version) => Ok(MutationResult::Success(Outcome::Applied {
                project: None,
                version,
            })),
            None => Ok(rejected(
                "The default role or affected Projects changed. Review the current settings before saving.",
            )),
        };
    }
    if let Command::BulkFields { project, items } = command {
        return apply_bulk(context, input, *project, items);
    }
    if let Command::Create { id, name, template } = command {
        let Some(template) = planning::templates()
            .into_iter()
            .find(|candidate| candidate.id == *template)
        else {
            return Ok(rejected("Choose a project template"));
        };
        let mut definition = template.definition;
        definition.name = name.clone();
        definition.is_template = false;
        if id.is_nil() || !definition.valid() {
            return Ok(rejected("Enter a project name of 1–100 characters"));
        }
        if load(context, *id)?.is_some() {
            return Ok(rejected("This project ID is already in use"));
        }
        let count = context.query("SELECT COUNT(*) FROM organization_projects", &[])?;
        if uint(&count.rows[0][0])? >= 200 {
            return Ok(rejected(
                "This organization has reached its 200-project limit",
            ));
        }
        let now = u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("project clock is negative"))?;
        let project = Project {
            id: *id,
            definition,
            properties: Properties {
                status: Status::Planned,
                health: Health::OnTrack,
                lead: Some(input.actor.id()),
                start: None,
                target: None,
            },
            version: 1,
            archived: false,
            created_at: now,
            updated_at: now,
            created_by: input.actor.id(),
            creator_epoch: epoch(context, input.actor.id())?,
            default_repository: None,
            access: Default::default(),
        };
        save(context, &project)?;
        history::append(
            context,
            input,
            &project,
            ledger::Target::Project,
            None,
            Some(history::project_snapshot(&project)),
        )?;
        advance(
            context,
            input.actor.id(),
            Action::ProjectChanged {
                project: project.id,
            },
        )?;
        return Ok(MutationResult::Success(Outcome::Applied {
            project: Some(project.id),
            version: 1,
        }));
    }
    let Some(project_id) = command.project() else {
        return Err(Error::Invalid("project target is missing"));
    };
    let Some(mut project) = load(context, project_id)? else {
        return Ok(rejected("Project not found"));
    };
    if !matches!(
        command,
        Command::Item { .. } | Command::Remove { .. } | Command::CreateIssue { .. }
    ) && project.version != command.version()
    {
        return Ok(rejected(
            "The project changed. Review its current version before saving your draft.",
        ));
    }
    let pending = issue_creation::reservations(context, project_id)?;
    if project.version.saturating_add(pending.len() as u64) >= MAX_VERSION {
        return Ok(rejected("Project version limit reached"));
    }
    if project.archived && !matches!(command, Command::Edit { .. } | Command::SetAccess { .. }) {
        return Ok(rejected("Archived projects are read-only"));
    }
    let mut event_target = ledger::Target::Project;
    let mut before = Some(history::project_snapshot(&project));
    let mut after = None;
    match command {
        Command::Edit {
            definition,
            archived,
            ..
        } => {
            if !issue_creation::can_edit(&pending, *archived, definition) {
                return Ok(rejected(
                    "Finish pending issue creation before removing its status or fields or archiving the Project",
                ));
            }
            let mut definition = definition.clone();
            definition.prune_board_limits();
            if !definition.valid() {
                return Ok(rejected(
                    "Check the project name, workflow, fields and views",
                ));
            }
            // Source title/state predicates require repository-local indexes.
            // Shared views promise only filters owned by this project's Cell.
            if definition.is_template
                || definition
                    .views
                    .iter()
                    .any(|view| !view.query.is_empty() || view.hide_closed)
            {
                return Ok(rejected(
                    "Shared project views support layouts and planning-status filters",
                ));
            }
            let rows = context.query(
                "SELECT data FROM organization_project_items WHERE project=?",
                &[blob(project_id)],
            )?;
            for row in rows.rows {
                let item: Item = serde_json::from_str(&text(&row[0])?)?;
                if !item.item.valid(&definition) {
                    return Ok(rejected(
                        "Existing work uses a removed status or field. Update those items first.",
                    ));
                }
            }
            project.definition = definition;
            project.archived = *archived;
        }
        Command::ColumnLimit { column, .. } => {
            if let Err(reason) = column.apply(&mut project.definition) {
                return Ok(rejected(reason));
            }
        }
        Command::ReorderViews { order, .. } => {
            if !project.definition.reorder_views(order) {
                return Ok(rejected("Include each saved Project view exactly once"));
            }
        }
        Command::SetAccess {
            target,
            role,
            default_version,
            ..
        } => {
            if let Some(reason) = project.access.change(
                context,
                input.actor.id(),
                *target,
                *role,
                *default_version,
                input.eligible_outside,
            )? {
                return Ok(rejected(reason));
            }
        }
        Command::LinkTeam { team, .. } => {
            // The team page only adds Read; keep any role assigned by a
            // Project administrator through Manage access.
            if project.access.has_team(*team) {
                return Ok(MutationResult::Success(Outcome::Applied {
                    project: Some(project_id),
                    version: project.version,
                }));
            }
            if let Some(reason) = project.access.change(
                context,
                input.actor.id(),
                AccessTarget::Team { id: *team },
                Some(AccessRole::Read),
                None,
                None,
            )? {
                return Ok(rejected(reason));
            }
        }
        Command::Planning { properties, .. } => {
            if !properties_valid(context, properties)? {
                return Ok(rejected(
                    "Choose a current organization member and valid start/target dates",
                ));
            }
            event_target = ledger::Target::Properties;
            before = Some(serde_json::to_value(&project.properties)?);
            after = Some(serde_json::to_value(properties)?);
            project.properties = properties.clone();
        }
        Command::SetDefaultRepository { repository, .. } => {
            let previous = project.default_repository;
            let next = if let Some(id) = repository {
                let Some(ownership_epoch) = input
                    .source_epoch
                    .filter(|_| input.source_allowed && !id.is_nil())
                else {
                    return Ok(rejected(
                        "Choose an active repository you can access in this organization",
                    ));
                };
                Some(DefaultRepository {
                    id: *id,
                    ownership_epoch,
                })
            } else {
                None
            };
            if next == previous {
                return Ok(MutationResult::Success(Outcome::Applied {
                    project: Some(project_id),
                    version: project.version,
                }));
            }
            let target = next
                .or(previous)
                .ok_or(Error::Invalid("Default repository target is missing"))?;
            if next.is_some()
                && !link_repository(
                    context,
                    project_id,
                    target.id,
                    &repositories(context, project_id)?,
                )?
            {
                return Ok(rejected("A project can link up to 20 repositories"));
            }
            // History carries one repository target and booleans. Exposing the
            // previous destination could disclose a different private source.
            event_target = ledger::Target::Repository { id: target.id };
            before = Some(serde_json::json!({"default_repository": previous == Some(target)}));
            after = Some(serde_json::json!({"default_repository": next.is_some()}));
            project.default_repository = next;
        }
        Command::Repository { repository, .. } | Command::LinkRepository { repository, .. } => {
            if repository.is_nil() || !input.source_allowed {
                return Ok(rejected(
                    "Repository access is required to change this link",
                ));
            }
            let linked = !matches!(command, Command::Repository { linked: false, .. });
            let linked_repositories = repositories(context, project_id)?;
            if matches!(command, Command::LinkRepository { .. })
                && linked_repositories.contains(repository)
            {
                return Ok(MutationResult::Success(Outcome::Applied {
                    project: Some(project_id),
                    version: project.version,
                }));
            }
            event_target = ledger::Target::Repository { id: *repository };
            before = Some(serde_json::json!({"linked":linked_repositories.contains(repository)}));
            after = Some(serde_json::json!({"linked":linked}));
            if linked {
                if !link_repository(context, project_id, *repository, &linked_repositories)? {
                    return Ok(rejected("A project can link up to 20 repositories"));
                }
            } else {
                if project
                    .default_repository
                    .is_some_and(|default| default.id == *repository)
                {
                    return Ok(rejected(
                        "Clear or change the default repository before unlinking it",
                    ));
                }
                if pending
                    .values()
                    .any(|reservation| reservation.repository == *repository)
                {
                    return Ok(rejected(
                        "Finish pending issue creation before unlinking this repository",
                    ));
                }
                if !context.query("SELECT 1 FROM organization_project_items WHERE project=? AND repository=? LIMIT 1",&[blob(project_id),blob(*repository)])?.rows.is_empty() {return Ok(rejected("Remove this repository's project items before unlinking it"));}
                context.query("DELETE FROM organization_project_repositories WHERE project=? AND repository=?",&[blob(project_id),blob(*repository)])?;
            }
        }
        Command::Item {
            repository,
            item: next,
            version,
            ..
        } => {
            if pending.contains_key(&next.id) {
                return Ok(rejected("This item has a pending issue submission"));
            }
            if !next.valid(&project.definition) || repository.is_some() != next.subject.is_some() {
                return Ok(rejected("Check the work item and its repository"));
            }
            if let Some(repository) = repository
                && (!input.source_allowed
                    || !repositories(context, project_id)?.contains(repository))
            {
                return Ok(rejected("Choose accessible work from a linked repository"));
            }
            let old = item(context, project_id, next.id)?;
            let current = ledger::item_version(context, project_id, next.id)?;
            if old.is_some() && current == 0 {
                return Err(Error::Invalid("stored project item has no revision"));
            }
            if *version != current || old.is_none() && *version != 0 {
                return Ok(MutationResult::Rejected(Outcome::ItemConflict {
                    project: project_id,
                    item: next.id,
                    version: current,
                }));
            }
            // Only the durable source receipt can attach an issue to an
            // existing draft. Ordinary edits keep their original source.
            if old.as_ref().is_some_and(|old| {
                (old.repository != *repository || old.item.subject != next.subject)
                    && !(finalizing_issue && old.repository.is_none() && old.item.subject.is_none())
            }) {
                return Ok(rejected(
                    "An existing project item's source cannot be replaced",
                ));
            }
            if *version == 0
                && next.subject.is_some_and(|subject| {
                    subject.kind == crate::cells::repository::collaboration::SubjectKind::Issue
                })
                && let Some(check) = &input.attachment
            {
                // A placement could have been added through an older address
                // after the coordinator sampled the Project. A stale check
                // must roll back without saving a terminal request outcome.
                if check.project_version != project.version {
                    return Err(Error::StaleSearch);
                }
                if check.already_linked {
                    return Ok(MutationResult::Rejected(Outcome::IssueAlreadyLinked {
                        project: project_id,
                        version: project.version,
                    }));
                }
            }
            if old.is_none() && !issue_creation::has_room(context, project_id, &pending)? {
                return Ok(rejected("This project has reached its 5,000-item limit"));
            }
            let (kind, number) = match next.subject {
                Some(subject) => (
                    SqlValue::Integer(
                        if subject.kind
                            == crate::cells::repository::collaboration::SubjectKind::Issue
                        {
                            0
                        } else {
                            1
                        },
                    ),
                    integer(subject.number)?,
                ),
                None => (SqlValue::Null, SqlValue::Null),
            };
            let repository_value = repository.map(blob).unwrap_or(SqlValue::Null);
            if next.subject.is_some() && !context.query("SELECT 1 FROM organization_project_items WHERE project=? AND repository=? AND kind=? AND number=? AND id!=?",&[blob(project_id),repository_value.clone(),kind.clone(),number.clone(),blob(next.id)])?.rows.is_empty() {return Ok(rejected("This work is already in the project"));}
            // A no-op selection still participates in every permission and
            // revision check above. It produces no history or new revision.
            if matches!(input.command, Command::BulkFields { .. })
                && old.as_ref().is_some_and(|saved| &saved.item == next)
            {
                return Ok(MutationResult::Success(Outcome::Applied {
                    project: Some(project_id),
                    version: project.version,
                }));
            }
            let data = Item {
                repository: *repository,
                item: next.clone(),
            };
            context.query("INSERT INTO organization_project_items(project,id,repository,kind,number,status,data) VALUES(?,?,?,?,?,?,?) ON CONFLICT(project,id) DO UPDATE SET repository=excluded.repository,kind=excluded.kind,number=excluded.number,status=excluded.status,data=excluded.data",&[blob(project_id),blob(next.id),repository_value,kind,number,SqlValue::Text(next.status.clone()),SqlValue::Text(serde_json::to_string(&data)?)])?;
            ledger::advance_item(context, project_id, next.id)?;
            event_target = ledger::Target::Item {
                id: next.id,
                source: repository.and_then(|repository| {
                    next.subject.map(|subject| ledger::Source {
                        repository,
                        subject,
                    })
                }),
            };
            before = old
                .as_ref()
                .map(|old| history::item_snapshot(&old.item))
                .transpose()?;
            after = Some(history::item_snapshot(next)?);
        }
        Command::CreateIssue { .. } => {
            return issue_creation::reserve(context, input, &project, pending);
        }
        Command::Remove {
            item: id, version, ..
        } => {
            if pending.contains_key(id) {
                return Ok(rejected("This item has a pending issue submission"));
            }
            let old = item(context, project_id, *id)?;
            let current = ledger::item_version(context, project_id, *id)?;
            let Some(old) = old.filter(|_| current == *version) else {
                return Ok(MutationResult::Rejected(Outcome::ItemConflict {
                    project: project_id,
                    item: *id,
                    version: current,
                }));
            };
            context.query(
                "DELETE FROM organization_project_items WHERE project=? AND id=?",
                &[blob(project_id), blob(*id)],
            )?;
            ledger::advance_item(context, project_id, *id)?;
            event_target = ledger::Target::Item {
                id: *id,
                source: old.repository.and_then(|repository| {
                    old.item.subject.map(|subject| ledger::Source {
                        repository,
                        subject,
                    })
                }),
            };
            before = Some(history::item_snapshot(&old.item)?);
        }
        Command::Create { .. } | Command::BulkFields { .. } | Command::SetDefaultAccess { .. } => {
            return Err(Error::Invalid("project create reached item dispatch"));
        }
    }
    project.version += 1;
    project.updated_at = project.updated_at.max(
        u64::try_from(context.now_ms()).map_err(|_| Error::Invalid("project clock is negative"))?,
    );
    save(context, &project)?;
    if matches!(event_target, ledger::Target::Project) {
        after = Some(history::project_snapshot(&project));
    }
    history::append(context, input, &project, event_target, before, after)?;
    advance(
        context,
        input.actor.id(),
        Action::ProjectChanged {
            project: project_id,
        },
    )?;
    Ok(MutationResult::Success(Outcome::Applied {
        project: Some(project_id),
        version: project.version,
    }))
}

fn link_repository(
    context: &Transaction<'_>,
    project: Uuid,
    repository: Uuid,
    links: &[Uuid],
) -> Result<bool> {
    if links.contains(&repository) {
        return Ok(true);
    }
    if links.len() >= MAX_REPOSITORIES {
        return Ok(false);
    }
    context.query(
        "INSERT INTO organization_project_repositories(project,repository) VALUES(?,?)",
        &[blob(project), blob(repository)],
    )?;
    Ok(true)
}

fn apply_bulk(
    context: &mut Transaction<'_>,
    input: &Request,
    project: Uuid,
    edits: &[ledger::bulk::Edit],
) -> Result<MutationResult<Outcome>> {
    if !ledger::bulk::valid(edits) {
        return Ok(rejected("Select up to 50 distinct Project items"));
    }
    if !input.source_allowed {
        return Ok(rejected("Select Project items with accessible work"));
    }
    let Some(saved) = load(context, project)? else {
        return Ok(rejected("Project not found"));
    };
    let mut version = saved.version;
    for edit in edits {
        let Some(entry) = item(context, project, edit.item)? else {
            return Ok(MutationResult::Rejected(Outcome::ItemConflict {
                project,
                item: edit.item,
                version: ledger::item_version(context, project, edit.item)?,
            }));
        };
        let mut item = entry.item;
        if !edit.change.update(&mut item, &saved.definition) {
            return Ok(rejected("The selected Project field is unavailable"));
        }
        let command = Command::Item {
            project,
            version: edit.version,
            repository: entry.repository,
            item,
        };
        match apply_command(context, input, &command, false)? {
            MutationResult::Success(Outcome::Applied { version: next, .. }) => version = next,
            outcome => return Ok(outcome),
        }
    }
    Ok(MutationResult::Success(Outcome::Applied {
        project: Some(project),
        version,
    }))
}
