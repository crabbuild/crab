use std::io::Write as _;

use serde_json::json;

use super::manifest::{Manifest, Version, valid_id};

const NUSPEC: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">
  <metadata minClientVersion="4.1">
    <id>Crab.Lib</id>
    <version>1.2.0-Beta.1+sha.5114f85</version>
    <title>Crab &amp; Friends</title>
    <authors>Crab Team, Acme</authors>
    <license type="expression">MIT</license>
    <projectUrl>https://crab.build/</projectUrl>
    <description><![CDATA[Reads <crabs>.]]></description>
    <tags>crab registry</tags>
    <packageTypes><packageType name="DotnetTool" /></packageTypes>
    <dependencies>
      <dependency id="Shared.Any" version="2.0.0" />
      <group targetFramework="net11.0">
        <dependency id="Crab.Core" version="[1.0.0, 2.0.0)" exclude="Build" />
      </group>
      <group targetFramework=".NETStandard2.0" />
    </dependencies>
  </metadata>
</package>"#;

fn nupkg(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in entries {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(text.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

#[test]
fn versions_normalize_to_nuget_keys() {
    let normalized: Vec<(String, String)> = [
        "1.0",
        "1.0.0.0",
        "1.2.3.4",
        "01.002.0003",
        "1.0.0-Beta.1+build.5",
    ]
    .iter()
    .map(|written| {
        let version = Version::parse(written).unwrap();
        (version.full(), version.key())
    })
    .collect();
    let expected = [
        ("1.0.0", "1.0.0"),
        ("1.0.0", "1.0.0"),
        ("1.2.3.4", "1.2.3.4"),
        ("1.2.3", "1.2.3"),
        ("1.0.0-Beta.1+build.5", "1.0.0-beta.1"),
    ]
    .map(|(full, key)| (full.to_owned(), key.to_owned()));
    assert_eq!(normalized, expected);
}

#[test]
fn malformed_versions_are_refused() {
    let accepted: Vec<&str> = [
        "",
        "1..0",
        "1.0.0.0.0",
        "1.0-",
        "1.0+",
        "v1.0",
        "1.0.0-beta..1",
        "1.0.0-beta_1",
        "2147483648.0",
    ]
    .into_iter()
    .filter(|written| Version::parse(written).is_some())
    .collect();
    assert!(accepted.is_empty(), "{accepted:?}");
}

#[test]
fn versions_order_by_semver_precedence() {
    let ordered = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-Alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "1.0.0.1",
        "1.0.1",
    ];
    let mut versions: Vec<Version> = ordered
        .iter()
        .rev()
        .map(|written| Version::parse(written).unwrap())
        .collect();
    versions.sort();
    let sorted: Vec<String> = versions.iter().map(Version::full).collect();
    assert_eq!(sorted, ordered);
}

#[test]
fn package_ids_follow_nuget_rules() {
    let long = "a".repeat(101);
    let verdicts: Vec<bool> = [
        "Crab.Lib",
        "crab-lib_2",
        "",
        ".Crab",
        "Crab..Lib",
        "Crab Lib",
        "Crab/Lib",
        &long,
    ]
    .into_iter()
    .map(valid_id)
    .collect();
    assert_eq!(
        verdicts,
        [true, true, false, false, false, false, false, false]
    );
}

#[test]
fn manifests_record_what_registrations_serve() {
    let manifest = Manifest::parse(NUSPEC.to_owned()).unwrap();
    let recorded = json!({
        "id": manifest.id,
        "key": manifest.version.key(),
        "authors": manifest.authors,
        "description": manifest.description,
        "license": manifest.license_expression,
        "projectUrl": manifest.project_url,
        "registration": manifest.registration,
    });
    assert_eq!(
        recorded,
        json!({
            "id": "Crab.Lib",
            "key": "1.2.0-beta.1",
            "authors": "Crab Team, Acme",
            "description": "Reads <crabs>.",
            "license": "MIT",
            "projectUrl": "https://crab.build/",
            "registration": {
                "version": "1.2.0-Beta.1+sha.5114f85",
                "title": "Crab & Friends",
                "tags": ["crab", "registry"],
                "requireLicenseAcceptance": false,
                "dependencyGroups": [
                    { "dependencies": [{ "id": "Shared.Any", "range": "2.0.0" }] },
                    {
                        "targetFramework": "net11.0",
                        "dependencies": [{ "id": "Crab.Core", "range": "[1.0.0, 2.0.0)" }],
                    },
                    { "targetFramework": ".NETStandard2.0" },
                ],
                "packageTypes": [{ "name": "DotnetTool" }],
            },
        })
    );
}

#[test]
fn packages_hold_exactly_one_root_manifest() {
    let outcomes: Vec<Result<String, String>> = [
        nupkg(&[
            ("Crab.Lib.nuspec", NUSPEC),
            ("lib/net11.0/Crab.Lib.dll", ""),
        ]),
        nupkg(&[("lib/Crab.Lib.nuspec", NUSPEC)]),
        nupkg(&[("a.nuspec", NUSPEC), ("b.nuspec", NUSPEC)]),
        b"not a zip".to_vec(),
    ]
    .iter()
    .map(|package| Manifest::from_package(package).map(|manifest| manifest.id))
    .collect();
    assert_eq!(
        outcomes,
        [
            Ok("Crab.Lib".to_owned()),
            Err("the package holds no .nuspec manifest at its root".to_owned()),
            Err("the package holds more than one .nuspec manifest at its root".to_owned()),
            Err("the package is not a .nupkg zip archive".to_owned()),
        ]
    );
}

#[test]
fn oversized_manifests_are_refused() {
    let padded = NUSPEC.replace("<tags>", &format!("<tags>{}", "x ".repeat(140 * 1024)));
    let refusal = Manifest::from_package(&nupkg(&[("Crab.Lib.nuspec", &padded)])).unwrap_err();
    assert_eq!(refusal, "the .nuspec manifest is larger than 256 KiB");
}
