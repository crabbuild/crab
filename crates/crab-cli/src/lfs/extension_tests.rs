use super::*;

#[test]
fn parse_extensions_reads_lfs_extension_config() {
    let raw = b"lfs.extension.foo.clean\nfoo-clean %f\0\
            lfs.extension.foo.smudge\nfoo-smudge %f\0\
            lfs.extension.foo.priority\n2\0\
            lfs.extension.bar.priority\n1\0\
            lfs.extension.bar.clean\nbar-clean\0";

    let extensions = parse_extensions(raw);

    assert_eq!(
        extensions.get("foo"),
        Some(&LfsExtension {
            name: "foo".to_owned(),
            clean: "foo-clean %f".to_owned(),
            smudge: "foo-smudge %f".to_owned(),
            priority: 2,
        })
    );
}

#[test]
fn sorted_extensions_orders_by_priority() {
    let mut extensions = BTreeMap::new();
    extensions.insert(
        "z".to_owned(),
        LfsExtension {
            name: "z".to_owned(),
            priority: 3,
            ..LfsExtension::default()
        },
    );
    extensions.insert(
        "a".to_owned(),
        LfsExtension {
            name: "a".to_owned(),
            priority: 2,
            ..LfsExtension::default()
        },
    );
    extensions.insert(
        "b".to_owned(),
        LfsExtension {
            name: "b".to_owned(),
            priority: 1,
            ..LfsExtension::default()
        },
    );

    let names: Vec<String> = sorted_extensions(extensions)
        .unwrap()
        .into_iter()
        .map(|ext| ext.name)
        .collect();

    assert_eq!(names, vec!["b", "a", "z"]);
}

#[test]
fn sorted_extensions_rejects_duplicate_priorities() {
    let mut extensions = BTreeMap::new();
    extensions.insert(
        "a".to_owned(),
        LfsExtension {
            name: "a".to_owned(),
            priority: 1,
            ..LfsExtension::default()
        },
    );
    extensions.insert(
        "b".to_owned(),
        LfsExtension {
            name: "b".to_owned(),
            priority: 1,
            ..LfsExtension::default()
        },
    );

    assert!(sorted_extensions(extensions).is_err());
}

#[test]
fn parse_extension_key_ignores_non_extension_keys() {
    assert_eq!(
        parse_extension_key("lfs.extension.foo.clean"),
        Some(("foo", "clean"))
    );
    assert_eq!(parse_extension_key("lfs.foo.clean"), None);
    assert_eq!(parse_extension_key("lfs.extension..clean"), None);
}

#[cfg(unix)]
#[test]
fn clean_extensions_record_pointer_metadata() {
    let (_dir, script, log) = case_extension_script();
    let ext = LfsExtension {
        name: "caseinverter".to_owned(),
        clean: format!("{} clean -- %f", script.display()),
        smudge: format!("{} smudge -- %f", script.display()),
        priority: 0,
    };
    let content = b"abc\ndef";

    let lfs_dir = tempfile::tempdir().unwrap();
    let mut writer = crab_lfs::local::ObjectWriter::new(lfs_dir.path()).unwrap();
    writer.write_all(content).unwrap();
    let cleaned = clean_staged_with_extensions(
        writer.finish().unwrap(),
        lfs_dir.path(),
        "dir1/abc.dat",
        &[ext],
    )
    .unwrap();

    assert_eq!(std::fs::read(cleaned.staged.path()).unwrap(), b"ABC\nDEF");
    assert_eq!(*cleaned.staged.oid(), sha256(b"ABC\nDEF"));
    assert_eq!(cleaned.staged.size(), 7);
    assert_eq!(
        cleaned.pointer_extensions,
        vec![PointerExtension {
            name: "caseinverter".to_owned(),
            priority: 0,
            oid: sha256(content),
            oid_type: "sha256".to_owned(),
        }]
    );
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("clean: dir1/abc.dat"));
}

#[cfg(unix)]
#[test]
fn smudge_extensions_reverse_clean_transform() {
    let (_dir, script, log) = case_extension_script();
    let ext = LfsExtension {
        name: "caseinverter".to_owned(),
        clean: format!("{} clean -- %f", script.display()),
        smudge: format!("{} smudge -- %f", script.display()),
        priority: 0,
    };
    let original = b"abc\ndef";
    let stored = b"ABC\nDEF";
    let pointer = LfsPointer {
        oid: sha256(stored),
        size: stored.len() as u64,
        extensions: vec![PointerExtension {
            name: "caseinverter".to_owned(),
            priority: 0,
            oid: sha256(original),
            oid_type: "sha256".to_owned(),
        }],
    };
    let mut configured = BTreeMap::new();
    configured.insert(ext.name.clone(), ext);
    let smudge_exts = smudge_extensions_for_pointer(&pointer, &configured).unwrap();

    let response = pipe_extensions(
        ExtensionAction::Smudge,
        stored,
        "dir1/abc.dat",
        &smudge_exts,
    )
    .unwrap();
    verify_smudge_extension_results(&pointer, &response).unwrap();

    assert_eq!(response.content, original);
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("smudge: dir1/abc.dat"));
}

#[cfg(unix)]
fn case_extension_script() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("case-ext.sh");
    let log = dir.path().join("case-ext.log");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
                 action=\"$1\"\n\
                 shift\n\
                 shift\n\
                 path=\"$1\"\n\
                 printf '%s: %s\\n' \"$action\" \"$path\" >> '{}'\n\
                 if [ \"$action\" = clean ]; then\n\
                   tr '[:lower:]' '[:upper:]'\n\
                 else\n\
                   tr '[:upper:]' '[:lower:]'\n\
                 fi\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir, script, log)
}
