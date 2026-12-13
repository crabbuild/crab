use super::*;

static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn default_client_options_builds_expected_type() {
    let opts = default_client_options();
    let _: ClientOptions = opts;
}

#[test]
fn s3_endpoint_env_accepts_standard_object_store_names() {
    let _lock = ENV_MUTEX.lock().unwrap();
    let _aws_s3_endpoint = EnvGuard::set("AWS_ENDPOINT_URL_S3", None);
    let _aws_endpoint_url = EnvGuard::set("AWS_ENDPOINT_URL", None);
    let _aws_endpoint = EnvGuard::set("AWS_ENDPOINT", None);
    let _endpoint_url = EnvGuard::set("ENDPOINT_URL", Some(" http://localhost:5000 "));
    let _endpoint = EnvGuard::set("ENDPOINT", None);

    assert_eq!(
        s3_endpoint_from_env(),
        Some("http://localhost:5000".to_owned())
    );
}

#[test]
fn service_specific_s3_endpoint_takes_precedence() {
    let _lock = ENV_MUTEX.lock().unwrap();
    let _aws_s3_endpoint = EnvGuard::set(
        "AWS_ENDPOINT_URL_S3",
        Some("https://s3-specific.example.test"),
    );
    let _aws_endpoint = EnvGuard::set("AWS_ENDPOINT_URL", Some("https://generic.example.test"));

    assert_eq!(
        s3_endpoint_from_env(),
        Some("https://s3-specific.example.test".to_owned())
    );
}

#[test]
fn s3_virtual_hosted_style_env_parses_booleans() {
    let _lock = ENV_MUTEX.lock().unwrap();
    let _aws_virtual = EnvGuard::set("AWS_VIRTUAL_HOSTED_STYLE_REQUEST", Some("false"));
    let _virtual = EnvGuard::set("VIRTUAL_HOSTED_STYLE_REQUEST", None);

    assert_eq!(s3_virtual_hosted_style_from_env(), Some(false));
}

#[test]
fn parse_sas_with_leading_question_mark() {
    let pairs = parse_sas_query_pairs("?sv=2021-06-08&ss=b&srt=sco&sp=rwdlacup&se=2025-01-01");
    assert_eq!(pairs.len(), 5);
    assert_eq!(pairs[0], ("sv".into(), "2021-06-08".into()));
    assert_eq!(pairs[1], ("ss".into(), "b".into()));
    assert_eq!(pairs[2], ("srt".into(), "sco".into()));
    assert_eq!(pairs[3], ("sp".into(), "rwdlacup".into()));
    assert_eq!(pairs[4], ("se".into(), "2025-01-01".into()));
}

#[test]
fn parse_sas_without_leading_question_mark() {
    let pairs = parse_sas_query_pairs("sv=2021-06-08&ss=b");
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0], ("sv".into(), "2021-06-08".into()));
    assert_eq!(pairs[1], ("ss".into(), "b".into()));
}

#[test]
fn parse_sas_empty_string() {
    let pairs = parse_sas_query_pairs("");
    assert!(pairs.is_empty());
}

#[test]
fn parse_sas_skips_malformed_pairs() {
    let pairs = parse_sas_query_pairs("good=val&bad&also=ok");
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0], ("good".into(), "val".into()));
    assert_eq!(pairs[1], ("also".into(), "ok".into()));
}

struct EnvGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: Option<&str>) -> Self {
        let original = std::env::var(key).ok();
        // SAFETY: these tests restore every mutated variable before returning.
        unsafe {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: see EnvGuard::set.
        unsafe {
            match &self.original {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}
