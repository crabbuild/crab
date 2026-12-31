use crab_server_discussion_search::order::{Direction, Sort, issue_order_sql};
use rusqlite::{Connection, StatementStatus};

#[test]
fn deep_issue_pages_seek_inside_a_shared_timestamp() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE repository_issues(
             number INTEGER PRIMARY KEY, state INTEGER, created_at_ms INTEGER, updated_at_ms INTEGER
         ) STRICT;
         CREATE TABLE discussion_index(
             kind INTEGER, number INTEGER, comments INTEGER, reactions INTEGER, UNIQUE(kind, number)
         ) STRICT;",
    )
    .unwrap();
    db.execute_batch(include_str!("../issue_order.sql"))
        .unwrap();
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
