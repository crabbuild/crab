use serde::{Deserialize, Serialize};

use super::Query;
use crate::cells::application::{Read, Transaction};
use crate::cells::repository::{LabelRecord, ListLabels};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompletionInput {
    pub query: String,
    // Browser selection offsets count UTF-16 units, not UTF-8 bytes.
    pub cursor: u16,
}

impl CompletionInput {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        replacement(self).map(|_| ())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Suggestions {
    pub start: u16,
    pub end: u16,
    pub items: Vec<Suggestion>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Suggestion {
    pub value: String,
    pub description: String,
}

const MAX_SUGGESTIONS: usize = 21;
const PEOPLE_QUALIFIERS: &[&str] = &[
    "author",
    "commenter",
    "assignee",
    "review-requested",
    "reviewed-by",
    "review-involves",
    "user-review-requested",
    "team-review-requested-user",
];

pub(crate) struct CompleteSearch;

impl Read for CompleteSearch {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 260;
    type Input = CompletionInput;
    type Output = Suggestions;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        let (start, end, cursor) = replacement(&input).map_err(crate::cells::Error::Invalid)?;
        let prefix = &input.query[start..cursor];
        let labels = if prefix
            .trim_start_matches('-')
            .to_ascii_lowercase()
            .starts_with("label:")
        {
            ListLabels::execute(context, ())?.labels
        } else {
            Vec::new()
        };
        let milestones = if let Some(value) = prefix
            .trim_start_matches('-')
            .to_lowercase()
            .strip_prefix("milestone:")
        {
            super::milestones::matching(context, &value_prefix(value), None)?
        } else {
            Vec::new()
        };
        suggestions(&input, start, end, cursor, &labels, &milestones)
    }
}

fn replacement(input: &CompletionInput) -> Result<(usize, usize, usize), &'static str> {
    if input.query.chars().count() > 256 || input.query.chars().any(char::is_control) {
        return Err("Search query must be at most 256 characters without controls");
    }
    let mut units = 0;
    let mut cursor = None;
    for (offset, character) in input.query.char_indices() {
        if units == usize::from(input.cursor) {
            cursor = Some(offset);
        }
        units += character.len_utf16();
    }
    if units == usize::from(input.cursor) {
        cursor = Some(input.query.len());
    }
    let cursor = cursor.ok_or("Search cursor must be a character boundary within the query")?;
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (offset, character) in input.query.char_indices() {
        if !quoted && (character.is_whitespace() || character == '(' || character == ')') {
            if start < offset && (start..=offset).contains(&cursor) {
                return Ok((start, offset, cursor));
            }
            start = offset + character.len_utf8();
        } else if escaped {
            escaped = false;
        } else if quoted && character == '\\' {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        }
    }
    if start <= cursor {
        return Ok((start, input.query.len(), cursor));
    }
    Ok((cursor, cursor, cursor))
}

pub(crate) fn person_prefix(
    input: &CompletionInput,
) -> Result<Option<(String, String)>, &'static str> {
    let (start, _, cursor) = replacement(input)?;
    let prefix = input.query[start..cursor]
        .trim_start_matches('-')
        .to_ascii_lowercase();
    Ok(PEOPLE_QUALIFIERS.iter().find_map(|kind| {
        prefix
            .strip_prefix(&format!("{kind}:"))
            .map(|value| ((*kind).to_owned(), value_prefix(value)))
    }))
}

pub(crate) fn team_prefix(input: &CompletionInput) -> Result<Option<String>, &'static str> {
    let (start, _, cursor) = replacement(input)?;
    let prefix = input.query[start..cursor]
        .trim_start_matches('-')
        .to_lowercase();
    Ok(prefix
        .strip_prefix("team-review-requested:")
        .map(value_prefix))
}

pub(crate) fn issue_type_prefix(input: &CompletionInput) -> Result<Option<String>, &'static str> {
    let (start, _, cursor) = replacement(input)?;
    let prefix = input.query[start..cursor]
        .trim_start_matches('-')
        .to_lowercase();
    Ok(prefix.strip_prefix("type:").map(value_prefix))
}

pub(crate) fn append_qualified_values(
    input: &CompletionInput,
    result: &mut Suggestions,
    qualifier: &str,
    handles: impl Iterator<Item = (String, String)>,
) -> Result<(), &'static str> {
    let (start, end, _) = replacement(input)?;
    let sign = if input.query[start..].starts_with('-') {
        "-"
    } else {
        ""
    };
    let retained = input.query[..start].chars().count() + input.query[end..].chars().count();
    for (handle, description) in handles {
        let value = format!("{sign}{qualifier}:{handle}");
        if retained + value.chars().count() <= 256 && result.items.len() < MAX_SUGGESTIONS {
            result.items.push(Suggestion { value, description });
        }
    }
    Ok(())
}

fn suggestions(
    input: &CompletionInput,
    start: usize,
    end: usize,
    cursor: usize,
    labels: &[LabelRecord],
    milestones: &[super::milestones::Summary],
) -> crate::cells::Result<Suggestions> {
    let prefix = &input.query[start..cursor];
    let negative = prefix.starts_with('-');
    let sign = if negative { "-" } else { "" };
    let prefix = prefix.trim_start_matches('-').to_lowercase();
    let mut items = Vec::new();
    if let Some(value) = prefix.strip_prefix("label:") {
        let (previous, prefix) = label_prefix(value);
        for label in labels {
            if !label.name.to_lowercase().contains(&prefix) {
                continue;
            }
            // JSON quoting matches the search grammar's quote/backslash escapes.
            let quoted = serde_json::to_string(&label.name)?;
            items.push(Suggestion {
                value: format!("{sign}label:{previous}{quoted}"),
                description: label.description.clone().unwrap_or_default(),
            });
            if items.len() == MAX_SUGGESTIONS {
                break;
            }
        }
    } else if prefix.starts_with("milestone:") {
        for milestone in milestones.iter().take(MAX_SUGGESTIONS) {
            items.push(Suggestion {
                value: format!(
                    "{sign}milestone:{}",
                    serde_json::to_string(&milestone.title)?
                ),
                description: match milestone.state {
                    crate::cells::repository::collaboration::milestones::MilestoneState::Open => {
                        "Open milestone"
                    }
                    crate::cells::repository::collaboration::milestones::MilestoneState::Closed => {
                        "Closed milestone"
                    }
                }
                .into(),
            });
        }
    } else if prefix.starts_with("review:") {
        for (value, description) in [
            ("none", "No opinionated reviews"),
            ("required", "Reviews required before merging"),
            ("approved", "Approved review"),
            ("changes_requested", "Changes requested"),
        ] {
            let value = format!("review:{value}");
            if value.starts_with(&prefix) {
                items.push(Suggestion {
                    value: format!("{sign}{value}"),
                    description: description.into(),
                });
            }
        }
    } else if prefix.starts_with("status:") {
        for (value, description) in [
            ("status:pending", "Checks pending or not yet reported"),
            ("status:success", "Checks completed without failure"),
            ("status:failure", "At least one check failed"),
        ] {
            if value.starts_with(&prefix) {
                items.push(Suggestion {
                    value: format!("{sign}{value}"),
                    description: description.into(),
                });
            }
        }
    } else if PEOPLE_QUALIFIERS
        .iter()
        .any(|kind| prefix.starts_with(&format!("{kind}:")))
    {
        for (value, description) in [
            ("author:@me", "Work created by you"),
            ("commenter:@me", "Work you commented on or reviewed"),
            ("assignee:@me", "Work assigned to you"),
            ("assignee:*", "Work with any assignee"),
            ("review-requested:@me", "Awaiting your review"),
            ("reviewed-by:@me", "Reviewed by you"),
            ("review-involves:@me", "Your review involvement"),
            ("user-review-requested:@me", "Directly awaiting your review"),
            (
                "team-review-requested-user:@me",
                "Awaiting a review from your teams",
            ),
        ] {
            if value.starts_with(&prefix) {
                items.push(Suggestion {
                    value: format!("{sign}{value}"),
                    description: description.into(),
                });
            }
        }
    } else if !prefix.starts_with("type:") {
        let qualifiers = [
            ("is:", "Filter by work type, state, or conversation lock"),
            ("state:", "Filter by open or closed state"),
            ("label:", "Filter by repository label"),
            ("author:", "Filter by public username"),
            ("assignee:", "Filter by assignee"),
            ("milestone:", "Filter by repository milestone"),
            ("review:", "Filter review status"),
            ("review-requested:", "Filter pending reviewers"),
            ("base:", "Filter by the exact target branch"),
            ("head:", "Filter by the source branch prefix"),
            ("status:", "Filter by commit check status"),
            ("type:", "Filter by issue type"),
            ("in:", "Choose which discussion text to search"),
            ("no:", "Find work with missing metadata"),
            ("comments:", "Filter by the number of comments"),
        ];
        let values = [
            ("is:open", "Open work"),
            ("is:closed", "Closed work, including merged pull requests"),
            ("is:issue", "Issues"),
            ("is:pr", "Pull requests"),
            ("is:merged", "Merged pull requests"),
            ("draft:true", "Draft pull requests"),
            ("is:queued", "Pull requests in the merge queue"),
            ("parent-issue:", "Direct children of an issue number"),
            ("descendant-of:", "All descendants of an issue number"),
            ("has:sub-issue", "Issues with children"),
            ("has:parent-issue", "Issues with a parent"),
            ("no:parent-issue", "Top-level issues"),
            ("is:blocked", "Open issues with an open blocker"),
            ("is:blocking", "Open issues blocking other open issues"),
            ("is:ready", "Open issues without open blockers"),
            ("is:unmerged", "Pull requests that have not merged"),
            ("is:locked", "Locked conversations"),
            ("is:unlocked", "Unlocked conversations"),
            ("draft:", "Filter drafts"),
            ("draft:false", "Non-draft pull requests"),
            ("state:open", "Open work"),
            (
                "state:closed",
                "Closed work, including merged pull requests",
            ),
            ("reason:completed", "Issues closed as completed"),
            ("reason:\"not planned\"", "Issues closed as not planned"),
            ("reason:reopened", "Issues reopened after closure"),
            ("no:reason", "Issues without a state reason"),
            ("no:label", "Work without labels"),
            ("no:assignee", "Unassigned work"),
            ("no:milestone", "Work without a milestone"),
            ("no:type", "Issues without a type"),
            ("commenter:", "Filter discussion participants"),
            ("author:@me", "Work created by you"),
            ("assignee:@me", "Work assigned to you"),
            ("assignee:*", "Work with any assignee"),
            ("team-review-requested:", "Filter by requested team"),
            (
                "team-review-requested-user:",
                "Filter requests to a person's teams",
            ),
            ("reviewed-by:", "Filter submitted reviewers"),
            (
                "review-involves:",
                "Filter requested or submitted reviewers",
            ),
            ("user-review-requested:", "Filter direct review requests"),
            ("comments:0", "Work without conversation comments"),
            ("in:title", "Search titles"),
            ("in:body", "Search descriptions"),
            (
                "in:comments",
                "Search comments, reviews and inline conversations",
            ),
            ("in:title,body", "Search titles and descriptions"),
            ("in:title,body,comments", "Search all discussion text"),
            ("comments:>0", "Work with conversation comments"),
            ("comments:1..10", "One to ten conversation comments"),
            ("reactions:0", "Work without reactions"),
            ("reactions:>0", "Work with reactions"),
            ("reactions:1..10", "One to ten reactions"),
            ("interactions:0", "Work without comments or reactions"),
            ("interactions:>0", "Work with comments or reactions"),
            (
                "interactions:1..10",
                "One to ten comments and reactions combined",
            ),
            ("created:", "Filter by creation date using YYYY-MM-DD"),
            ("updated:", "Filter by last update using YYYY-MM-DD"),
            ("closed:", "Filter by closure date using YYYY-MM-DD"),
            (
                "merged:",
                "Filter by pull request merge date using YYYY-MM-DD",
            ),
        ];
        for (value, description) in qualifiers.into_iter().chain(values) {
            if negative && (value.starts_with("no:") || value.starts_with("in:"))
                || !value.starts_with(&prefix)
                || value == prefix
            {
                continue;
            }
            items.push(Suggestion {
                value: format!("{sign}{value}"),
                description: description.into(),
            });
        }
    }
    items.retain(|item| {
        input.query[..start].chars().count()
            + item.value.chars().count()
            + input.query[end..].chars().count()
            <= 256
    });
    items.truncate(MAX_SUGGESTIONS);
    let error = Query::parse((!input.query.trim().is_empty()).then(|| input.query.trim()))
        .err()
        .map(str::to_owned);
    let start = u16::try_from(input.query[..start].encode_utf16().count())
        .map_err(|_| crate::cells::Error::Invalid("Search cursor exceeds its bound"))?;
    let end = u16::try_from(input.query[..end].encode_utf16().count())
        .map_err(|_| crate::cells::Error::Invalid("Search cursor exceeds its bound"))?;
    Ok(Suggestions {
        start,
        end,
        items,
        error,
    })
}

fn label_prefix(value: &str) -> (&str, String) {
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (offset, character) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && character == '\\' {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        } else if character == ',' && !quoted {
            start = offset + 1;
        }
    }
    (&value[..start], value_prefix(&value[start..]))
}

fn value_prefix(typed: &str) -> String {
    let Some(quoted) = typed.strip_prefix('"') else {
        return typed.to_owned();
    };
    let mut prefix = String::new();
    let mut characters = quoted.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => break,
            '\\' => {
                if let Some(escaped) = characters.next() {
                    prefix.push(escaped);
                }
            }
            _ => prefix.push(character),
        }
    }
    prefix
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
