use super::*;

#[derive(Serialize, Deserialize)]
pub(crate) struct Contribution {
    pub source: u64,
    pub id: u64,
    pub author: RepositoryAuthor,
    pub body: String,
    pub created: u64,
    pub updated: u64,
    pub feedback: Feedback,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Feedback {
    Comment,
    Inline,
    Review { state: ReviewState, commit: String },
}

impl Contribution {
    pub(super) fn install(self, context: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
        // GitHub uses separate ID spaces for conversation comments, inline
        // comments and reviews. None of these IDs are Crab child numbers.
        let kind = match self.feedback {
            Feedback::Comment => "comments",
            Feedback::Inline => "inline",
            Feedback::Review { .. } => "reviews",
        };
        let key = format!("github-import/v1/{kind}/{:016x}", self.id);
        if context.document::<bool>(&key)?.is_some() {
            return Ok(());
        }
        context.put_document(&key, &true)?;
        let parent = context.document::<Subject>(&item_key(self.source))?;
        let summary = parent.map(|s| s.summary(context)).transpose()?.flatten();
        let Some(summary) = summary else {
            // An issue can be transferred locally, or created upstream after
            // the initial listing. Never attach its comments to a local namesake.
            counts.skipped += 1;
            return Ok(());
        };
        let parent = summary.subject.number;
        validate_author(&self.author)?;
        // Inline context can push a GitHub comment over Crab's byte limit.
        // Count the omission rather than truncating a historical contribution.
        if validate_body(&self.body, false).is_err() {
            counts.skipped += 1;
            return Ok(());
        }
        let (target, action) = match (summary.subject.kind, self.feedback) {
            (SubjectKind::Issue, Feedback::Comment) => {
                let number = issues::next_comment_number(context, parent)?;
                insert_comment(
                    context,
                    &CommentRecord {
                        issue: parent,
                        number,
                        author: self.author.clone(),
                        body: self.body.clone(),
                        version: 1,
                        created_at_ms: self.created,
                        updated_at_ms: self.updated,
                    },
                )?;
                counts.comments += 1;
                (
                    Target::IssueComment {
                        issue: parent,
                        number,
                    },
                    Action::Created,
                )
            }
            (SubjectKind::Pull, Feedback::Comment | Feedback::Inline) => {
                let number = pulls::storage::next_child_number(
                    context,
                    "repository_pull_comment_sequences",
                    parent,
                )?;
                pulls::comments::insert(
                    context,
                    &PullCommentRecord {
                        pull: parent,
                        number,
                        author: self.author.clone(),
                        body: self.body.clone(),
                        version: 1,
                        created_at_ms: self.created,
                        updated_at_ms: self.updated,
                    },
                )?;
                counts.comments += 1;
                (
                    Target::PullComment {
                        pull: parent,
                        number,
                    },
                    Action::Created,
                )
            }
            (SubjectKind::Pull, Feedback::Review { state, commit }) => {
                pulls::validate_oid(&commit)?;
                let number = pulls::storage::next_child_number(
                    context,
                    "repository_pull_review_sequences",
                    parent,
                )?;
                let review = PullReviewRecord {
                    pull: parent,
                    number,
                    author: self.author.clone(),
                    body: self.body.clone(),
                    state,
                    commit_oid: commit,
                    version: 1,
                    created_at_ms: self.created,
                    updated_at_ms: self.updated,
                };
                // Preserve the review card and search attribution only. Never
                // write a live decision, satisfy a request or authorize a merge.
                context.sql(&SqlBatch {
                    statements: vec![pulls::review_statement(&review)?],
                })?;
                search::reviews::reviewed(context, parent, number, &self.author)?;
                counts.reviews += 1;
                let action = match state {
                    ReviewState::Approved => Action::Approved,
                    ReviewState::ChangesRequested => Action::ChangesRequested,
                    ReviewState::Commented => Action::Commented,
                };
                (
                    Target::PullReview {
                        pull: parent,
                        number,
                    },
                    action,
                )
            }
            _ => return Err(Error::Invalid("GitHub review requires a pull request")),
        };
        search::contributions::project(context, target, &self.author, &self.body)?;
        activity::import(
            context,
            Event {
                number: 0,
                target,
                title: summary.title,
                actor: self.author,
                action,
                created_at: self.created,
            },
        )?;
        Ok(())
    }
}
