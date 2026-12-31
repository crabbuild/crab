use super::super::MAX_NUMBER;

#[derive(Clone, Debug, serde::Serialize)]
pub(super) enum Hierarchy {
    Parent(i64),
    Descendant(i64),
    HasParent,
    NoParent,
    HasChildren,
}

pub(super) fn issue_number(value: &str) -> Result<i64, &'static str> {
    let digits = value.strip_prefix('#').unwrap_or(value);
    digits
        .parse::<u64>()
        .ok()
        .filter(|n| {
            (1..=MAX_NUMBER).contains(n) && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
        .and_then(|n| i64::try_from(n).ok())
        .ok_or("Issue relationships require a positive issue number")
}

impl Hierarchy {
    pub(super) fn sql(
        &self,
        bind: impl FnOnce(i64) -> String,
        children: impl FnOnce(String) -> String,
    ) -> String {
        let predicate = match *self {
            Self::Parent(number) => children(format!(
                "SELECT child FROM repository_issue_parents WHERE parent = {}",
                bind(number)
            )),
            // Walk only the chosen subtree, using the same depth bound as reparenting.
            Self::Descendant(number) => children(format!(
                "WITH RECURSIVE subtree(child,depth) AS (
                    SELECT child,1 FROM repository_issue_parents WHERE parent = {}
                    UNION ALL
                    SELECT p.child,s.depth+1 FROM subtree s
                    JOIN repository_issue_parents p ON p.parent=s.child WHERE s.depth < 15
                ) SELECT child FROM subtree",
                bind(number)
            )),
            Self::HasChildren => {
                "EXISTS (SELECT 1 FROM repository_issue_parents WHERE parent=d.number)".into()
            }
            Self::HasParent | Self::NoParent => {
                // Detaching a child retains the relationship version with a null parent.
                let negate = if matches!(self, Self::NoParent) {
                    "NOT "
                } else {
                    ""
                };
                format!(
                    "{negate}EXISTS (SELECT 1 FROM repository_issue_parents WHERE child=d.number AND parent IS NOT NULL)"
                )
            }
        };
        format!("d.kind=0 AND {predicate}")
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) enum Dependency {
    Blocked,
    Blocking,
    Ready,
}

impl Dependency {
    pub(super) fn open_neighbors(&self) -> Option<String> {
        let (current, other) = match self {
            Self::Blocked => ("blocked", "blocker"),
            Self::Blocking => ("blocker", "blocked"),
            Self::Ready => return None,
        };
        // Several open edges can match the same issue. Collapse those before
        // joining to the header, otherwise counts include duplicates.
        Some(format!(
            "SELECT DISTINCT e.{current} AS child FROM discussion_index_dependencies e
            CROSS JOIN repository_issues i ON i.number=e.{other} WHERE i.state=0"
        ))
    }

    pub(super) fn sql(&self) -> String {
        let (current, other, negate) = match self {
            Self::Blocked => ("blocked", "blocker", ""),
            Self::Blocking => ("blocker", "blocked", ""),
            Self::Ready => ("blocked", "blocker", "NOT "),
        };
        // Both endpoints must still be open. Closing or reopening one issue
        // changes all affected results without a write to each neighbor.
        format!(
            "d.kind=0 AND d.state=0 AND {negate}EXISTS (
            SELECT 1 FROM discussion_index_dependencies e
            JOIN repository_issues i ON i.number=e.{other}
            WHERE e.{current}=d.number AND i.state=0
        )"
        )
    }
}
