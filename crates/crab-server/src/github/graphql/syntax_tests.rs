use super::*;

#[test]
fn parses_operations_fragments_variables_and_aliases_from_gh_queries() {
    let document = parse_document(
        r#"
            fragment repo on Repository { id name owner { login } }
            query RepositoryNetwork($limit: Int = 30, $states: [IssueState!]!) {
              viewer { login }
              repo_000: repository(owner: "cli", name: "cli") { ...repo parent { ...repo } }
              search(type: ISSUE, last: $limit, query: "is:open") @include(if: true) {
                nodes { __typename ...on Issue { number } }
              }
            }
            "#,
    )
    .unwrap();
    let operation = &document.operations[0];
    assert_eq!(
        (
            operation.kind,
            operation.name.as_deref(),
            operation.variables.len(),
            operation.variables[1].ty.to_string(),
            document.fragments[0].type_condition.as_str(),
        ),
        (
            OperationKind::Query,
            Some("RepositoryNetwork"),
            2,
            "[IssueState!]!".to_owned(),
            "Repository",
        )
    );
    let Selection::Field(repository) = &operation.selections[1] else {
        panic!("expected field");
    };
    assert_eq!(
        (
            repository.response_key(),
            repository.name.as_str(),
            &repository.arguments[0]
        ),
        (
            "repo_000",
            "repository",
            &("owner".to_owned(), Value::String("cli".into()))
        )
    );
}

#[test]
fn decodes_string_escapes_block_strings_and_numbers() {
    let document = parse_document(
        r#"{ a(s: "tab\t\"q\" é \u{1F600} 😀", b: """
                  first
                    second
                """, i: -12, f: 1.5e2) }"#,
    )
    .unwrap();
    let Selection::Field(field) = &document.operations[0].selections[0] else {
        panic!("expected field");
    };
    assert_eq!(
        field.arguments,
        vec![
            ("s".into(), Value::String("tab\t\"q\" é 😀 😀".into())),
            ("b".into(), Value::String("first\n  second".into())),
            ("i".into(), Value::Int(-12)),
            ("f".into(), Value::Float(150.0)),
        ]
    );
}

#[test]
fn rejects_malformed_and_hostile_documents() {
    for source in [
        "",
        "{ }",
        "query { a(",
        "{ a(b: \"unterminated) }",
        "{ a(b: 01x) }",
        "fragment on on T { a }",
        "{ a(b: 99999999999999999999) }",
    ] {
        assert!(parse_document(source).is_err(), "{source:?}");
    }
    let deep = format!("{}{}", "{ a ".repeat(100), "}".repeat(100));
    assert_eq!(
        parse_document(&deep).unwrap_err().message,
        "Document is nested too deeply"
    );
}

#[test]
fn parses_schema_definitions() {
    let types = parse_schema(
        r#"
            "A thing" scalar DateTime
            interface Node { id: ID! }
            type Repository implements Node & RepositoryInfo {
              id: ID!
              issues(first: Int, states: [IssueState!] = [OPEN]): IssueConnection!
            }
            union IssueOrPullRequest = | Issue | PullRequest
            enum IssueState { OPEN CLOSED }
            input IssueOrder { field: IssueOrderField! direction: OrderDirection! }
            "#,
    )
    .unwrap();
    assert_eq!(
        types
            .iter()
            .map(|ty| (ty.kind, ty.name.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (TypeKind::Scalar, "DateTime"),
            (TypeKind::Interface, "Node"),
            (TypeKind::Object, "Repository"),
            (TypeKind::Union, "IssueOrPullRequest"),
            (TypeKind::Enum, "IssueState"),
            (TypeKind::InputObject, "IssueOrder"),
        ]
    );
    assert_eq!(types[2].interfaces, ["Node", "RepositoryInfo"]);
    assert_eq!(
        types[2].fields[1].arguments[1].ty.to_string(),
        "[IssueState!]"
    );
    assert_eq!(types[3].members, ["Issue", "PullRequest"]);
}
