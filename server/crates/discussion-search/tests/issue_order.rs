use crab_server_discussion_search::order::{Direction, ISSUE_ORDER_SCHEMA, Sort, issue_order_sql};
use rusqlite::{Connection, StatementStatus};

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON; CREATE TABLE repository_issues(
             number INTEGER PRIMARY KEY, state INTEGER, created_at_ms INTEGER, updated_at_ms INTEGER
         ) STRICT;
         CREATE TABLE discussion_index(
             kind INTEGER, number INTEGER, comments INTEGER, reactions INTEGER, UNIQUE(kind, number)
         ) STRICT;",
    )
    .unwrap();
    db.execute_batch(ISSUE_ORDER_SCHEMA).unwrap();
    db
}

#[test]
fn state_totals_track_moves_and_deletion() {
    let db = database();
    let totals = || {
        db.prepare("SELECT total FROM discussion_issue_totals ORDER BY state")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    db.execute_batch("INSERT INTO repository_issues VALUES (1,0,10,20),(2,0,10,20)")
        .unwrap();
    assert_eq!(totals(), [2, 0]);
    db.execute_batch("UPDATE repository_issues SET state=1, updated_at_ms=30 WHERE number=2")
        .unwrap();
    assert_eq!(totals(), [1, 1]);
    db.execute_batch("DELETE FROM repository_issues WHERE number=1")
        .unwrap();
    assert_eq!(totals(), [0, 1]);
}

#[test]
fn deep_issue_pages_seek_inside_a_shared_timestamp() {
    let db = database();
    db.execute_batch(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<8192)
         INSERT INTO repository_issues SELECT n,0,10,20 FROM seq;
         INSERT INTO discussion_index SELECT 0,number,0,0 FROM repository_issues;",
    )
    .unwrap();
    for (sort, time) in [(Sort::Created, 10), (Sort::Updated, 20)] {
        for (direction, boundary, step) in [(Direction::Asc, 8100, 1), (Direction::Desc, 93, -1)] {
            let mut query = db
                .prepare(&issue_order_sql(sort, direction, true).unwrap())
                .unwrap();
            let numbers = query
                .query_map([0, 31, time, boundary], |row| row.get::<_, i64>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let expected: Vec<_> = (1..=31).map(|i| boundary + i * step).collect();
            assert_eq!(numbers, expected);
            let steps = query.get_status(StatementStatus::VmStep);
            assert!(steps < 2_000, "{sort:?} {direction:?} used {steps} steps");
        }
    }
}
