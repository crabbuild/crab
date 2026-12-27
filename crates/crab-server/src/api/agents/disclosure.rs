//! Check complete files before extracting lines. A fragment of a private key
//! or a wrapped assignment may have no recognizable marker of its own.
use regex::RegexSet;
use std::sync::LazyLock;

pub(super) fn text(value: &str) -> bool {
    static SENSITIVE: LazyLock<Result<RegexSet, regex::Error>> = LazyLock::new(|| {
        RegexSet::new([
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
            r"(?i)\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA|ASIA)[a-z0-9_-]{16,}",
            r"(?i)\b(?:bearer|basic)\s+[a-z0-9+/_.=-]{12,}",
            r#"(?i)(?:password|api[_-]?key|secret|access[_-]?token|auth[_-]?token)["']?\s*[:=]\s*["']?[^\s"'{}]{8,}"#,
            r"(?i)https?://[^/\s:@]+:[^/\s@]+@",
        ])
    });
    SENSITIVE.as_ref().is_ok_and(|rules| !rules.is_match(value))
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
