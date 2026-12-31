use std::sync::Arc;

use super::{order_ast, parse, predicate_ast};
use crate::{Condition, Operator, Sort};
use arrow_schema::{DataType, Field, Schema};
use serde_json::json;

fn schema() -> Schema {
    Schema::new(vec![
        Field::new("id", DataType::Int64, true),
        Field::new("score", DataType::Float64, true),
        Field::new("name", DataType::Utf8, true),
        Field::new("Name", DataType::Utf8, true),
        Field::new("flag", DataType::Boolean, true),
        Field::new("Mixed Case", DataType::Utf8, true),
        Field::new("day", DataType::Date32, true),
        Field::new(
            "tags",
            DataType::List(Arc::new(Field::new("item", DataType::Utf8, true))),
            true,
        ),
    ])
}

#[test]
fn where_allowlist_accepts_only_column_literal_predicates() {
    let schema = schema();
    let accepted = [
        "id = 1",
        "1 < id",
        "id <> -3 AND score >= 1.5e2",
        "id != 2 OR NOT (name = 'a''b')",
        "\"Mixed Case\" = 'x'",
        "\"mixed case\" = 'x'",
        "ID = 9223372036854775807",
        "id = 18446744073709551615",
        "id = -9223372036854775808",
        "name IS NULL AND day IS NOT NULL",
        "id IN (1, 2, +3) AND name NOT IN ('a')",
        "name LIKE 'a%' OR name NOT ILIKE '_B%'",
        "flag",
        "NOT flag OR flag = false",
        "((id = 1))",
    ];
    let rejected = [
        "",
        "id",
        "id = 1;",
        "id = 1 extra",
        "lower(name) = 'a'",
        "id = (SELECT 1)",
        "EXISTS (SELECT 1)",
        "CAST(id AS TEXT) = '1'",
        "id::TEXT = '1'",
        "missing = 1",
        "NAME = 'a'",
        "t.id = 1",
        "`id` = 1",
        "'id' = 1",
        "id = id",
        "1 = 1",
        "id = NULL",
        "id = '1'",
        "name = 1",
        "flag = 1",
        "day = '2020-01-01'",
        "tags IS NULL",
        "id + 1 = 2",
        "-id = 1",
        "id = 18446744073709551616",
        "id = -9223372036854775809",
        "id BETWEEN 1 AND 2",
        "id IN (1, 'a')",
        "id IN (SELECT 1)",
        "name LIKE 'a' ESCAPE '!'",
        "name SIMILAR TO 'a'",
        "id LIKE '1%'",
        "name LIKE name",
        "id IS TRUE",
        "id IS DISTINCT FROM 1",
        "name = E'a'",
        "id = 0x10",
        "name ~ 'a'",
    ];
    let accepted: Vec<_> = accepted
        .iter()
        .filter(|sql| predicate_ast(sql, &schema).is_err())
        .collect();
    let rejected: Vec<_> = rejected
        .iter()
        .filter(|sql| predicate_ast(sql, &schema).is_ok())
        .collect();
    assert!(
        accepted.is_empty() && rejected.is_empty(),
        "wrongly rejected {accepted:?}, wrongly accepted {rejected:?}"
    );
}

#[test]
fn orderby_allowlist_accepts_columns_with_direction_and_null_placement() {
    let schema = schema();
    let accepted = [
        "id",
        "id DESC, name ASC NULLS FIRST",
        "\"Mixed Case\" NULLS LAST, day DESC",
    ];
    let rejected = [
        "",
        "id + 1",
        "lower(name)",
        "1",
        "missing",
        "tags",
        "id DESC; DROP TABLE x",
        "id, id, id, id, id, id, id, id, id",
    ];
    let accepted: Vec<_> = accepted
        .iter()
        .filter(|sql| order_ast(sql, &schema).is_err())
        .collect();
    let rejected: Vec<_> = rejected
        .iter()
        .filter(|sql| order_ast(sql, &schema).is_ok())
        .collect();
    assert!(
        accepted.is_empty() && rejected.is_empty(),
        "wrongly rejected {accepted:?}, wrongly accepted {rejected:?}"
    );
}

#[test]
fn printing_an_accepted_ast_and_parsing_it_again_yields_the_same_ast() {
    let schema = schema();
    let predicates = [
        "id <> -3 AND score >= 1.5e2",
        "id != 2 OR NOT (name = 'a''b')",
        "\"Mixed Case\" = 'x' AND name NOT ILIKE '_B%'",
        "id IN (1, 2, +3) AND name IS NOT NULL",
    ];
    let orders = ["id DESC, name ASC NULLS FIRST", "\"Mixed Case\" NULLS LAST"];
    let mut differing = Vec::new();
    for sql in predicates {
        let (ast, expr) = predicate_ast(sql, &schema).unwrap();
        let again = predicate_ast(&ast.to_string(), &schema).unwrap();
        if again != (ast, expr) {
            differing.push(sql);
        }
    }
    for sql in orders {
        let (list, order) = order_ast(sql, &schema).unwrap();
        let printed = list
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if order_ast(&printed, &schema).unwrap() != (list, order) {
            differing.push(sql);
        }
    }
    assert!(differing.is_empty(), "{differing:?}");
}

#[test]
fn accepted_sql_lowers_to_exact_row_predicates() {
    let filter = parse(
        Some("ID = 18446744073709551615 OR \"mixed case\" IN ('x') OR flag"),
        Some("score DESC, Name"),
        &schema(),
    )
    .unwrap();
    let expected = Condition::Or(
        Box::new(Condition::Or(
            Box::new(Condition::Compare {
                column: "id".into(),
                op: Operator::Eq,
                value: json!(u64::MAX),
            }),
            Box::new(Condition::In {
                column: "Mixed Case".into(),
                values: vec![json!("x")],
            }),
        )),
        Box::new(Condition::Compare {
            column: "flag".into(),
            op: Operator::Eq,
            value: json!(true),
        }),
    );
    assert_eq!(
        (filter.predicate, filter.order),
        (
            Some(expected),
            vec![
                Sort {
                    column: "score".into(),
                    descending: true,
                    nulls_first: false
                },
                Sort {
                    column: "Name".into(),
                    descending: false,
                    nulls_first: false
                },
            ]
        )
    );
}

#[test]
fn blank_parameters_add_nothing() {
    let filter = parse(Some("  "), None, &schema()).unwrap();
    assert!(filter.predicate.is_none() && filter.order.is_empty());
}

#[test]
fn oversized_predicates_are_rejected() {
    let many = vec!["id = 1"; 200].join(" OR ");
    let long = format!("name = '{}'", "a".repeat(5000));
    assert!(
        parse(Some(&many), None, &schema()).is_err()
            && parse(Some(&long), None, &schema()).is_err()
    );
}

#[test]
fn literal_on_left_reverses_only_ordered_comparisons() {
    for (left, right) in [
        ("=", "="),
        ("<>", "<>"),
        ("<", ">"),
        ("<=", ">="),
        (">", "<"),
        (">=", "<="),
    ] {
        let parse_one = |sql: String| parse(Some(&sql), None, &schema()).unwrap().predicate;
        assert_eq!(
            parse_one(format!("1 {left} id")),
            parse_one(format!("id {right} 1"))
        );
    }
}

#[test]
fn negation_preserves_unknown_and_exact_integers() {
    let filter = parse(
        Some("id NOT IN (9223372036854775806) AND name NOT ILIKE 'a%'"),
        None,
        &schema(),
    )
    .unwrap();
    let predicate = filter.predicate.unwrap();
    for (row, expected) in [
        (json!({"id":i64::MAX,"name":"Bob"}), Some(true)),
        (json!({"id":i64::MAX-1,"name":"Bob"}), Some(false)),
        (json!({"id":i64::MAX,"name":"Al"}), Some(false)),
        (json!({"id":i64::MAX}), None),
    ] {
        assert_eq!(predicate.eval(&row), expected);
    }
}
