use super::{Token, counts, label_names, order, text, tokenize};

#[test]
fn quoted_operators_and_commas_stay_inside_values() {
    assert_eq!(
        tokenize(r#"(label:"red, blue" OR "AND")"#).unwrap(),
        [
            Token::Open,
            Token::Atom(r#"label:"red, blue""#.into()),
            Token::Or,
            Token::Atom(r#""AND""#.into()),
            Token::Close,
        ]
    );
    assert_eq!(
        label_names(r#""Red, Blue","A\"B""#).unwrap(),
        ["red, blue", "a\"b"]
    );
}

#[test]
fn token_and_character_limits_are_independent() {
    assert!(tokenize(&["a"; 64].join(" ")).is_ok());
    assert!(tokenize(&["a"; 65].join(" ")).is_err());
    assert!(tokenize(&"界".repeat(256)).is_ok());
    assert!(tokenize(&"界".repeat(257)).is_err());
}

#[test]
fn interaction_ranges_bind_integer_endpoints_in_order() {
    let filter = counts::Filter::parse("interactions", "1..9223372036854775807").unwrap();
    let mut values = Vec::new();
    let sql = filter.sql(|n| {
        values.push(n);
        format!("?{}", values.len())
    });
    assert_eq!(values, [1, i64::MAX]);
    assert_eq!(sql, "(d.comments + d.reactions) BETWEEN ?1 AND ?2");
}

#[test]
fn title_search_binds_short_unicode_literally_and_quotes_longer_phrases() {
    for (needle, expected) in [("中文", "中文"), ("a\"b", "{title} : \"a\"\"b\"")] {
        let mut bound = Vec::new();
        text::predicate(needle, text::Fields::TITLE, |value| {
            bound.push(value.to_owned());
            "?1".into()
        });
        assert_eq!(bound, [expected]);
    }
}

#[test]
fn relevance_does_not_use_the_timestamp_index() {
    assert!(order::issue_order_sql(order::Sort::Relevance, order::Direction::Asc, true).is_none());
}
