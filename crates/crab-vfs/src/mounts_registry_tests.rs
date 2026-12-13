use super::*;

fn sample_entry(mountpoint: &str, pid: u32) -> MountEntry {
    MountEntry {
        mountpoint: mountpoint.to_owned(),
        source: "crab://bucket/ml-models".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid,
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "ml-models".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    }
}

#[test]
fn serialize_deserialize_roundtrip() {
    let entries = vec![
        sample_entry("/mnt/models", 12345),
        sample_entry("/mnt/code", 67890),
    ];

    let json = serde_json::to_string_pretty(&entries).unwrap();
    let parsed: Vec<MountEntry> = serde_json::from_str(&json).unwrap();

    assert_eq!(entries, parsed);
}

#[test]
fn serialize_matches_expected_schema() {
    let entry = sample_entry("/mnt/models", 12345);
    let json = serde_json::to_string_pretty(&[&entry]).unwrap();

    // Verify the JSON contains the expected field names.
    assert!(json.contains("\"mountpoint\""));
    assert!(json.contains("\"source\""));
    assert!(json.contains("\"ref\""));
    assert!(json.contains("\"pid\""));
    assert!(json.contains("\"start_time\""));
    assert!(json.contains("\"read_only\""));
    assert!(json.contains("\"name\""));

    // Verify the "ref" field is serialized correctly (not "git_ref").
    assert!(!json.contains("\"git_ref\""));
}

#[test]
fn deserialize_from_expected_json() {
    let json = r#"[
            {
                "mountpoint": "/mnt/models",
                "source": "crab://bucket/ml-models",
                "ref": "refs/heads/main",
                "pid": 12345,
                "start_time": "2024-01-15T10:30:00Z",
                "read_only": false,
                "name": "ml-models"
            }
        ]"#;

    let entries: Vec<MountEntry> = serde_json::from_str(json).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].mountpoint, "/mnt/models");
    assert_eq!(entries[0].git_ref, "refs/heads/main");
    assert_eq!(entries[0].pid, 12345);
    assert!(!entries[0].read_only);
    assert_eq!(entries[0].backend, None);
    assert_eq!(entries[0].log_path, None);
    assert_eq!(entries[0].control_endpoint, None);
}

#[test]
fn add_entry_creates_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    let entry = sample_entry("/mnt/models", 1234);
    add_entry(&path, entry.clone()).unwrap();

    let entries = read_entries(&path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0], entry);
}

#[test]
#[cfg(unix)]
fn add_entry_writes_private_registry_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts").join("mounts.json");

    add_entry(&path, sample_entry("/mnt/models", 1234)).unwrap();

    let dir_mode = std::fs::metadata(path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    let lock_mode = std::fs::metadata(path.with_extension("json.lock"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);
    assert_eq!(lock_mode, 0o600);
}

#[test]
fn add_entry_appends() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();
    add_entry(&path, sample_entry("/mnt/b", 200)).unwrap();

    let entries = read_entries(&path).unwrap();
    assert_eq!(entries.len(), 2);
}

#[test]
fn add_entry_replaces_same_mountpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();
    add_entry(&path, sample_entry("/mnt/a", 200)).unwrap();

    let entries = read_entries(&path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pid, 200);
}

#[test]
fn remove_entry_by_mountpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();
    add_entry(&path, sample_entry("/mnt/b", 200)).unwrap();

    let removed = remove_entry(&path, "/mnt/a").unwrap();
    assert!(removed);

    let entries = read_entries(&path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].mountpoint, "/mnt/b");
}

#[test]
fn owner_cleanup_preserves_replacements_and_ignores_ref_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");
    let owner = sample_entry("/mnt/a", 100);
    for field in ["pid", "start_time", "control_endpoint"] {
        let mut replacement = owner.clone();
        match field {
            "pid" => replacement.pid += 1,
            "start_time" => replacement.start_time.push('1'),
            _ => replacement.control_endpoint = Some("unix:/new-owner.sock".into()),
        }
        add_entry(&path, replacement.clone()).unwrap();
        assert!(!remove_owned_entry(&path, &owner).unwrap(), "{field}");
        assert_eq!(list_entries(&path).unwrap(), vec![replacement], "{field}");
    }
    let mut switched = owner.clone();
    switched.git_ref = "refs/heads/other".into();
    add_entry(&path, switched).unwrap();
    assert!(remove_owned_entry(&path, &owner).unwrap());
    assert!(list_entries(&path).unwrap().is_empty());
}

#[test]
fn log_attachment_preserves_view_updates_and_rejects_replaced_owners() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");
    let log = tmp.path().join("helper.log");
    let owner = sample_entry("/mnt/a", 100);
    for field in ["pid", "start_time", "control_endpoint"] {
        let mut replacement = owner.clone();
        match field {
            "pid" => replacement.pid += 1,
            "start_time" => replacement.start_time.push('1'),
            _ => replacement.control_endpoint = Some("unix:/new-owner.sock".into()),
        }
        add_entry(&path, replacement.clone()).unwrap();
        assert!(!set_owned_log_path(&path, &owner, &log).unwrap(), "{field}");
        assert_eq!(list_entries(&path).unwrap(), vec![replacement], "{field}");
    }
    let mut switched = owner.clone();
    switched.git_ref = "refs/heads/other".into();
    add_entry(&path, switched.clone()).unwrap();
    assert!(set_owned_log_path(&path, &owner, &log).unwrap());
    switched.log_path = Some(log.display().to_string());
    assert_eq!(list_entries(&path).unwrap(), vec![switched]);
    assert!(remove_owned_entry(&path, &owner).unwrap());
}

#[test]
fn remove_entry_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();

    let removed = remove_entry(&path, "/mnt/nonexistent").unwrap();
    assert!(!removed);
}

#[test]
fn remove_entry_by_pid_works() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();
    add_entry(&path, sample_entry("/mnt/b", 200)).unwrap();

    let removed = remove_entry_by_pid(&path, 100).unwrap();
    assert!(removed);

    let entries = read_entries(&path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pid, 200);
}

#[test]
fn read_entries_empty_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");
    fs::write(&path, "").unwrap();

    let entries = read_entries(&path).unwrap();
    assert!(entries.is_empty());
}

#[test]
fn read_entries_nonexistent_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("nonexistent.json");

    let entries = read_entries(&path).unwrap();
    assert!(entries.is_empty());
}

#[test]
fn derive_name_from_remote_url() {
    assert_eq!(
        derive_name_from_source("crab://bucket/ml-models"),
        "ml-models"
    );
    assert_eq!(derive_name_from_source("s3://bucket/org/data"), "data");
    assert_eq!(derive_name_from_source("gs://bucket/repo/"), "repo");
}

#[test]
fn derive_name_from_local_path() {
    assert_eq!(derive_name_from_source("/home/user/my-repo"), "my-repo");
    assert_eq!(derive_name_from_source("/path/to/project/"), "project");
    assert_eq!(derive_name_from_source("./relative/repo"), "repo");
}

#[test]
fn now_iso8601_format() {
    let ts = now_iso8601().unwrap();
    // Should match YYYY-MM-DDTHH:MM:SSZ pattern.
    assert_eq!(ts.len(), 20);
    assert!(ts.ends_with('Z'));
    assert_eq!(&ts[4..5], "-");
    assert_eq!(&ts[7..8], "-");
    assert_eq!(&ts[10..11], "T");
    assert_eq!(&ts[13..14], ":");
    assert_eq!(&ts[16..17], ":");
}

#[test]
fn format_known_timestamp() {
    // 2024-01-15T10:30:00Z = 1705314600 seconds since epoch.
    let ts = format_unix_timestamp(1_705_314_600).unwrap();
    assert_eq!(ts, "2024-01-15T10:30:00Z");
}

#[test]
fn format_timestamp_rejects_out_of_range_seconds() {
    for seconds in [253_402_300_800, u64::MAX] {
        assert!(matches!(
            format_unix_timestamp(seconds),
            Err(crab_types::time::TimestampError::OutOfRange)
        ));
    }
}

#[test]
fn format_epoch() {
    let ts = format_unix_timestamp(0).unwrap();
    assert_eq!(ts, "1970-01-01T00:00:00Z");
}

#[test]
fn list_entries_with_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mounts.json");

    add_entry(&path, sample_entry("/mnt/a", 100)).unwrap();
    add_entry(&path, sample_entry("/mnt/b", 200)).unwrap();

    let entries = list_entries(&path).unwrap();
    assert_eq!(entries.len(), 2);
}
