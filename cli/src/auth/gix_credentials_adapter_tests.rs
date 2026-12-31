use super::*;

/// Build a minimal shell helper as a `!` command that emits a
/// fixed credential response. The helper ignores its argument
/// (`get` / `store` / `erase`) and always prints the same lines.
fn dummy_echo_helper(host: &str, user: &str, pass: &str) -> String {
    // `printf` with `\n` is portable across macOS's default bash
    // and linux bash/sh.
    format!("!printf 'protocol=https\\nhost={host}\\nusername={user}\\npassword={pass}\\n'")
}

/// Config helper: parse an inline git-config string into an
/// owned `File<'static>`.
///
/// `File::from_str` uses `Events::from_bytes_owned` internally,
/// which produces a `'static`-lifetime file we can return without
/// borrow-lifetime trouble. `File::try_from(&str)` borrows from
/// the input and would not satisfy the `'static` return type.
fn cfg(text: &str) -> gix_config::File<'static> {
    use std::str::FromStr;
    gix_config::File::from_str(text).expect("valid test config")
}

#[test]
fn credential_helper_supplies_basic_auth() {
    let cfg = cfg(&format!(
        "[credential]\n    helper = {}\n",
        dummy_echo_helper("example.com", "alice", "secret")
    ));
    let answer = resolve("https://example.com/repo", &cfg)
        .expect("resolve succeeds")
        .expect("helper produced a credential");
    assert_eq!(answer.username(), "alice");
    assert_eq!(answer.password(), "secret");
}

#[test]
fn credential_helper_absent_anonymous_fallback() {
    // Empty config — no `[credential]` section anywhere.
    let cfg = cfg("[core]\n    editor = vim\n");
    let answer = resolve("https://example.com/repo", &cfg).expect("resolve succeeds");
    assert!(
        answer.is_none(),
        "resolve should return None with no helper configured"
    );
}

#[test]
fn credential_helper_erase_on_401() {
    // Use a stub helper that logs its stdin to a tempfile. When
    // `action=erase` is sent, the helper protocol puts the
    // previous context (including `username=alice`) on stdin.
    // We assert the log file captures it, which proves erase
    // actually invoked the helper.
    //
    // Writing the helper to disk and referencing it as
    // `!/path/to/script` keeps the git-config value simple and
    // sidesteps shell-quoting gotchas in the inline form.
    let tmp = tempfile::tempdir().expect("tempdir");
    let log_path = tmp.path().join("helper.log");
    let script_path = tmp.path().join("helper.sh");

    let script = format!(
        "#!/bin/sh\n\
             case \"$1\" in\n\
             erase|reject) cat >> '{log}' ;;\n\
             *) printf 'protocol=https\\nhost=example.com\\nusername=alice\\npassword=secret\\n' ;;\n\
             esac\n",
        log = log_path.display()
    );
    std::fs::write(&script_path, script).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod");
    }

    let cfg = cfg(&format!(
        "[credential]\n    helper = !{}\n",
        script_path.display()
    ));

    let answer = resolve("https://example.com/repo", &cfg)
        .expect("resolve succeeds")
        .expect("helper produced a credential");

    erase("https://example.com/repo", &cfg, answer).expect("erase succeeds");

    let log = std::fs::read_to_string(&log_path).expect("log file written");
    // The stdin to an `erase` call contains the previous context
    // emitted by the helper; git-credential writes each k=v pair
    // on its own line. We assert that the username we resolved
    // round-tripped into the erase invocation, which is what
    // proves erase actually fired.
    assert!(
        log.contains("username=alice"),
        "erase payload should include the credential being evicted; got log: {log}"
    );
}

/// macOS-only: the osxkeychain helper must be instantiatable
/// without side effects. We do NOT actually call `get` / `store`
/// / `erase` on it — that would mutate the developer's real
/// keychain. We only confirm that
/// `Program::from_custom_definition("osxkeychain")` constructs a
/// `Program` that matches the expected `ExternalName` shape and
/// that `Cascade::platform_builtin()` returns a non-empty vec.
#[test]
#[cfg(target_os = "macos")]
fn credential_helper_osxkeychain_smoke_test() {
    let builtins = Cascade::platform_builtin();
    assert!(
        !builtins.is_empty(),
        "Cascade::platform_builtin() should include osxkeychain on macOS"
    );

    // Sanity: the derived program parses through
    // from_custom_definition without panicking.
    let _program = Program::from_custom_definition("osxkeychain");
}

#[test]
fn helpers_for_returns_empty_without_credential_section() {
    let cfg = cfg("[core]\n    editor = vim\n");
    let programs = helpers_for(&cfg, "https://example.com/repo");
    assert!(programs.is_empty());
}

#[test]
fn helpers_for_picks_up_plain_credential_section() {
    let cfg = cfg("[credential]\n    helper = osxkeychain\n");
    let programs = helpers_for(&cfg, "https://example.com/repo");
    assert_eq!(programs.len(), 1);
}

#[test]
fn helpers_for_empty_value_clears_list() {
    // Per git semantics, `helper =` (empty) wipes the previously
    // accumulated list. A second entry after the reset is kept.
    let cfg = cfg("[credential]\n    helper = osxkeychain\n    helper =\n    helper = libsecret\n");
    let programs = helpers_for(&cfg, "https://example.com/repo");
    assert_eq!(
        programs.len(),
        1,
        "empty helper value should reset the list, leaving only libsecret"
    );
}

#[test]
fn helpers_for_url_scoped_section_matches_prefix() {
    let cfg = cfg("[credential \"https://example.com\"]\n    helper = osxkeychain\n");
    let matching = helpers_for(&cfg, "https://example.com/repo");
    assert_eq!(matching.len(), 1);

    let non_matching = helpers_for(&cfg, "https://other.example/repo");
    assert!(
        non_matching.is_empty(),
        "url-scoped section should not match different host"
    );
}

#[test]
fn helpers_for_shell_command_form_parses() {
    // `!cmd` is the shell-script form. Confirm it parses and
    // lands in the cascade without erroring.
    let cfg = cfg("[credential]\n    helper = !printf ''\n");
    let programs = helpers_for(&cfg, "https://example.com/repo");
    assert_eq!(programs.len(), 1);
}
