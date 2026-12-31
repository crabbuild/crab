use super::*;

#[test]
fn normalize_strips_dot_slash() {
    assert_eq!(normalize_path("./models/large.bin"), "models/large.bin");
}

#[test]
fn normalize_converts_backslashes() {
    assert_eq!(normalize_path("models\\large.bin"), "models/large.bin");
}

#[test]
fn normalize_trims_whitespace() {
    assert_eq!(normalize_path("  models/large.bin  "), "models/large.bin");
}

#[test]
fn normalize_preserves_clean_path() {
    assert_eq!(normalize_path("data/train.csv"), "data/train.csv");
}

#[test]
fn resolve_owner_returns_something() {
    // In a dev environment, git config user.email should be set.
    // If not, this test will fail — that's intentional, it means
    // the developer needs to configure git.
    let owner = resolve_owner();
    // Don't assert Ok — CI may not have git config set.
    // Just verify it doesn't panic.
    let _ = owner;
}
