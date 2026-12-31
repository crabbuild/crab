use serde::{Deserialize, Serialize};

pub const ISSUE_ORDER_SCHEMA: &str = include_str!("issue_order.sql");

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Created,
    Updated,
    Comments,
    Reactions,
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
    Relevance,
}

impl Sort {
    pub fn is_workspace_sort(self) -> bool {
        matches!(
            self,
            Self::Created | Self::Updated | Self::Comments | Self::Reactions
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Asc,
    #[default]
    Desc,
}

impl Direction {
    pub fn sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }

    pub fn seek(self, inclusive: bool) -> &'static str {
        match (self, inclusive) {
            (Self::Asc, false) => ">",
            (Self::Asc, true) => ">=",
            (Self::Desc, false) => "<",
            (Self::Desc, true) => "<=",
        }
    }

    pub fn compare<T: Ord>(self, left: T, right: T) -> std::cmp::Ordering {
        match self {
            Self::Asc => left.cmp(&right),
            Self::Desc => right.cmp(&left),
        }
    }
}

pub fn issue_order_sql(sort: Sort, direction: Direction, continuation: bool) -> Option<String> {
    let column = match sort {
        Sort::Created => "created_at_ms",
        Sort::Updated => "updated_at_ms",
        _ => return None,
    };
    let select = format!(
        "SELECT o.number AS number, o.{column} AS sort_key, d.comments, d.reactions, 0 AS kind
         FROM discussion_issue_order o CROSS JOIN discussion_index d ON d.kind=0 AND d.number=o.number
         WHERE o.state=?1"
    );
    let range = if continuation {
        // SQLite can seek only the timestamp prefix of the row-value comparison
        // when number aliases rowid. Merge two disjoint index ranges so even
        // a bulk import with one timestamp starts at the cursor's number.
        let op = direction.seek(false);
        format!(
            "{select} AND o.{column}=?3 AND o.number {op} ?4
                UNION ALL {select} AND o.{column} {op} ?3"
        )
    } else {
        select
    };
    let order = direction.sql();
    Some(format!(
        "{range} ORDER BY sort_key {order}, number {order} LIMIT ?2"
    ))
}
