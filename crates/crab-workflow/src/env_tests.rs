use super::*;

// `std::env` is process-global; serialize env-mutating tests on a
// shared mutex so concurrent tests in the same binary can't race.
use std::sync::Mutex;
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn with_env<F: FnOnce()>(vars: &[(&str, &str)], f: F) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prior: Vec<_> = vars
        .iter()
        .map(|(k, _)| ((*k).to_owned(), std::env::var(k).ok()))
        .collect();
    // Safety: env mutation is single-threaded under ENV_LOCK.
    unsafe {
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
    }
    f();
    unsafe {
        for (k, prev) in prior {
            match prev {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
    }
}

#[test]
fn inherit_copies_parent_environment() {
    with_env(&[("CRAB_TEST_INHERIT", "yes")], || {
        let env = sanitize(&EnvSpec::Inherit);
        assert_eq!(
            env.get("CRAB_TEST_INHERIT").map(String::as_str),
            Some("yes"),
            "Inherit should copy the full parent env"
        );
    });
}

#[test]
fn allowlist_copies_only_named_vars() {
    with_env(
        &[
            ("CRAB_TEST_ALLOW_KEEP", "keep"),
            ("CRAB_TEST_ALLOW_DROP", "drop"),
        ],
        || {
            let spec = EnvSpec::Allowlist(vec!["CRAB_TEST_ALLOW_KEEP".into()]);
            let env = sanitize(&spec);
            assert_eq!(
                env.get("CRAB_TEST_ALLOW_KEEP").map(String::as_str),
                Some("keep"),
            );
            assert!(
                !env.contains_key("CRAB_TEST_ALLOW_DROP"),
                "non-listed var leaked: {env:?}"
            );
        },
    );
}

#[test]
fn allowlist_missing_var_is_silently_skipped() {
    // Not-set parent vars are ignored rather than raising. This
    // matches the design: missing env vars are a stage-execution
    // concern, surfaced by `StageEnvMissing` when the stage
    // actually needs them.
    with_env(&[], || {
        let spec = EnvSpec::Allowlist(vec!["CRAB_DEFINITELY_NOT_SET_XYZZY".into()]);
        let env = sanitize(&spec);
        assert!(!env.contains_key("CRAB_DEFINITELY_NOT_SET_XYZZY"));
    });
}

#[test]
fn empty_injects_minimums_only() {
    with_env(
        &[
            ("PATH", "/usr/bin"),
            ("HOME", "/tmp/home"),
            ("CRAB_TEST_EMPTY_DROP", "drop"),
        ],
        || {
            let env = sanitize(&EnvSpec::Empty);
            assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
            assert_eq!(env.get("HOME").map(String::as_str), Some("/tmp/home"));
            #[cfg(windows)]
            assert_eq!(
                env.get("SystemRoot"),
                Some(&std::env::var("SystemRoot").unwrap())
            );
            assert!(!env.contains_key("CRAB_TEST_EMPTY_DROP"));
        },
    );
}

#[test]
fn policy_labels() {
    assert_eq!(policy_label(&EnvSpec::Inherit), "inherit");
    assert_eq!(policy_label(&EnvSpec::Allowlist(vec![])), "allowlist");
    assert_eq!(policy_label(&EnvSpec::Empty), "empty");
}
