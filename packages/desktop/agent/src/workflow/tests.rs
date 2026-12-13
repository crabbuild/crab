use super::*;

#[test]
fn advanced_document_fields_survive_visual_edits() {
    let source = json!({
        "vars": [{"message": "hello"}],
        "artifacts": {"model": {"path": "model.bin"}},
        "defaults": {"env": "empty", "retry": {"max_attempts": 3}},
        "plots": [{"scores.csv": {"x": "epoch", "y": "loss"}}],
        "stages": {"train": {
            "cmd": "echo hello", "env": ["PATH"],
            "retry": {"max_attempts": 2}, "resources": {"cpu": 2},
            "metrics": ["scores.json"], "persist": true,
            "on_cache_hit": "echo cached", "side_effects": true,
            "outs": [{"path": "file: with # syntax", "remote": "archive"}]
        }}
    });
    let mut payload = yaml_to_payload("crab.yaml", &source).unwrap();
    payload.stages[0].cmd.value = "echo updated".into();
    let saved: Value = serde_yaml::from_str(&payload_to_yaml(&payload).unwrap()).unwrap();
    let mut expected = source;
    expected["stages"]["train"]["cmd"] = json!("echo updated");
    assert_eq!(saved, expected);
    assert_eq!(
        crab_workflow::parse_yaml(&serde_yaml::to_string(&saved).unwrap()).unwrap(),
        crab_workflow::parse_yaml(&serde_yaml::to_string(&expected).unwrap()).unwrap()
    );
}

#[test]
fn advanced_foreach_and_named_groups_can_be_loaded_and_saved() {
    let source = json!({"stages": {"prepare": {
        "foreach": ["a", "b"], "do": {"cmd": "echo ${item}", "outs": ["${item}.out"]}
    }}, "workflows": {"release": {"stages": {"publish": {"cmd": "echo publish"}}}}});
    let payload = yaml_to_payload("crab.yaml", &source).unwrap();
    let saved: Value = serde_yaml::from_str(&payload_to_yaml(&payload).unwrap()).unwrap();
    assert_eq!(saved, source);
}

#[test]
fn expanded_templates_and_output_settings_keep_runtime_meaning() {
    let source = json!({"defaults": {"env": "empty", "retry": {"max_attempts": 2}}, "stages": {
        "prepare": {"foreach": ["a", "b"], "do": {"cmd": "echo ${item}", "outs": [{"${item}.out": {"cache": false, "push": false}}]}},
        "build": {"matrix": {"os": ["linux", "mac"], "arch": ["arm", "x64"]}, "cmd": "echo ${item.os} ${item.arch}", "outs": ["${item.os}-${item.arch}.out"]}
    }});
    let text = serde_yaml::to_string(&source).unwrap();
    let mut payload = yaml_to_payload("crab.yaml", &source).unwrap();
    payload.resolve(Path::new("crab.yaml"), &text).unwrap();
    assert_eq!(payload.executions.len(), 6);
    let saved = payload_to_yaml(&payload).unwrap();
    assert_eq!(
        crab_workflow::parse_yaml(&text).unwrap(),
        crab_workflow::parse_yaml(&saved).unwrap()
    );
}

#[test]
fn authored_expanded_names_keep_their_own_source() {
    let source = json!({"stages": {
        "prepare": {"cmd": "true"}, "prepare@manual": {"cmd": "true"},
        "train": {"foreach": ["x"], "do": {"cmd": "echo ${item}"}},
        "train@manual": {"cmd": "true"}
    }});
    let text = serde_yaml::to_string(&source).unwrap();
    let mut payload = yaml_to_payload("crab.yaml", &source).unwrap();
    payload.resolve(Path::new("crab.yaml"), &text).unwrap();
    let sources: std::collections::BTreeMap<_, _> = payload
        .executions
        .iter()
        .map(|stage| (stage.name.as_str(), stage.source.as_str()))
        .collect();
    assert_eq!(
        sources,
        std::collections::BTreeMap::from([
            ("prepare", "prepare"),
            ("prepare@manual", "prepare@manual"),
            ("train@x", "train"),
            ("train@manual", "train@manual")
        ])
    );
}

#[tokio::test]
async fn rejected_visual_save_leaves_original_bytes_intact() {
    let dir = tempfile::tempdir().unwrap();
    let original = "stages:\n  train:\n    cmd: echo original\n";
    let path = dir.path().join("crab.yaml");
    std::fs::write(&path, original).unwrap();
    let yaml: Value = serde_yaml::from_str(original).unwrap();
    let mut payload = yaml_to_payload("crab.yaml", &yaml).unwrap();
    payload.stages[0]
        .extra
        .insert("unsupported_policy".into(), json!(true));
    assert!(
        workflow_save(
            dir.path(),
            WorkflowSaveParams {
                repo_id: "test".into(),
                workflow: payload
            }
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[tokio::test]
async fn save_publishes_validated_document_and_create_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let source = json!({"stages": {"train": {"cmd": "echo original"}}});
    let mut payload = yaml_to_payload("crab.yaml", &source).unwrap();
    payload.stages[0].cmd.value = "echo updated".into();
    workflow_save(
        dir.path(),
        WorkflowSaveParams {
            repo_id: "test".into(),
            workflow: payload,
        },
    )
    .await
    .unwrap();
    assert!(
        workflow_create(
            dir.path(),
            WorkflowCreateParams {
                repo_id: "test".into(),
                path: "crab.yaml".into()
            }
        )
        .await
        .is_err()
    );
    let loaded = workflow_get(
        dir.path(),
        WorkflowGetParams {
            repo_id: "test".into(),
            path: "crab.yaml".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(loaded["stages"][0]["cmd"]["value"], "echo updated");
    assert_eq!(loaded["executions"][0]["name"], "train");
}

#[test]
fn command_forms_preserve_argument_boundaries() {
    for command in [
        json!("echo first\necho second"),
        json!({ "argv": ["node", "-e", "console.log('hello world')", "quoted \"value\""] }),
        json!(["echo first", "echo second"]),
    ] {
        let yaml = json!({ "stages": { "report": { "cmd": command } } });
        let payload = yaml_to_payload("crab.yaml", &yaml).unwrap();
        let saved = payload_to_yaml(&payload).unwrap();
        let restored: Value = serde_yaml::from_str(&saved).unwrap();
        assert_eq!(restored["stages"]["report"]["cmd"], command);
    }
}
