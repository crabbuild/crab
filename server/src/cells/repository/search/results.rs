use super::index::{self, Labelled, Page, SearchInput};
use crate::cells::application::{Read, Transaction};
use crate::cells::repository::{
    IssueSummary, PullSummary,
    collaboration::{SubjectKind, lifecycle::LifecycleStatus},
    projects,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum DiscussionSummary {
    Issue(IssueSummary),
    Pull(PullSummary),
}

impl Labelled for DiscussionSummary {
    fn label_ids(&self) -> &[u64] {
        match self {
            Self::Issue(issue) => &issue.label_ids,
            Self::Pull(pull) => &pull.label_ids,
        }
    }
}

pub(crate) struct ListDiscussions;

impl Read for ListDiscussions {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 3;
    type Input = SearchInput;
    type Output = Page<DiscussionSummary>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        // Project preparation is independent of discussion search. Omit
        // relationships during migration and for public read-only access.
        let include_hierarchy = !input.public_reader
            && projects::preparation::GetState::execute(context, ())? == LifecycleStatus::Ready;
        index::page(
            context,
            input,
            None,
            |context, page| {
                let numbers = page
                    .iter()
                    .filter(|item| item.subject.kind == SubjectKind::Issue)
                    .map(|item| (item.subject.number, item.metrics))
                    .collect::<Vec<_>>();
                Ok(IssueSummary::load_page(context, &numbers, include_hierarchy)?.into_iter())
            },
            |context, issues, subject, metrics| match subject.kind {
                SubjectKind::Issue => issues
                    .next()
                    .map(DiscussionSummary::Issue)
                    .ok_or(crate::cells::Error::Invalid("indexed issue is missing")),
                SubjectKind::Pull => {
                    PullSummary::load(context, subject.number, metrics).map(DiscussionSummary::Pull)
                }
            },
        )
    }
}

#[cfg(test)]
#[path = "results_tests.rs"]
mod tests;
