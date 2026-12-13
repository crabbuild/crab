use super::*;

#[cfg(unix)]
#[test]
fn git_dir_override_preserves_non_utf8() {
    use std::os::unix::ffi::OsStringExt;
    use std::process::Command;

    const CHILD: &str = "CRAB_TEST_CONFIG_GIT_DIR_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let expected = PathBuf::from(std::env::var_os("GIT_DIR").expect("override"));
        assert_eq!(
            discover_git_dir_from(Path::new(".")).expect("discover"),
            expected
        );
        return;
    }
    let fixture = tempfile::tempdir().expect("fixture");
    let git_dir = std::ffi::OsString::from_vec(b"repo-\xff.git".to_vec());
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "core::config_resolver::tests::git_dir_override_preserves_non_utf8",
            "--nocapture",
        ])
        .current_dir(fixture.path())
        .env(CHILD, "1")
        .env("GIT_DIR", git_dir)
        .output()
        .expect("discovery child");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Local overrides must win over values supplied via the
/// in-memory config. Synthesized in a single `[section]` block
/// with a second value so the file parser exercises the
/// precedence path rather than just returning the single
/// declared value.
#[test]
fn config_local_overrides_global() {
    let text = "\
[core]
    editor = vim
    editor = emacs
";
    let resolver = GixConfigResolver::from_str(text).unwrap();
    // `gix_config::File::string` returns the last declared value
    // in document order — i.e. the override wins. That's the
    // same rule git uses when local comes after global.
    assert_eq!(resolver.string("core.editor").as_deref(), Some("emacs"));
}

/// CLI overrides beat env overrides beat the on-disk file.
#[test]
fn config_env_override_wins() {
    let text = "[core]\n    editor = vim\n";
    let mut resolver = GixConfigResolver::from_str(text).unwrap();
    resolver.env.insert("core.editor".to_owned(), "nano".into());
    assert_eq!(resolver.string("core.editor").as_deref(), Some("nano"));

    resolver.set_cli_override("core.editor", "helix");
    assert_eq!(resolver.string("core.editor").as_deref(), Some("helix"));
}

/// Missing keys resolve to `None` in every accessor.
#[test]
fn config_default_on_missing_key() {
    let text = "[core]\n    editor = vim\n";
    let resolver = GixConfigResolver::from_str(text).unwrap();
    assert_eq!(resolver.string("does.not.exist"), None);
    assert!(resolver.boolean("does.not.exist").is_none());
    assert!(resolver.integer("does.not.exist").is_none());
}

/// Integer parsing honours git's size suffixes.
#[test]
fn config_integer_with_size_suffix() {
    let text = "[core]\n    bigFileThreshold = 512m\n";
    let resolver = GixConfigResolver::from_str(text).unwrap();
    // gix_config's `integer` already handles the `m` suffix.
    let val = resolver
        .integer("core.bigFileThreshold")
        .expect("key is set");
    assert_eq!(val.expect("parses"), 512 * 1024 * 1024);
}

/// Empty config strings resolve to `None` — matches git config
/// shellout idiom where unset keys return an empty stdout.
#[test]
fn config_empty_string_resolves_to_none() {
    let text = "[user]\n    email =\n";
    let resolver = GixConfigResolver::from_str(text).unwrap();
    assert!(resolver.string("user.email").is_none());
}

/// Invalid boolean surfaces a `CrabError` rather than a
/// silent fallback.
#[test]
fn config_invalid_boolean_errors() {
    let mut resolver = GixConfigResolver::from_str("").unwrap();
    resolver.env.insert("core.flag".to_owned(), "maybe".into());
    let err = resolver.boolean("core.flag").unwrap().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("invalid boolean value"),
        "unexpected error: {msg}"
    );
}
