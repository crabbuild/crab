use super::*;

#[test]
fn coverage_requires_completed_totals_on_the_same_commit() {
    let job = Codecov {
        repository: "team/repo".into(),
        minimum: 80,
    };
    let read = |sha: &str, state: &str, coverage| {
        job.verify(
            "head",
            Commit {
                commitid: sha.into(),
                state: state.into(),
                totals: Some(Totals { coverage }),
            },
        )
    };
    assert!(read("stale", "complete", Some(100.0)).is_err());
    assert!(read("head", "complete", None).is_err());
    assert!(matches!(read("head", "pending", Some(99.0)), Ok(None)));
    for (value, expected) in [
        (80.0, CheckConclusion::Success),
        (79.999, CheckConclusion::Failure),
    ] {
        let found = read("head", "complete", Some(value))
            .ok()
            .flatten()
            .unwrap();
        assert_eq!(found.conclusion, Some(expected));
    }
}

#[test]
fn github_requires_a_unique_check_from_the_configured_app_on_the_commit() {
    let job = GithubChecks {
        repository: "team/ci".into(),
        app_id: 7,
        reader: None,
        github_app: None,
        check_name: "Policy".into(),
    };
    let check = json!({"id":23,"app":{"id":7},"head_sha":"head","name":"Policy","status":"completed","conclusion":"success"});
    let read = |items: Vec<Value>| {
        job.verify(
            "head",
            serde_json::from_value(json!({"total_count":items.len(),"check_runs":items})).unwrap(),
        )
    };
    assert!(matches!(read(vec![]), Ok(None)));
    assert!(matches!(
        read(vec![check.clone()]),
        Ok(Some(Outcome {
            conclusion: Some(CheckConclusion::Success),
            ..
        }))
    ));
    assert!(read(vec![check.clone(), check.clone()]).is_err());
    for (field, other) in [
        ("name", json!("Other")),
        ("head_sha", json!("stale")),
        ("app", json!({"id":8})),
        ("app", Value::Null),
    ] {
        let mut item = check.clone();
        item[field] = other;
        assert!(read(vec![item]).is_err(), "{field}");
    }
}

#[test]
fn a_catalog_publisher_requires_both_its_app_slug_and_the_pinned_id() {
    let job = GithubChecks {
        repository: "team/repo".into(),
        app_id: 7,
        reader: None,
        github_app: Some("socket-security".into()),
        check_name: "Policy".into(),
    };
    for (id, slug, accepted) in [
        (7, "socket-security", true),
        (8, "socket-security", false),
        (7, "other", false),
    ] {
        let page=serde_json::from_value(json!({"total_count":1,"check_runs":[
        {"id":23,"app":{"id":id,"slug":slug},"head_sha":"head","name":"Policy","status":"completed","conclusion":"success"}
        ]})).unwrap();
        assert_eq!(job.verify("head", page).is_ok(), accepted);
    }
}

#[test]
fn gitlab_checks_the_author_and_preserves_nonpassing_states() {
    let job = GitlabStatus {
        project_id: 12,
        author_id: 7,
        status_name: "Coverage".into(),
    };
    let read = |id, state| {
        job.verify(
            "head",
            serde_json::from_value(json!([{
        "id":55,"name":"Coverage","author":{"id":id},"sha":"head","status":state,
        "target_url":"https://other.example/build"}]))
            .unwrap(),
        )
    };
    assert!(read(8, "success").is_err());
    for (state, expected) in [
        ("success", Some(CheckConclusion::Success)),
        ("failed", Some(CheckConclusion::Failure)),
        ("skipped", Some(CheckConclusion::Skipped)),
        ("new_state", Some(CheckConclusion::ActionRequired)),
        ("running", None),
    ] {
        let found = read(7, state).ok().flatten().unwrap();
        assert_eq!((found.conclusion, found.url), (expected, None));
    }
}
