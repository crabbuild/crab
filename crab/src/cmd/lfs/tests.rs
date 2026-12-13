use super::*;
use clap::Parser;

#[derive(Parser)]
struct TestCli {
    #[command(subcommand)]
    command: LfsCmd,
}

#[test]
fn migrate_include_accepts_short_alias() {
    let import = TestCli::parse_from(["crab", "migrate", "import", "-I", "*.bin"]);
    match import.command {
        LfsCmd::Migrate(LfsMigrateCmd::Import { include, .. }) => {
            assert_eq!(include.as_deref(), Some("*.bin"));
        }
        _ => panic!("expected migrate import"),
    }

    let info = TestCli::parse_from(["crab", "migrate", "info", "-I", "*.dat"]);
    match info.command {
        LfsCmd::Migrate(LfsMigrateCmd::Info { include, .. }) => {
            assert_eq!(include.as_deref(), Some("*.dat"));
        }
        _ => panic!("expected migrate info"),
    }

    let export = TestCli::parse_from(["crab", "migrate", "export", "-I", "*.psd"]);
    match export.command {
        LfsCmd::Migrate(LfsMigrateCmd::Export { include, .. }) => {
            assert_eq!(include, "*.psd");
        }
        _ => panic!("expected migrate export"),
    }
}

#[test]
fn migrate_no_rewrite_accepts_ignored_rewrite_options() {
    let parsed = TestCli::parse_from([
        "crab",
        "migrate",
        "import",
        "--no-rewrite",
        "--include",
        "*.ignored",
        "--above",
        "1b",
        "--object-map",
        "map.csv",
        "--include-ref",
        "HEAD",
        "--skip-fetch",
        "--message",
        "import files",
        "file.bin",
    ]);

    match parsed.command {
        LfsCmd::Migrate(LfsMigrateCmd::Import {
            no_rewrite,
            include,
            above,
            object_map,
            include_refs,
            skip_fetch,
            operands,
            ..
        }) => {
            assert!(no_rewrite);
            assert_eq!(include.as_deref(), Some("*.ignored"));
            assert_eq!(above.as_deref(), Some("1b"));
            assert_eq!(object_map.as_deref(), Some("map.csv"));
            assert_eq!(include_refs, vec!["HEAD"]);
            assert!(skip_fetch);
            assert_eq!(operands, vec!["file.bin"]);
        }
        _ => panic!("expected migrate import"),
    }
}

#[test]
fn track_dry_run_accepts_short_alias() {
    let parsed = TestCli::parse_from(["crab", "track", "-d", "*.bin"]);

    match parsed.command {
        LfsCmd::Track {
            patterns, dry_run, ..
        } => {
            assert_eq!(patterns, vec!["*.bin"]);
            assert!(dry_run);
        }
        _ => panic!("expected track"),
    }
}

#[test]
fn untrack_accepts_multiple_patterns() {
    let parsed = TestCli::parse_from(["crab", "untrack", "*.bin", "*.psd"]);

    match parsed.command {
        LfsCmd::Untrack { patterns } => {
            assert_eq!(patterns, vec!["*.bin", "*.psd"]);
        }
        _ => panic!("expected untrack"),
    }
}

#[test]
fn status_accepts_git_lfs_short_aliases() {
    let json = TestCli::parse_from(["crab", "status", "-j"]);
    match json.command {
        LfsCmd::Status {
            json, porcelain, ..
        } => {
            assert!(json);
            assert!(!porcelain);
        }
        _ => panic!("expected status"),
    }

    let porcelain = TestCli::parse_from(["crab", "status", "-p"]);
    match porcelain.command {
        LfsCmd::Status {
            json, porcelain, ..
        } => {
            assert!(!json);
            assert!(porcelain);
        }
        _ => panic!("expected status"),
    }
}
