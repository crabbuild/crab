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
fn listing_cursor_binds_the_raw_boundary_to_one_directory_and_revision() {
    let mut log = journal();
    let boundary = b"src/\xff.key";
    let mut page = listing_page(BTreeSet::new(), Some(boundary), "src", 2, 1);
    let after = page
        .as_object_mut()
        .unwrap()
        .remove("listing_after")
        .unwrap();
    log.records.push(Record::Observation {
        id: "list".into(),
        result: page.to_string(),
        files: None,
        listing_after: Some(after.as_str().unwrap().into()),
        workspace_snapshot: None,
    });
    assert_eq!(listing_boundary(&log, 1, "src", 2).unwrap(), boundary);
    for (cursor, directory, revision) in [(0, "src", 2), (2, "src", 2), (1, "", 2), (1, "src", 3)] {
        assert!(listing_boundary(&log, cursor, directory, revision).is_none());
    }
}

#[test]
fn listing_byte_limit_seeks_from_the_last_returned_path() {
    let paths: Vec<_> = (0..64)
        .map(|n| format!("{n:02}-{}", "\"".repeat(200)))
        .collect();
    let page = listing_page(
        paths.iter().map(String::as_str).collect(),
        Some(b"z"),
        "",
        0,
        3,
    );
    let files = page["files"].as_array().unwrap();
    assert!(files.len() < 64);
    assert!(page["files"].to_string().len() <= 8192);
    assert_eq!(
        page["listing_after"],
        STANDARD.encode(&paths[files.len() - 1])
    );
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
        continuation: None,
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
        listing_after: None,
        workspace_snapshot: None,
    });
    let saved = Workspace::load(&log).unwrap();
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
    assert!(matches!(
        saved.resolve(import(&json!("wrong"))),
        Err("capture_unavailable")
    ));
    let Ok(Tool::EditFiles { edits, .. }) = saved.resolve(import(&page["capture"])) else {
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
    assert!(saved.clone().apply(&edits, &bases).is_err());
    bases.get_mut("a").unwrap().mode = 0o100644;
    let saved = saved.apply(&edits, &bases).unwrap();
    assert_eq!(saved.files.len(), 1);
    assert_eq!(saved.files["a"].text.as_deref(), Some("first"));
    assert!(saved.resolve(import(&page["capture"])).is_err());

    log.records.push(decision);
    log.records.push(Record::Observation {
        id: "cmd".into(),
        result: json!({"exit":1}).to_string(),
        files: None,
        listing_after: None,
        workspace_snapshot: None,
    });
    assert!(
        Workspace::load(&log)
            .unwrap()
            .resolve(import(&page["capture"]))
            .is_err()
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

fn replace(original: &str, find: &str, text: &str) -> Edit {
    serde_json::from_value(json!({
        "path":"a", "expected":blake3::hash(original.as_bytes()).to_string(),
        "delete":false,"find":find,"text":text
    }))
    .unwrap()
}

#[test]
fn replacement_requires_one_exact_match_and_preserves_surrounding_bytes() {
    let original = "αaaaβ\r\nα";
    let reads = BTreeMap::from([("a".into(), original.into())]);
    for (find, text, refusal) in [
        ("α", "b", EditRefusal::AmbiguousText),
        ("aa", "b", EditRefusal::AmbiguousText),
        ("β\n", "b", EditRefusal::TextNotFound),
        ("", "b", EditRefusal::InvalidReplacement),
        ("β", "β", EditRefusal::InvalidReplacement),
    ] {
        assert_eq!(
            replace(original, find, text).replacement(&reads, &[]),
            Err(refusal)
        );
    }
    let mut edit = replace(original, "aaa", "");
    assert_eq!(edit.replacement(&reads, &[]).unwrap(), "αβ\r\nα");
    edit.delete = true;
    assert_eq!(
        edit.replacement(&reads, &[]),
        Err(EditRefusal::InvalidReplacement)
    );
    for find in [Value::Null, json!(123)] {
        assert!(
            serde_json::from_value::<Edit>(json!({
                "path":"a","expected":"absent","delete":false,"find":find,"text":"whole"
            }))
            .is_err()
        );
    }
}

fn base() -> BTreeMap<String, Base> {
    BTreeMap::from([(
        "a".into(),
        Base {
            oid: None,
            mode: 0o100644,
            encoded_bytes: 4,
        },
    )])
}

#[test]
fn restoring_a_passage_keeps_only_the_other_changes_and_frees_review_space() {
    let original = "α\r\n".repeat(3900);
    let mut bases = base();
    let file = bases.get_mut("a").unwrap();
    file.oid = Some(
        crab_git::pointer_intent::blob_id(original.as_bytes())
            .unwrap()
            .to_string(),
    );
    file.encoded_bytes = json!(original).to_string().len();
    let mut edit = replace(&original, "", "short");
    edit.find = None;
    let mut saved = Workspace::default().apply(&[edit], &bases).unwrap();
    saved.reads.insert("a".into(), "short".into());
    bases.insert("b".into(), base().remove("a").unwrap());
    let mut create = replace("", "", &"b".repeat(8192));
    create.path = "b".into();
    create.expected = "absent".into();
    create.find = None;
    let restored = saved
        .apply(&[replace("short", "short", &original), create], &bases)
        .unwrap();
    assert_eq!(restored.revision, 2);
    assert_eq!(
        restored
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["b"]
    );
    assert_eq!(restored.review_pages().unwrap()[0].range, 0..1);
}

#[test]
fn import_distinguishes_an_empty_executable_from_a_deleted_file() {
    let mut bases = base();
    let file = bases.get_mut("a").unwrap();
    file.oid = Some(crab_git::pointer_intent::blob_id(b"").unwrap().to_string());
    file.encoded_bytes = 2;
    file.mode = 0o100755;
    let mut edit = replace("", "", "");
    edit.find = None;
    edit.delete = true;
    let deleted = Workspace::default().apply(&[edit], &bases).unwrap();
    assert!(deleted.files["a"].text.is_none());
    let mut import = replace("", "", "");
    import.find = None;
    import.expected = "absent".into();
    import.imported_mode = Some(0o100755);
    let restored = deleted.apply(&[import], &bases).unwrap();
    assert!(restored.files.is_empty());
}

#[test]
fn disjoint_passages_use_original_offsets_and_one_manifest_revision() {
    let original = "αredblue\r\nend";
    let mut saved = Workspace::default();
    saved.reads.insert("a".into(), original.into());
    // "blue" appears in a replacement too. It is unique in the source.
    let mut edits = [
        replace(original, "red", "blueberry"),
        replace(original, "end", "🍓"),
        replace(original, "blue", ""),
    ];
    let changed = saved.clone().apply(&edits, &base()).unwrap();
    assert_eq!(changed.files["a"].text.as_deref(), Some("αblueberry\r\n🍓"));
    assert_eq!(changed.revision, 1);
    edits.reverse();
    let reversed = saved.apply(&edits, &base()).unwrap();
    assert_eq!(reversed.digest().unwrap(), changed.digest().unwrap());
}

#[test]
fn conflicting_passages_cannot_change_the_read_or_mix_file_versions() {
    let source = "abc";
    let mut saved = Workspace::default();
    saved.reads.insert("a".into(), source.into());
    let first = || replace(source, "ab", "x");
    let mut whole = first();
    whole.find = None;
    let mut delete = first();
    delete.find = None;
    delete.delete = true;
    delete.text.clear();
    for (edits, refusal) in [
        (
            [first(), replace(source, "bc", "y")],
            EditRefusal::ConflictingEdits,
        ),
        ([first(), first()], EditRefusal::ConflictingEdits),
        ([whole, first()], EditRefusal::ConflictingEdits),
        ([first(), delete], EditRefusal::ConflictingEdits),
        (
            [first(), replace("other", "c", "z")],
            EditRefusal::StaleFile,
        ),
        (
            [first(), replace(source, "x", "y")],
            EditRefusal::TextNotFound,
        ),
        (
            [replace(source, "a", "ab"), replace(source, "b", "")],
            EditRefusal::InvalidReplacement,
        ),
    ] {
        assert_eq!(saved.clone().apply(&edits, &base()).err(), Some(refusal));
    }
}

#[test]
fn review_pages_keep_escaped_files_whole_and_bound_the_guest_overlay() {
    let mut saved = Workspace::default();
    assert!(saved.review_pages().unwrap()[0].range.is_empty());
    for name in ["a", "b", "c"] {
        let edit = Edit {
            path: name.into(),
            expected: "unused".into(),
            delete: false,
            text: "\"".repeat(3200),
            find: None,
            imported_mode: None,
        };
        let base = Base {
            oid: Some("a".repeat(40)),
            mode: 0o100644,
            encoded_bytes: 7002,
        };
        saved = saved
            .apply(&[edit], &BTreeMap::from([(name.into(), base)]))
            .unwrap();
    }
    assert_eq!(
        saved.review_pages().unwrap(),
        [0..1, 1..2, 2..3].map(|range| ReviewGroup {
            range,
            split: false
        })
    );
    let mut extra = saved.files["a"].clone();
    extra.base.encoded_bytes = 19000;
    let mut oversized = Workspace::default();
    oversized.files.insert("a".into(), extra);
    assert_eq!(
        oversized.review_pages().unwrap(),
        [ReviewGroup {
            range: 0..1,
            split: true
        }]
    );
    oversized.files.get_mut("a").unwrap().base.encoded_bytes = 24 * 1024;
    assert!(oversized.review_pages().is_none());

    let edit = serde_json::from_value(json!({
        "path":"d", "expected":"absent", "text":"x".repeat(7000), "delete":false
    }))
    .unwrap();
    let bases = BTreeMap::from([("d".into(), base().remove("a").unwrap())]);
    assert!(matches!(
        saved.apply(&[edit], &bases),
        Err(EditRefusal::ReviewLimit)
    ));
}

#[test]
fn replacement_rechecks_the_expanded_file() {
    for (original, replacement) in [
        ("x".repeat(FILE_BYTES - 1) + "!", "!!"),
        ("password=!".into(), "example-only"),
    ] {
        let edit = replace(&original, "!", replacement);
        let mut saved = Workspace::default();
        saved.reads.insert("a".into(), original);
        assert!(matches!(
            saved.apply(&[edit], &base()),
            Err(EditRefusal::InvalidOrOverlappingEdits)
        ));
    }
}

#[test]
fn byte_windows_preserve_unicode_and_escaped_line_endings() {
    let source = "✓\r\n\"\\\t".repeat(7000);
    assert!(window(&source, Some(0), None).is_none());
    assert!(window(&source, Some(1), Some(0)).is_none());
    assert!(window(&source, None, Some(1)).is_none());
    assert_eq!(window(&source, Some(2), None).unwrap().start, 5);
    let mut joined = String::new();
    while let Some(part) = window(&source, None, Some(joined.len())) {
        assert!(!part.is_empty());
        assert!(json!(&source[part.clone()]).to_string().len() <= 4098);
        joined.push_str(&source[part]);
    }
    assert_eq!(source, joined);
}

#[test]
fn incompressible_text_cannot_consume_the_entire_review() {
    let mut bytes = vec![0; 32 * 1024];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    let text = STANDARD.encode(bytes);
    assert!(text.len() < FILE_BYTES);
    assert!(AgentText::new(text).is_none());
}

#[test]
fn packed_reads_require_a_single_bounded_zlib_stream() {
    let source = "x".repeat(FILE_BYTES);
    let Some(AgentText::Packed { zlib, .. }) = AgentText::new(source.clone()) else {
        panic!("expected a packed file");
    };
    assert_eq!(unpack(&zlib), Some(source.clone()));
    assert!(unpack(&zlib[..zlib.len() - 4]).is_none());
    let mut trailing = STANDARD.decode(zlib).unwrap();
    trailing.push(0);
    assert!(unpack(&STANDARD.encode(trailing)).is_none());
    assert!(AgentText::new(source + "x").is_none());
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&vec![b'x'; FILE_BYTES + 1]).unwrap();
    assert!(unpack(&STANDARD.encode(encoder.finish().unwrap())).is_none());
}

#[test]
fn replay_checks_each_excerpt_and_allows_only_seen_passages() {
    let mut log = journal();
    let source = format!(
        "first\n{}\nsecret line\n{}\nlast\n",
        "x".repeat(12000),
        "y".repeat(12000)
    );
    let Some(AgentText::Packed { zlib, .. }) = AgentText::new(source.clone()) else {
        panic!("expected a packed file");
    };
    let version = blake3::hash(source.as_bytes()).to_string();
    for (start, workspace_snapshot) in [(1, Some(zlib)), (5, None)] {
        let range = window(&source, Some(start), None).unwrap();
        let id = start.to_string();
        log.records.push(Record::Decision {
            continuation: None,
            part: Part::ToolCall {
                id: id.clone(),
                name: "read_workspace".into(),
                arguments: json!({"path":"a","start":start}),
            },
            usage: Default::default(),
        });
        log.records.push(Record::Observation {
            id,
            result: json!({"workspace_path":"a","revision":0,"text":&source[range.clone()],"offset":range.start,
                "version":version,"truncated":true})
            .to_string(),
            files: None,
            listing_after: None,
            workspace_snapshot,
        });
    }
    let saved = Workspace::load(&log).unwrap();
    for find in ["secret line", "not present"] {
        let attempt = replace(&source, find, "changed");
        assert!(matches!(
            saved.clone().apply(&[attempt], &base()),
            Err(EditRefusal::PassageRequired)
        ));
    }
    let mut overwrite = replace(&source, "last", "changed");
    overwrite.find = None;
    assert!(matches!(
        saved.clone().apply(&[overwrite], &base()),
        Err(EditRefusal::PassageRequired)
    ));
    let edits = [
        replace(&source, "first", "one"),
        replace(&source, "last", "two"),
    ];
    let changed = saved.apply(&edits, &base()).unwrap();
    let expected = source.replace("first", "one").replace("last", "two");
    assert_eq!(changed.files["a"].text.as_deref(), Some(expected.as_str()));
    assert!(changed.windows.is_empty());
    if let Record::Observation { result, .. } = &mut log.records[3] {
        *result = result.replace("last", "other");
    }
    assert!(Workspace::load(&log).is_err());
}

#[test]
fn workspace_history_distinguishes_empty_and_missing_without_private_bytes() {
    for text in [None, Some(String::new()), Some("\"\\\r\n".repeat(2900))] {
        let version = text.as_ref().map_or_else(
            || "absent".into(),
            |value| blake3::hash(value.as_bytes()).to_string(),
        );
        let path = "x".repeat(240);
        let result = json!({"workspace_path":path,"revision":3,"version":version,"text":text});
        let observation = Record::Observation {
            id: "read".into(),
            result: result.to_string(),
            files: None,
            listing_after: None,
            workspace_snapshot: Some("not part of the read".into()),
        };
        let event = views::AgentEvent::project(42, &observation).unwrap();
        assert_eq!(
            json!(event),
            json!({"type":"workspace_read","seq":42,"revision":3,
            "path":path,"version":version,"text":text,"offset":null,"next":null})
        );
        assert!(serde_json::to_vec(&event).unwrap().len() < 32 * 1024 - 256);
    }
}

#[test]
fn model_versions_bind_a_verified_read_to_its_path_and_revision_across_replay() {
    let mut log = journal();
    let version = blake3::hash(b"old").to_string();
    let result =
        json!({"workspace_path":"a","revision":0,"text":"old","version":version}).to_string();
    log.records.push(Record::Decision {
        continuation: None,
        part: Part::ToolCall {
            id: "read".into(),
            name: "read_workspace".into(),
            arguments: json!({"path":"a"}),
        },
        usage: Default::default(),
    });
    // The public event position includes pauses, even though the model skips them.
    log.records
        .push(Record::Interrupted(crate::cells::agents::Failure::Worker));
    log.records.push(Record::Observation {
        id: "read".into(),
        result: result.clone(),
        files: None,
        listing_after: None,
        workspace_snapshot: None,
    });
    let mut model = ModelWorkspace::default();
    let shown: Value = serde_json::from_str(&model.model_read(&result, 3).unwrap()).unwrap();
    assert_eq!(shown["version"], "read-3");
    log.records.push(log.records[0].clone());
    log.records.push(log.records[2].clone());
    assert_eq!(model.model_read(&result, 5).unwrap(), shown.to_string());
    let saved = Workspace::load(&log).unwrap();
    let edit = |path: &str, expected: &str, revision: u32| {
        gateway::tool(
            "edit_files",
            &json!({"revision":revision,"edits":[
                {"path":path,"expected":expected,"find":"old","text":"new","delete":false}
            ]}),
        )
        .unwrap()
    };
    for (path, expected) in [
        ("a", "read-2"),
        ("b", "read-3"),
        ("a", "wrong"),
        ("a", "read-5"),
    ] {
        assert!(matches!(
            saved.resolve(edit(path, expected, 0)),
            Err("stale_file")
        ));
    }
    let Ok(Tool::EditFiles { edits, .. }) = saved.resolve(edit("a", "read-3", 0)) else {
        panic!("missing verified version");
    };
    assert_eq!(edits[0].expected, version);
    let changed = saved.apply(&edits, &base()).unwrap();
    assert!(matches!(
        changed.resolve(edit("a", "read-3", 0)),
        Err("stale_revision")
    ));
    assert!(matches!(
        changed.resolve(edit("a", "read-3", 1)),
        Err("stale_file")
    ));
}

#[test]
fn repeated_reads_cannot_rebind_a_reference_to_different_bytes() {
    let mut model = ModelWorkspace::default();
    let page = |revision: u32, text: &str| {
        json!({"revision":revision,"workspace_path":"a","text":text,
        "version":blake3::hash(text.as_bytes()).to_string()})
        .to_string()
    };
    model.model_read(&page(0, "one"), 3).unwrap();
    assert!(model.model_read(&page(0, "two"), 6).is_err());
    let next = model.model_read(&page(1, "two"), 9).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&next).unwrap()["version"],
        "read-9"
    );
}

#[test]
fn import_corrections_exclude_unread_unrequested_and_stale_versions() {
    let mut model = ModelWorkspace::default();
    for (path, seq) in [("a", 3), ("other", 6)] {
        let read =
            json!({"workspace_path":path,"revision":0,"text":"old","version":"private digest"});
        model.model_read(&read.to_string(), seq).unwrap();
    }
    let args = json!({"revision":0,"files":[{"path":"a"},{"path":"unread"}]});
    let refused = json!({"revision":0,"omitted":"stale_file"});
    let Ok(first) = model.model_edit(&args, &refused.to_string()) else {
        panic!("expected a correction");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&first).unwrap(),
        json!({"revision":0,"omitted":"stale_file","expected_by_path":{"a":"read-3"}})
    );
    let moved = json!({"revision":1,"omitted":"stale_revision"});
    let Ok(second) = model.model_edit(&args, &moved.to_string()) else {
        panic!("expected a fresh read");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&second).unwrap()["expected_by_path"],
        json!({})
    );
}

#[test]
fn replacement_replays_only_a_verified_read_at_the_same_path_and_revision() {
    let mut log = journal();
    let mut edit = replace("old", "old", "new");
    log.records.push(Record::Decision {
        continuation: None,
        part: Part::ToolCall {
            id: "read".into(),
            name: "read_workspace".into(),
            arguments: json!({"path":"a"}),
        },
        usage: Default::default(),
    });
    log.records.push(Record::Observation {
        id: "read".into(),
        result: json!({"workspace_path":"a","revision":0,"text":"old","version":edit.expected})
            .to_string(),
        files: None,
        listing_after: None,
        workspace_snapshot: None,
    });
    let saved = Workspace::load(&log).unwrap();
    assert_eq!(
        saved.digest().unwrap(),
        Workspace::default().digest().unwrap()
    );
    assert_eq!(
        replace("wrong", "old", "new").replacement(&saved.reads, &[]),
        Err(EditRefusal::StaleFile)
    );
    edit.path = "b".into();
    assert_eq!(
        edit.replacement(&saved.reads, &[]),
        Err(EditRefusal::WorkspaceReadRequired)
    );
    edit.path = "a".into();
    let changed = saved.apply(&[edit], &base()).unwrap();
    assert_eq!(changed.files["a"].text.as_deref(), Some("new"));
    assert!(changed.reads.is_empty());
    let original = log.records[1].clone();
    for field in ["workspace_path", "text"] {
        let mut record = original.clone();
        let Record::Observation { result, .. } = &mut record else {
            panic!("expected the read receipt");
        };
        let mut page: Value = serde_json::from_str(result).unwrap();
        page[field] = json!("tampered");
        *result = page.to_string();
        log.records[1] = record;
        assert!(Workspace::load(&log).is_err(), "{field}");
    }
}
