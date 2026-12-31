use super::*;

#[test]
fn server_authority_canonicalizes_https_without_accepting_credentials_or_paths() {
    for (value, expected) in [
        ("HOST.test:443", "host.test"),
        ("host.test:8443", "host.test:8443"),
        ("[::1]:9443", "[::1]:9443"),
    ] {
        assert_eq!(authority(value).unwrap(), expected);
    }
    for value in [
        "",
        "http://host.test",
        "host.test/",
        "alice@host.test",
        "host.test?token",
        "host.test#",
        "host.test:0",
        "host.test:",
        "host.test:65536",
        "host.test%2fuser",
        "host.test\\user",
    ] {
        assert!(authority(value).is_err(), "{value}");
    }
}

#[test]
fn only_crab_https_layouts_identify_repositories() {
    for path in ["me/demo.git", "git/me/demo.git"] {
        assert_eq!(
            remote(&format!("https://Host.test:8443/{path}")),
            Some(("host.test:8443".into(), "me/demo".into()))
        );
    }
    for url in [
        "crab://bucket/me/demo.git",
        "file:///me/demo.git",
        "https://me@host.test/me/demo.git",
        "https://host.test/me/demo.git?foo",
        "https://host.test/../demo.git",
        "https://host.test/a/b/c.git",
    ] {
        assert_eq!(remote(url), None, "{url}");
    }
}

#[test]
fn conflicting_hosts_and_unsafe_names_fail_before_dispatch() {
    for name in [
        "x.test/me/demo",
        "owner/..",
        "owner/%2F",
        "a/b/c/d",
        "../r",
        "owner/",
        "name",
    ] {
        assert!(target(name, Some("host.test")).is_err(), "{name}");
    }
    assert_eq!(
        target("host.test:443/me/demo", Some("host.test")).unwrap(),
        (Some("host.test".into()), "me/demo".into())
    );
}

#[test]
fn aliases_of_one_remote_do_not_make_selection_ambiguous() {
    let remotes = [
        "https://one.test/git/me/demo.git".into(),
        "https://ONE.test:443/me/demo.git".into(),
        "https://two.test/me/demo.git".into(),
    ];
    assert_eq!(
        infer(&remotes, None, |h| h == "one.test"),
        Ok(("one.test".into(), "me/demo".into()))
    );
}

#[test]
fn explicit_host_filters_other_signed_in_remotes() {
    let remotes = [
        "https://one.test/me/demo.git".into(),
        "https://two.test/me/demo.git".into(),
    ];
    assert_eq!(
        infer(&remotes, Some("two.test"), |_| true),
        Ok(("two.test".into(), "me/demo".into()))
    );
}

#[test]
fn different_signed_in_repositories_require_explicit_selection() {
    let remotes = [
        "https://one.test/me/demo.git".into(),
        "https://one.test/me/other.git".into(),
    ];
    assert_eq!(
        infer(&remotes, None, |_| true),
        Err("Multiple Crab Server remotes. Specify HOST/OWNER/NAME.")
    );
}
