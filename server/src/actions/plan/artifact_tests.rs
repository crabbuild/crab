use super::*;

#[test]
fn only_positive_search_roots_determine_the_archive_layout() {
    let upload =
        Upload::parse("dist/sub/**/note*\ndist/*.txt\n!**/private/**\n!dist/*.tmp\ndist/keep.tmp")
            .unwrap();
    assert_eq!(upload.base, "dist");
    for path in [
        "dist/sub/note",
        "dist/sub/deep/note1",
        "dist/a.txt",
        "dist/keep.tmp",
    ] {
        assert!(upload.matches(path), "{path}");
    }
    for path in [
        "dist/sub/private/note",
        "dist/b.tmp",
        "other/a.txt",
        "dist/sub/a.txt",
    ] {
        assert!(!upload.matches(path), "{path}");
    }
    let single = Upload::parse("/tmp/job/temp/report/**").unwrap();
    assert_eq!(single.root, Root::Temp);
    assert_eq!(single.base, "report");
    assert_eq!(Upload::parse("out/a\noutput/b").unwrap().base, ".");
    assert!(!Upload::parse(".*").unwrap().matches("public/file"));
    assert!(Upload::parse(".").unwrap().matches("public/file"));
    assert_eq!(
        destination("/tmp/job/workspace/restored").unwrap(),
        (Root::Workspace, "restored")
    );
}

#[test]
fn only_caches_can_target_the_isolated_job_home() {
    let snapshot = Upload::cache("~/.cargo/registry\n~/.cargo/git\n!~/.cargo/git/private").unwrap();
    assert_eq!(snapshot.root, Root::Home);
    assert_eq!(snapshot.base, ".cargo");
    assert!(snapshot.matches(".cargo/registry/index"));
    assert!(!snapshot.matches(".cargo/git/private/key"));
    assert!(Upload::parse("~/.cargo/registry").is_err());
    for path in [
        "~/",
        "~/../lease",
        "~/./",
        "~other/.npm",
        "~/.git",
        "~/.npm\nother",
        "dist\n!~/.cache",
    ] {
        assert!(Upload::cache(path).is_err(), "{path}");
    }
}

#[test]
fn expanded_paths_cannot_select_runner_controls_or_cross_roots() {
    for path in [
        "/tmp/job/lease",
        "/tmp/job/temp/../lease",
        "/tmp/job/temporary/x",
        "/etc",
        "a/../../b",
        ".git/config",
        "a//b",
        "a\\b",
        "dir/?",
    ] {
        assert!(destination(path).is_err(), "{path}");
        assert!(Upload::parse(path).is_err(), "{path}");
    }
    for path in [
        "!foo",
        "dist\n/tmp/job/temp/file",
        "file\n!/tmp/job/temp/**",
        "a**/b",
        "a/.git/**",
    ] {
        assert!(Upload::parse(path).is_err(), "{path}");
    }
    assert!(Upload::parse(&"x\n".repeat(65)).is_err());
    assert!(destination("**").is_err());
    assert!(!valid_name("../name"));
}
