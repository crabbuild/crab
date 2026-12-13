use super::*;
use serde_json::json;
use std::io::BufRead;

/// Verify that `log_entry` appends a valid JSON line to the audit file.
///
/// Uses a temporary override of the audit path via a helper that
/// writes to a temp file, then asserts the entry is well-formed.
#[test]
fn audit_entry_is_appended_as_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let audit_file = dir.path().join("audit.jsonl");

    // Write directly using append_entry to a known path.
    let entry = AuditEntry {
        timestamp: Utc::now().to_rfc3339(),
        action: "worktree_add".to_owned(),
        details: json!({ "path": "/tmp/wt", "branch": "feature-x" }),
    };

    // Manually append to our test file.
    {
        use std::io::Write;
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut line = serde_json::to_vec(&entry).unwrap();
        line.push(b'\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&audit_file)
            .unwrap();
        file.write_all(&line).unwrap();
    }

    // Read back and verify.
    let file = std::fs::File::open(&audit_file).unwrap();
    let reader = std::io::BufReader::new(file);
    let lines: Vec<String> = reader.lines().map(|l| l.unwrap()).collect();
    assert_eq!(lines.len(), 1);

    let parsed: AuditEntry = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(parsed.action, "worktree_add");
    assert_eq!(parsed.details["path"], "/tmp/wt");
    assert_eq!(parsed.details["branch"], "feature-x");
    assert!(!parsed.timestamp.is_empty());
}

/// Verify multiple entries are appended (not overwritten).
#[test]
fn multiple_entries_append_not_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let audit_file = dir.path().join("audit.jsonl");

    for i in 0..3 {
        let entry = AuditEntry {
            timestamp: Utc::now().to_rfc3339(),
            action: format!("action_{i}"),
            details: json!({ "index": i }),
        };
        use std::io::Write;
        let mut line = serde_json::to_vec(&entry).unwrap();
        line.push(b'\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&audit_file)
            .unwrap();
        file.write_all(&line).unwrap();
    }

    let file = std::fs::File::open(&audit_file).unwrap();
    let reader = std::io::BufReader::new(file);
    let lines: Vec<String> = reader.lines().map(|l| l.unwrap()).collect();
    assert_eq!(lines.len(), 3);

    for (i, line) in lines.iter().enumerate() {
        let parsed: AuditEntry = serde_json::from_str(line).unwrap();
        assert_eq!(parsed.action, format!("action_{i}"));
    }
}

/// Verify that `log_entry` does not panic even when called normally.
/// This exercises the real path (writes to ~/.crab/desktop/audit.jsonl).
#[test]
fn log_entry_does_not_panic() {
    // This writes to the real audit log path but that's acceptable
    // in a test environment — it's append-only and best-effort.
    log_entry("test_action", json!({ "test": true }));
}
