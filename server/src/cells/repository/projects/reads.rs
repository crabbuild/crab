use super::super::{
    collaboration::{SubjectState, dependencies},
    issues::issue_type,
    settings,
};
use super::*;

pub(crate) struct WorkSummaries;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkQuery {
    pub subjects: Vec<Subject>,
    pub default_ref: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_issue_type: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IssueTypeField {
    pub selection: Option<issue_type::Selection>,
    pub editable_version: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkDetails {
    pub work: SubjectSummary,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<IssueTypeField>,
    pub assignees: Vec<super::super::assignments::Assignee>,
    pub progress: Option<hierarchy::Progress>,
    pub parent: Option<SubjectSummary>,
    pub links: Vec<SubjectSummary>,
    pub more_links: bool,
}

fn work_details(
    context: &mut Transaction<'_>,
    subject: Subject,
    assignees: Vec<super::super::assignments::Assignee>,
    default_ref: &str,
    issue_type_writable: Option<bool>,
) -> Result<Option<WorkDetails>> {
    let Some(work) = subject.summary(context)? else {
        return Ok(None);
    };
    let blocked = dependencies::blocked(
        context,
        subject.number,
        subject.kind == SubjectKind::Issue && work.state == SubjectState::Open,
    )?;
    let (progress, parent) = if subject.kind == SubjectKind::Issue {
        (
            Some(hierarchy::progress(context, subject.number)?),
            hierarchy::parent(context, subject.number)?
                .0
                .map(|number| {
                    Subject {
                        kind: SubjectKind::Issue,
                        number,
                    }
                    .summary(context)
                })
                .transpose()?
                .flatten(),
        )
    } else {
        (None, None)
    };
    let issue_type = issue_type_writable
        .filter(|_| subject.kind == SubjectKind::Issue)
        .map(|writable| {
            let assignment = issue_type::load(context, subject.number)?;
            Ok::<_, Error>(IssueTypeField {
                selection: assignment.selection,
                editable_version: writable.then_some(assignment.version),
            })
        })
        .transpose()?;
    let page = super::super::collaboration::links::ListLinks::execute(
        context,
        super::super::collaboration::links::Query {
            subject,
            before: None,
            limit: 3,
            default_ref: default_ref.into(),
        },
    )?
    .ok_or(Error::Invalid("project links source is missing"))?;
    Ok(Some(WorkDetails {
        work,
        blocked,
        issue_type,
        assignees,
        progress,
        parent,
        links: page.items.into_iter().map(|item| item.work).collect(),
        more_links: page.next.is_some(),
    }))
}

impl Read for WorkSummaries {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 397;
    type Input = WorkQuery;
    type Output = Vec<Option<WorkDetails>>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if input.subjects.len() > 50 {
            return Err(Error::Invalid("work lookup is limited to 50 subjects"));
        }
        preparation::ensure_ready(context)?;
        let issue_type_writable = input
            .include_issue_type
            .then(|| settings::archived(context).map(|archived| !archived))
            .transpose()?;
        input
            .subjects
            .into_iter()
            .map(|subject| {
                validate_number(subject.number)?;
                let table = match subject.kind {
                    SubjectKind::Issue => "repository_issues",
                    SubjectKind::Pull => "repository_pulls",
                };
                let rows = context.query(
                    &format!("SELECT assignees FROM {table} WHERE number=?"),
                    &[integer(subject.number)?],
                )?;
                let Some(row) = rows.rows.first() else {
                    return Ok(None);
                };
                let assignees = match &row[0] {
                    SqlValue::Blob(bytes) => super::super::assignments::decode(bytes)?,
                    _ => return Err(Error::Invalid("project source assignments are invalid")),
                };
                work_details(
                    context,
                    subject,
                    assignees,
                    &input.default_ref,
                    issue_type_writable,
                )
            })
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectQuery {
    pub after: Option<Uuid>,
    pub archived: bool,
    pub templates: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectPage {
    pub items: Vec<Project>,
    pub next: Option<Uuid>,
}

pub(crate) struct ListProjects;

impl Read for ListProjects {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 391;
    type Input = ProjectQuery;
    type Output = ProjectPage;

    fn execute(context: &mut Transaction<'_>, input: ProjectQuery) -> Result<Self::Output> {
        preparation::ensure_ready(context)?;
        let rows=context.query("SELECT data FROM repository_projects WHERE archived=? AND (?=0 OR is_template=1) AND id>? ORDER BY id LIMIT 21",&[SqlValue::Integer(i64::from(input.archived)),SqlValue::Integer(i64::from(input.templates)),id(input.after.unwrap_or_default())])?;
        let mut items = rows
            .rows
            .iter()
            .map(|row| Ok(serde_json::from_str::<Project>(&result_text(row, 0)?)?))
            .collect::<Result<Vec<_>>>()?;
        let more = items.len() > 20;
        items.truncate(20);
        Ok(ProjectPage {
            next: if more {
                items.last().map(|p| p.id)
            } else {
                None
            },
            items,
        })
    }
}

pub(crate) struct GetProject;

impl Read for GetProject {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 392;
    type Input = Uuid;
    type Output = Option<Project>;

    fn execute(context: &mut Transaction<'_>, input: Uuid) -> Result<Self::Output> {
        preparation::ensure_ready(context)?;
        load(context, input)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemQuery {
    pub project: Uuid,
    pub item: Option<Uuid>,
    pub after: Option<Uuid>,
    pub revision: Option<u64>,
    pub query: String,
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    pub hide_closed: bool,
    pub default_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<issue_type::search::Scope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    pub version: u64,
    pub item: Item,
    pub work: Option<SubjectSummary>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<IssueTypeField>,
    pub assignees: Vec<super::super::assignments::Assignee>,
    pub progress: Option<hierarchy::Progress>,
    pub parent: Option<SubjectSummary>,
    pub links: Vec<SubjectSummary>,
    pub more_links: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemPage {
    pub project: Project,
    pub revision: u64,
    pub items: Vec<Row>,
    pub next: Option<Uuid>,
    pub counts: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_counts: Option<BTreeMap<String, u64>>,
    pub total: u64,
}

pub(crate) struct Items;

impl Read for Items {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 393;
    type Input = ItemQuery;
    type Output = Option<ItemPage>;

    fn execute(context: &mut Transaction<'_>, input: ItemQuery) -> Result<Self::Output> {
        preparation::ensure_ready(context)?;
        if !text_valid(&input.query, 256, false) {
            return Err(Error::Invalid("invalid project filter"));
        }
        if input
            .priority
            .is_some_and(|priority| priority > MAX_PRIORITY)
        {
            return Err(Error::Invalid("invalid project priority filter"));
        }
        let Some(project) = load(context, input.project)? else {
            return Ok(None);
        };
        let group_by_type = input.group_by == Some(GroupBy::IssueType);
        let show_issue_type = group_by_type
            || project
                .definition
                .views
                .iter()
                .any(|view| view.show_issue_type);
        let issue_type_writable = show_issue_type
            .then(|| settings::archived(context).map(|archived| !archived))
            .transpose()?;
        if input
            .status
            .as_ref()
            .is_some_and(|s| !project.definition.statuses.contains(s))
        {
            return Err(Error::Invalid("unknown project workflow status"));
        }
        let revision = revision(context)?;
        if input.after.is_some() && input.revision != Some(revision) {
            return Err(Error::StaleSearch);
        }
        if group_by_type && input.issue_type.is_none() {
            return Err(Error::Invalid(
                "Project issue type grouping needs a repository scope",
            ));
        }
        let (join, mut args) = input
            .issue_type
            .as_ref()
            .map(|scope| scope.join(context))
            .transpose()?
            .unwrap_or_default();
        let mut predicate = format!(
            "FROM repository_project_items p LEFT JOIN repository_issues i ON p.kind=0 AND p.number=i.number LEFT JOIN repository_pulls r ON p.kind=1 AND p.number=r.number {join} WHERE p.project=? AND (? IS NULL OR p.id=?) AND (? IS NULL OR p.status=?) AND (?=0 OR COALESCE(i.state,r.state,0)=0) AND instr(lower(COALESCE(i.title,r.title,json_extract(p.data,'$.title'))),lower(?))>0"
        );
        args.extend([
            id(project.id),
            input.item.map(id).unwrap_or(SqlValue::Null),
            input.item.map(id).unwrap_or(SqlValue::Null),
            input
                .status
                .clone()
                .map(SqlValue::Text)
                .unwrap_or(SqlValue::Null),
            input
                .status
                .clone()
                .map(SqlValue::Text)
                .unwrap_or(SqlValue::Null),
            SqlValue::Integer(i64::from(input.hide_closed)),
            SqlValue::Text(input.query),
        ]);
        if let Some(priority) = input.priority {
            predicate.push_str(" AND json_extract(p.data,'$.priority')=?");
            args.push(SqlValue::Integer(i64::from(priority)));
        }
        if let Some(scope) = input.issue_type {
            let (condition, value) = scope.filter();
            predicate.push_str(&format!(" AND ({condition})"));
            args.extend(value);
        }
        let count = context.query(
            &format!("SELECT p.status,COUNT(*) {predicate} GROUP BY p.status"),
            &args,
        )?;
        let counts = count
            .rows
            .iter()
            .map(|r| Ok((result_text(r, 0)?, result_u64_from_row(r, 1)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let issue_type_counts = group_by_type.then(|| {
            context.query(
                &format!("SELECT it.type_id,i.number IS NOT NULL,COUNT(*) {predicate} GROUP BY it.type_id,i.number IS NOT NULL"),
                &args,
            )?.rows.iter().map(|row| {
                let issue_type = issue_type::search::type_id(&row[0])?;
                let has_type_field = result_u64_from_row(row, 1)? == 1;
                Ok((issue_type::group(has_type_field, issue_type), result_u64_from_row(row, 2)?))
            }).collect::<Result<BTreeMap<_,_>>>()
        }).transpose()?;
        args.push(id(input.after.unwrap_or_default()));
        let rows = context.query(
            &format!("SELECT p.data,COALESCE(i.assignees,r.assignees) {predicate} AND p.id>? ORDER BY p.id LIMIT 51"),
            &args,
        )?;
        let mut items = Vec::new();
        for row in rows.rows.iter().take(50) {
            let entry: Item = serde_json::from_str(&result_text(row, 0)?)?;
            if !entry.valid(&project.definition) {
                return Err(Error::Invalid("stored project item is invalid"));
            }
            let version = crate::cells::planning::item_version(context, project.id, entry.id)?;
            if version == 0 {
                return Err(Error::Invalid("stored project item has no revision"));
            }
            let assignees = match row.get(1) {
                Some(SqlValue::Blob(bytes)) => super::super::assignments::decode(bytes)?,
                Some(SqlValue::Null) => vec![],
                _ => return Err(Error::Invalid("project source assignments are invalid")),
            };
            let details = if let Some(subject) = entry.subject {
                Some(
                    work_details(
                        context,
                        subject,
                        assignees,
                        &input.default_ref,
                        issue_type_writable,
                    )?
                    .ok_or(Error::Invalid("project source is missing"))?,
                )
            } else {
                None
            };
            items.push(Row {
                version,
                assignees: details
                    .as_ref()
                    .map(|details| details.assignees.clone())
                    .unwrap_or_default(),
                item: entry,
                work: details.as_ref().map(|details| details.work.clone()),
                blocked: details.as_ref().is_some_and(|details| details.blocked),
                issue_type: details.as_ref().and_then(|details| details.issue_type),
                progress: details
                    .as_ref()
                    .and_then(|details| details.progress.clone()),
                parent: details.as_ref().and_then(|details| details.parent.clone()),
                links: details
                    .as_ref()
                    .map(|details| details.links.clone())
                    .unwrap_or_default(),
                more_links: details.as_ref().is_some_and(|details| details.more_links),
            });
        }
        let next = if rows.rows.len() > 50 {
            items.last().map(|r| r.item.id)
        } else {
            None
        };
        let total = counts.values().sum();
        let group_counts = match input.group_by {
            Some(GroupBy::Status) => Some(counts.clone()),
            Some(GroupBy::IssueType) => issue_type_counts,
            Some(GroupBy::Field(field)) => Some(grouping::field_counts(
                context,
                &project.definition,
                field,
                "$.values",
                &predicate,
                &args[..args.len() - 1],
                items.iter().map(|row| &row.item),
            )?),
            None => None,
        };
        Ok(Some(ItemPage {
            project,
            revision,
            items,
            next,
            counts,
            group_counts,
            total,
        }))
    }
}

pub(crate) struct Memberships;

impl Read for Memberships {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 395;
    type Input = Subject;
    type Output = Option<Vec<(Project, Item)>>;

    fn execute(context: &mut Transaction<'_>, subject: Subject) -> Result<Self::Output> {
        preparation::ensure_ready(context)?;
        if subject.summary(context)?.is_none() {
            return Ok(None);
        }
        let rows=context.query("SELECT x.data,p.data FROM repository_project_items x JOIN repository_projects p ON p.id=x.project WHERE x.kind=? AND x.number=? ORDER BY x.project LIMIT 21",&[SqlValue::Integer(kind(subject)),integer(subject.number)?])?;
        if rows.rows.len() > 20 {
            return Err(Error::Invalid("too many project memberships"));
        }
        rows.rows
            .iter()
            .map(|r| {
                Ok((
                    serde_json::from_str(&result_text(r, 1)?)?,
                    serde_json::from_str(&result_text(r, 0)?)?,
                ))
            })
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateQuery {
    pub q: String,
    pub kind: Option<SubjectKind>,
}

pub(crate) struct Candidates;

impl Read for Candidates {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 396;
    type Input = CandidateQuery;
    type Output = Vec<SubjectSummary>;

    fn execute(context: &mut Transaction<'_>, input: CandidateQuery) -> Result<Self::Output> {
        // The shared picker reads only canonical discussion metadata and search.
        if !text_valid(&input.q, 256, false) {
            return Err(Error::Invalid("invalid work search"));
        }
        if let Some(number) = input
            .q
            .strip_prefix('#')
            .and_then(|n| n.parse::<u64>().ok())
        {
            validate_number(number)?;
            let mut items = Vec::new();
            for kind in [SubjectKind::Issue, SubjectKind::Pull] {
                if input.kind.is_none_or(|selected| selected == kind)
                    && let Some(work) = (Subject { kind, number }).summary(context)?
                {
                    items.push(work);
                }
            }
            return Ok(items);
        }
        let literal = if input.q.is_empty() {
            None
        } else {
            Some(format!("in:title {}", serde_json::to_string(&input.q)?))
        };
        let suffix = match input.kind {
            Some(SubjectKind::Issue) => "is:issue",
            Some(SubjectKind::Pull) => "is:pr",
            None => "",
        };
        let query = format!("{} {suffix}", literal.unwrap_or_default())
            .trim()
            .to_owned();
        let page = super::super::ListDiscussions::execute(
            context,
            super::super::SearchInput {
                query: (!query.is_empty()).then_some(query),
                limit: 20,
                ..Default::default()
            },
        )?;
        page.items
            .into_iter()
            .map(|item| {
                let subject = match item {
                    super::super::DiscussionSummary::Issue(issue) => Subject {
                        kind: SubjectKind::Issue,
                        number: issue.number,
                    },
                    super::super::DiscussionSummary::Pull(pull) => Subject {
                        kind: SubjectKind::Pull,
                        number: pull.number,
                    },
                };
                subject
                    .summary(context)?
                    .ok_or(Error::Invalid("work search source is missing"))
            })
            .collect()
    }
}
