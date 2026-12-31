//! Check complete files before extracting lines. A fragment of a private key
//! or a wrapped assignment may have no recognizable marker of its own.
use regex::RegexSet;
use std::sync::LazyLock;

const TOKEN: &str = r"(?i)\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA|ASIA)";
const AUTH: &str = r"(?i)\b(?:bearer|basic)\s+";
const ASSIGNMENT: &str =
    r#"(?i)(?:password|api[_-]?key|secret|access[_-]?token|auth[_-]?token)["']?\s*[:=]\s*["']?"#;
const URL: &str = r"(?i)https?://";

pub(super) fn text(value: &str) -> bool {
    static SENSITIVE: LazyLock<Result<RegexSet, regex::Error>> = LazyLock::new(|| {
        RegexSet::new([
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----".to_owned(),
            format!(r"{TOKEN}[a-z0-9_-]{{16,}}"),
            format!(r"{AUTH}[a-z0-9+/_.=-]{{12,}}"),
            format!(r#"{ASSIGNMENT}[^\s"'{{}}]{{8,}}"#),
            format!(r"{URL}[^/\s:@]+:[^/\s@]+@"),
        ])
    });
    SENSITIVE.as_ref().is_ok_and(|rules| !rules.is_match(value))
}

// Withhold an unfinished credential before it reaches the full match
// length. Ordinary tokens, including languages without spaces, can flow.
pub(super) fn preview(value: &str) -> Option<&str> {
    static PARTIAL: LazyLock<Result<RegexSet, regex::Error>> = LazyLock::new(|| {
        RegexSet::new([TOKEN, AUTH, ASSIGNMENT, URL].map(|prefix| format!(r"{prefix}\S*\z")))
    });
    (!value.trim().is_empty()
        && PARTIAL.as_ref().is_ok_and(|rules| !rules.is_match(value))
        && text(value)
        && serde_json::to_string(value).ok()?.len() <= 24 * 1024)
        .then_some(value)
}

pub(super) fn file(path: &str) -> bool {
    text(path)
        && path.split('/').all(|s| {
            let name = s.to_ascii_lowercase();
            !matches!(
                name.as_str(),
                ".git"
                    | ".ssh"
                    | ".aws"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".env"
                    | ".git-credentials"
                    | "credentials"
                    | "id_rsa"
                    | "id_ed25519"
            ) && !name.starts_with(".env.")
                && ![".env", ".key", ".pem", ".p12", ".pfx"]
                    .iter()
                    .any(|ext| name.ends_with(ext))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_previews_a_partial_credential() {
        for (marker, secret) in [
            ("sk-", "abcdefghijklmnop"),
            ("password=", "examplevalue"),
            ("API_KEY = '", "examplevalue"),
            ("https://", "me:example@host"),
            ("Bearer ", "abcdefghijklmnop"),
        ] {
            let answer = format!("Result {marker}{secret} ");
            for end in "Result ".len() + marker.len()..=answer.len() {
                assert!(preview(&answer[..end]).is_none());
            }
        }
        assert_eq!(preview("你好"), Some("你好"));
    }

    #[test]
    fn protects_credential_files_and_recognizable_inline_material() {
        for path in [
            "sub/.ENV.local",
            "a/.git/config",
            "test/server.key",
            ".ssh/config",
        ] {
            assert!(!file(path));
        }
        for body in [
            "-----BEGIN RSA PRIVATE KEY-----",
            "API_KEY = 'example-only'",
            "https://user:fixture@example.org",
        ] {
            assert!(!text(body));
        }
        assert!(file("src/env.rs") && text("Where is the API key read?"));
    }
}
