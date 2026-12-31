use super::parse;

#[test]
fn rejects_ambiguous_or_invalid_workflow_documents() {
    for invalid in [
        "on: push\non: push",
        "jobs: *a",
        "jobs: &a [*a]",
        "jobs: !tag {}",
        "jobs: {}\n---\non: push",
        &format!("x: {}{}", "[".repeat(40), "]".repeat(40)),
    ] {
        assert!(parse(invalid, &mut None).is_err(), "{invalid}");
    }
}

#[test]
fn aliases_respect_token_and_depth_limits() {
    // Ten levels of nine aliases each would be a billion values.
    let mut bomb = "a0: &a0 [x, x, x, x, x, x, x, x, x]\n".to_owned();
    for level in 1..10 {
        let copies = vec![format!("*a{}", level - 1); 9].join(", ");
        bomb.push_str(&format!("a{level}: &a{level} [{copies}]\n"));
    }
    assert_eq!(parse(&bomb, &mut None).err(), Some("too many YAML tokens"));
    let mut deep = "a0: &a0 [x]\n".to_owned();
    for level in 1..40 {
        deep.push_str(&format!("a{level}: &a{level} [*a{}]\n", level - 1));
    }
    assert_eq!(
        parse(&deep, &mut None).err(),
        Some("workflow YAML exceeds 32 levels")
    );
    let long = format!(
        "a: &a {}\nb: [{}]",
        "x".repeat(32 * 1024),
        vec!["*a"; 100].join(", ")
    );
    assert_eq!(parse(&long, &mut None).err(), Some("too many YAML tokens"));
}
