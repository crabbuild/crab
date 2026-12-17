use std::{cmp::Ordering, collections::BTreeMap, io::Read as _, io::Write as _};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use md5::{Digest as _, Md5};

use super::{
    Listing,
    gemspec::{Dependency, Details, Resolution, Specification, compare_versions},
    info_line, marshal, specs_file, versions_file,
};
use crate::{
    cells::package_registry::artifacts::{IndexedFile, IndexedVersion},
    packages::storage::hex_lower,
};

/// `metadata.gz` as `gem build` wrote it for a probe gem with one runtime and
/// one development dependency.
const SPECIFICATION: &str = r#"--- !ruby/object:Gem::Specification
name: crab_probe
version: !ruby/object:Gem::Version
  version: 1.2.0
platform: ruby
authors:
- Crab Qualification
bindir: bin
cert_chain: []
date: 1980-01-02 00:00:00.000000000 Z
dependencies:
- !ruby/object:Gem::Dependency
  name: rake
  requirement: !ruby/object:Gem::Requirement
    requirements:
    - - ">="
      - !ruby/object:Gem::Version
        version: '12.0'
    - - "<"
      - !ruby/object:Gem::Version
        version: '99'
  type: :runtime
  prerelease: false
  version_requirements: !ruby/object:Gem::Requirement
    requirements:
    - - ">="
      - !ruby/object:Gem::Version
        version: '12.0'
    - - "<"
      - !ruby/object:Gem::Version
        version: '99'
- !ruby/object:Gem::Dependency
  name: minitest
  requirement: !ruby/object:Gem::Requirement
    requirements:
    - - "~>"
      - !ruby/object:Gem::Version
        version: '5.0'
  type: :development
  prerelease: false
  version_requirements: !ruby/object:Gem::Requirement
    requirements:
    - - "~>"
      - !ruby/object:Gem::Version
        version: '5.0'
description: Exercises push, install and yank.
email: qualification@example.invalid
executables: []
extensions: []
extra_rdoc_files: []
files:
- lib/crab_probe.rb
homepage: https://example.invalid/crab_probe
licenses:
- MIT
metadata:
  source_code_uri: https://example.invalid/src
rdoc_options: []
require_paths:
- lib
required_ruby_version: !ruby/object:Gem::Requirement
  requirements:
  - - ">="
    - !ruby/object:Gem::Version
      version: '3.0'
required_rubygems_version: !ruby/object:Gem::Requirement
  requirements:
  - - ">="
    - !ruby/object:Gem::Version
      version: '0'
requirements: []
rubygems_version: 4.0.16
specification_version: 4
summary: Probe gem for the Crab registry
test_files: []
"#;

/// A gem archive holding `metadata.gz` with this specification, unless it is
/// `None`, beside a placeholder `data.tar.gz`.
fn gem(specification: Option<&str>) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut append = |path: &str, bytes: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o444);
        header.set_path(path).unwrap();
        header.set_cksum();
        archive.append(&header, bytes).unwrap();
    };
    if let Some(specification) = specification {
        let mut metadata = GzEncoder::new(Vec::new(), Compression::default());
        metadata.write_all(specification.as_bytes()).unwrap();
        append("metadata.gz", &metadata.finish().unwrap());
    }
    append("data.tar.gz", b"placeholder");
    archive.into_inner().unwrap()
}

fn constraint(operator: &str, version: &str) -> (String, String) {
    (operator.to_owned(), version.to_owned())
}

fn indexed(package: &str, version: &str, yanked: bool, digest: &str) -> IndexedVersion {
    IndexedVersion {
        package: package.to_owned(),
        version: version.to_owned(),
        display_name: package.to_owned(),
        yanked,
        yank_reason: None,
        metadata_json: Some(
            r#"{"platform":"ruby","dependencies":[],"required_ruby_version":[[">=","0"]],"required_rubygems_version":[[">=","0"]]}"#
                .to_owned(),
        ),
        created_at_ms: 0,
        updated_at_ms: 0,
        file: Some(IndexedFile {
            version: version.to_owned(),
            filename: format!("{package}-{version}.gem"),
            digest: format!("sha256:{digest}"),
            sha1: None,
            sha512_sri: None,
            md5: None,
            size: 0,
        }),
    }
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut plain).unwrap();
    plain
}

#[test]
fn reads_the_specification_gem_build_writes() {
    let expected = Specification {
        name: "crab_probe".to_owned(),
        version: "1.2.0".to_owned(),
        summary: "Probe gem for the Crab registry".to_owned(),
        description: "Exercises push, install and yank.".to_owned(),
        homepage: Some("https://example.invalid/crab_probe".to_owned()),
        resolution: Resolution {
            platform: "ruby".to_owned(),
            dependencies: vec![
                Dependency {
                    name: "rake".to_owned(),
                    requirement: vec![constraint(">=", "12.0"), constraint("<", "99")],
                    development: false,
                },
                Dependency {
                    name: "minitest".to_owned(),
                    requirement: vec![constraint("~>", "5.0")],
                    development: true,
                },
            ],
            required_ruby_version: vec![constraint(">=", "3.0")],
            required_rubygems_version: vec![constraint(">=", "0")],
        },
        details: Details {
            rubygems_version: "4.0.16".to_owned(),
            specification_version: 4,
            date: "1980-01-02".to_owned(),
            authors: vec!["Crab Qualification".to_owned()],
            email: vec!["qualification@example.invalid".to_owned()],
            licenses: vec!["MIT".to_owned()],
            metadata: BTreeMap::from([(
                "source_code_uri".to_owned(),
                "https://example.invalid/src".to_owned(),
            )]),
        },
    };
    assert_eq!(
        Specification::from_gem(&gem(Some(SPECIFICATION))),
        Ok(expected)
    );
}

#[test]
fn refuses_gems_without_a_valid_specification() {
    let cases = [
        (gem(None), "the gem has no metadata.gz"),
        (
            gem(Some(
                &SPECIFICATION.replace("name: crab_probe", "name: \"-probe\""),
            )),
            "the gem name is invalid",
        ),
        (
            gem(Some(
                &SPECIFICATION.replace("platform: ruby", "platform: x86/linux"),
            )),
            "the gem platform is invalid",
        ),
        (
            gem(Some(&SPECIFICATION.replace(r#"- - "~>""#, r#"- - "|""#))),
            "a gem requirement is invalid",
        ),
        (
            gem(Some(
                &SPECIFICATION.replace("name: rake", "name: \"rake:1\""),
            )),
            "a gem dependency name is invalid",
        ),
    ];
    let refusals: Vec<_> = cases
        .iter()
        .map(|(gem, _)| Specification::from_gem(gem).err())
        .collect();
    let expected: Vec<_> = cases.iter().map(|(_, refusal)| Some(*refusal)).collect();
    assert_eq!(refusals, expected);
}

#[test]
fn orders_versions_as_rubygems_does() {
    let cases = [
        ("1.0", "1", Ordering::Equal),
        ("1.10.0", "1.9.0", Ordering::Greater),
        ("1.0.0.pre", "1.0.0", Ordering::Less),
        ("1.0.0.rc1", "1.0.0.beta2", Ordering::Greater),
        ("1.0.a10", "1.0.a9", Ordering::Greater),
        ("2.0.0.rc1.0", "2.0.0.rc1", Ordering::Equal),
        ("0.9.99", "1", Ordering::Less),
    ];
    let orderings: Vec<_> = cases
        .iter()
        .map(|(left, right, _)| compare_versions(left, right))
        .collect();
    let expected: Vec<_> = cases.iter().map(|(_, _, ordering)| *ordering).collect();
    assert_eq!(orderings, expected);
}

#[test]
fn info_lines_list_runtime_dependencies_and_set_requirements() {
    let spec = Specification::from_gem(&gem(Some(SPECIFICATION))).unwrap();
    assert_eq!(
        info_line("1.2.0", &spec.resolution, "ab12"),
        "1.2.0 rake:>= 12.0&< 99|checksum:ab12,ruby:>= 3.0"
    );
}

#[test]
fn versions_name_installable_versions_and_each_info_files_md5() {
    let versions = [
        indexed("alpha", "1.0.0", false, "aa"),
        indexed("alpha", "1.1.0", true, "ab"),
        indexed("beta", "0.1.0", true, "bb"),
        indexed("gamma", "2.0.0-x86_64-linux", false, "cc"),
    ];
    let md5 = |info: &str| hex_lower(&Md5::digest(info.as_bytes()));
    assert_eq!(
        versions_file(&versions),
        format!(
            "---\nalpha 1.0.0 {}\ngamma 2.0.0-x86_64-linux {}\n",
            md5("---\n1.0.0 |checksum:aa\n"),
            md5("---\n2.0.0-x86_64-linux |checksum:cc\n"),
        )
    );
}

#[test]
fn tuples_match_rubys_marshal_dump() {
    // `Marshal.dump([["crab_probe", Gem::Version.new("1.2.0"), "ruby"],
    // ["crab_native", Gem::Version.new("1.0.0"), "x86_64-linux"]])` in Ruby
    // 4.0, with UTF-8 strings.
    let ruby = "04085b075b0849220f637261625f70726f6265063a064554553a1147656d3a3a56657273696f6e5b0649220a312e322e30063b005449220972756279063b00545b08492210637261625f6e6174697665063b0054553b065b0649220a312e302e30063b00544922117838365f36342d6c696e7578063b0054";
    assert_eq!(
        hex_lower(&marshal::tuples(&[
            ("crab_probe", "1.2.0", "ruby"),
            ("crab_native", "1.0.0", "x86_64-linux"),
        ])),
        ruby
    );
}

#[test]
fn latest_specs_hold_the_newest_release_per_platform() {
    let versions = [
        indexed("alpha", "1.0.0", false, "a1"),
        indexed("alpha", "1.10.0", false, "a2"),
        indexed("alpha", "1.9.0", false, "a3"),
        indexed("alpha", "2.0.0.rc1", false, "a4"),
        indexed("alpha", "1.0.0-java", false, "a5"),
        indexed("alpha", "3.0.0", true, "a6"),
    ];
    assert_eq!(
        gunzip(&specs_file(&versions, Listing::Latest).unwrap()),
        marshal::tuples(&[("alpha", "1.0.0", "java"), ("alpha", "1.10.0", "ruby")])
    );
}
