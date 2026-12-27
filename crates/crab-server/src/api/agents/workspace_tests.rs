use super::*;

fn output(text: &str) -> Value {
    json!({"mode":0o100644,"text":text})
}

#[test]
fn capture_requires_the_exact_declared_set_of_ordinary_files() {
    let good = output("generated");
    let paths = ["a".into(), "b".into()];
    for data in [
        json!({"a":good}),
        json!({"a":good,"c":good}),
        json!({"a":good,"b":good,"c":good}),
        json!({"a":good,"b":{"mode":0o120000,"text":"target"}}),
        json!({"a":good,"b":output("password=example-only")}),
        json!({"a":good,"b":output(&"x".repeat(8192))}),
        json!({"a":good,"b":output(&"\n".repeat(7000))}),
    ] {
        assert!(Capture::checked(&paths, &data).is_none());
    }
    for path in ["a", "../b", ".env", ".github/actions", "/b"] {
        assert!(!valid_outputs(&["a".into(), path.into()]));
    }
    assert!(Capture::checked(&paths, &json!({"a":good,"b":good})).is_some());
}

fn journal() -> Journal {
    serde_json::from_value(json!({"records":[],"deadline":0,"updated_ms":0,"attempts":0})).unwrap()
}

#[test]
fn replay_binds_private_bytes_to_the_latest_command_and_reviewed_revision() {
    let mut log = journal();
    let paths = json!(["a", "b"]);
    let data = json!({"a":output("first"),"b":output("second")});
    let mut page = json!({"exit":0,"timeout":false,"command_revision":0});
    capture(&mut page, &paths, &data, &log).unwrap();
    let files = page.as_object_mut().unwrap().remove("captured_files");
    let decision = Record::Decision {
        part: Part::ToolCall {
            id: "cmd".into(),
            name: "run_command".into(),
            arguments: json!({"revision":0,"command":"generate","outputs":paths}),
        },
        usage: Default::default(),
    };
    log.records.push(decision.clone());
    log.records.push(Record::Observation {
        id: "cmd".into(),
        result: page.to_string(),
        files,
    });
    let mut saved = Workspace::load(&log).unwrap();
    assert_eq!(
        saved.digest().unwrap(),
        Workspace::default().digest().unwrap()
    );
    let import = |digest: &Value| {
        gateway::tool(
            "import_files",
            &json!({
                "revision":0,"capture":digest,"files":[{"path":"a","expected":"absent"}]
            }),
        )
        .unwrap()
    };
    assert!(saved.resolve(import(&json!("wrong"))).is_none());
    let Some(Tool::EditFiles { edits, .. }) = saved.resolve(import(&page["capture"])) else {
        panic!("missing import");
    };
    let mut bases = BTreeMap::from([(
        "a".into(),
        Base {
            oid: None,
            mode: 0o100755,
            encoded_bytes: 4,
        },
    )]);
    assert!(!saved.apply(&edits, &bases));
    bases.get_mut("a").unwrap().mode = 0o100644;
    assert!(saved.apply(&edits, &bases));
    assert_eq!(saved.files.len(), 1);
    assert_eq!(saved.files["a"].text.as_deref(), Some("first"));
    assert!(saved.resolve(import(&page["capture"])).is_none());

    log.records.push(decision);
    log.records.push(Record::Observation {
        id: "cmd".into(),
        result: json!({"exit":1}).to_string(),
        files: None,
    });
    assert!(
        Workspace::load(&log)
            .unwrap()
            .resolve(import(&page["capture"]))
            .is_none()
    );
    if let Record::Observation {
        files: Some(data), ..
    } = &mut log.records[1]
    {
        data["a"] = output("changed");
    }
    assert!(Workspace::load(&log).is_err());
}

#[test]
fn insufficient_journal_space_withholds_the_entire_capture() {
    let mut log = journal();
    log.records.push(Record::Attachment {
        result: "x".repeat(60 * 1024),
    });
    let mut page = json!({});
    capture(
        &mut page,
        &json!(["a"]),
        &json!({"a":output(&"a".repeat(2048))}),
        &log,
    )
    .unwrap();
    assert_eq!(page, json!({"omitted":"capture_limit"}));
}
