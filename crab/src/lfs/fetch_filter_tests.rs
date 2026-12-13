use super::*;

#[test]
fn empty_patterns_clear_only_the_selected_restriction() {
    assert!(
        FetchPathFilter::from_patterns(Some(""), Some(""))
            .unwrap()
            .is_none()
    );
    let filter = FetchPathFilter::from_patterns(Some(""), Some("private"))
        .unwrap()
        .unwrap();
    assert!(filter.allows("public/asset.bin"));
    assert!(!filter.allows("private/asset.bin"));
    let filter = FetchPathFilter::from_patterns(Some("public"), Some(""))
        .unwrap()
        .unwrap();
    assert!(filter.allows("public/asset.bin"));
    assert!(!filter.allows("private/asset.bin"));
}

#[test]
fn fetch_filters_allow_matching_include() {
    assert!(path_allowed_by_fetch_filters("foo/a.dat", Some("foo/**"), None).unwrap());
    assert!(!path_allowed_by_fetch_filters("bar/a.dat", Some("foo/**"), None).unwrap());
}

#[test]
fn fetch_filters_reject_matching_exclude() {
    assert!(!path_allowed_by_fetch_filters("a.dat", None, Some("a*")).unwrap());
    assert!(path_allowed_by_fetch_filters("b.dat", None, Some("a*")).unwrap());
}

#[test]
fn fetch_filters_apply_include_before_exclude() {
    assert!(
        !path_allowed_by_fetch_filters("foo/bar/a.dat", Some("foo/**"), Some("foo/bar/**"))
            .unwrap()
    );
    assert!(!path_allowed_by_fetch_filters("a.dat", Some("foo/**"), Some("a*")).unwrap());
}

#[test]
fn fetch_filters_support_root_relative_directory_prefixes() {
    assert!(path_allowed_by_fetch_filters("foo/a.dat", Some("/foo"), None).unwrap());
    assert!(
        !path_allowed_by_fetch_filters("foo/bar/a.dat", Some("/foo"), Some("/foo/bar")).unwrap()
    );
}

#[test]
fn fetch_filter_normalization_preserves_globs_and_adds_directory_descendants() {
    assert_eq!(
        normalize_fetch_filter_patterns("/foo, a*, media/reallybigfiles"),
        "foo,foo/**,a*,media/reallybigfiles,media/reallybigfiles/**"
    );
}
