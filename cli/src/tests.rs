use std::path::Path;

use clap::{CommandFactory as _, Parser as _};

use crab::cmd::help::{COMMAND_SECTIONS, render_root_help};
use crab::core::config::Config;
use crab::core::error::CrabError;
use crab::core::output::OutputMode;

use super::{
    Cli, Cmd, OptimizeCacheCmd, OptimizeCmd, OptimizeIndexesCmd, OptimizeLfsCmd,
    OptimizeReplicasCmd, OptimizeWorkflowCacheCmd, REMOTE_HELPER_STEM,
    filter_process_should_wire_remote_smudge, resolve_hydrate_remote_url, root_help_requested,
    symlink_subcommand_for_stem,
};

fn with_cli_command(test: impl FnOnce(clap::Command) + Send + 'static) {
    std::thread::Builder::new()
        .name("cli-command-test".to_owned())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || test(Cli::command()))
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn sdk_checkout_binding_is_only_read_from_the_process_environment() {
    const CASE: &str = "CRAB_TEST_CHECKOUT_DOTENV_CASE";
    const ORDINARY_VALUE: &str = "CRAB_TEST_ORDINARY_DOTENV_VALUE";
    let binding = super::DIRECT_CDN_CHECKOUT_BINDING_ENV;
    if let Ok(case) = std::env::var(CASE) {
        super::load_env_layered();
        let (expected, ordinary) = if case == "delegated" {
            ("operation-binding", None)
        } else {
            ("", Some("loaded"))
        };
        assert_eq!(std::env::var(binding).as_deref(), Ok(expected));
        assert_eq!(std::env::var(ORDINARY_VALUE).ok().as_deref(), ordinary);
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(
        scratch.path().join(".env"),
        format!("{binding}=dotenv-binding\n{ORDINARY_VALUE}=loaded\n"),
    )
    .unwrap();
    for case in ["ordinary", "delegated"] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "tests::sdk_checkout_binding_is_only_read_from_the_process_environment",
            ])
            .current_dir(scratch.path())
            .env("HOME", scratch.path())
            .env(CASE, case)
            .env_remove(binding)
            .env_remove(ORDINARY_VALUE);
        if case == "delegated" {
            child.env(binding, "operation-binding");
        }
        assert!(child.status().unwrap().success(), "{case}");
    }
}

#[test]
fn init_has_one_remote_publication_path() {
    parse_cli_on_large_stack(|| {
        let parsed = Cli::try_parse_from(["crab", "init", "crab://bucket/repo"])
            .expect("canonical init syntax should parse");
        assert!(matches!(parsed.cmd, Some(Cmd::Init { .. })));

        let error = match Cli::try_parse_from(["crab", "init", "--remote", "crab://bucket/repo"]) {
            Ok(_) => panic!("retired init selector remained as a compatibility path"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    });
}

#[test]
fn mirror_is_the_only_external_git_import_command() {
    parse_cli_on_large_stack(|| {
        let parsed = Cli::try_parse_from([
            "crab",
            "mirror",
            "https://github.com/org/repo.git",
            "crab://bucket/repo",
        ])
        .expect("mirror should parse hosted Git sources");
        assert!(matches!(parsed.cmd, Some(Cmd::Mirror(_))));

        let error = match Cli::try_parse_from([
            "crab",
            "github",
            "import",
            "org/repo",
            "crab://bucket/repo",
        ]) {
            Ok(_) => panic!("retired GitHub import command remained available"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
    });
}

#[test]
fn root_help_groups_every_user_facing_command_once() {
    with_cli_command(|command| {
        let mut expected: Vec<&str> = command
            .get_subcommands()
            .filter(|subcommand| !subcommand.is_hide_set())
            .map(clap::Command::get_name)
            .collect();
        expected.sort_unstable();

        let mut categorized: Vec<&str> = COMMAND_SECTIONS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        let categorized_count = categorized.len();
        categorized.sort_unstable();
        categorized.dedup();

        assert_eq!(categorized.len(), categorized_count);
        assert_eq!(categorized, expected);
    });
}

#[test]
fn gc_fence_migration_requires_explicit_quiescence_to_apply() {
    parse_cli_on_large_stack(|| {
        let args = [
            "crab",
            "migrate",
            "gc-fence",
            "--remote",
            "crab://bucket/org/repo",
            "--domain",
            "org/repo",
        ];
        assert!(Cli::try_parse_from(args).is_ok());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--apply"])).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--apply", "--quiesced"])).is_ok());
    });
}

#[test]
fn upgrade_cli_has_a_dedicated_argument_free_help_surface() {
    parse_cli_on_large_stack(|| {
        let parsed =
            Cli::try_parse_from(["crab", "upgrade"]).expect("argument-free upgrade should parse");
        assert!(matches!(parsed.cmd, Some(Cmd::Upgrade)));

        let help = Cli::try_parse_from(["crab", "upgrade", "--help"])
            .err()
            .expect("help should stop before command dispatch");
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        let rendered = help.to_string();
        assert!(rendered.contains("Usage: crab upgrade"));
        assert!(rendered.contains("crab upgrade"));

        let unexpected = Cli::try_parse_from(["crab", "upgrade", "now"])
            .err()
            .expect("upgrade arguments should be rejected by clap");
        assert_eq!(unexpected.kind(), clap::error::ErrorKind::UnknownArgument);
    });
}

#[test]
fn root_help_renders_top_level_commands_in_sections() {
    with_cli_command(|command| {
        let help = render_root_help(&command);

        assert!(help.contains("Get started"));
        assert!(help.contains("Large files and working tree"));
        assert!(help.contains("Workflows, data, and experiments"));
        assert!(help.contains("  hydrate"));
        assert!(help.contains("  exp"));
        assert!(!help.contains("crab files"));
    });
}

#[test]
fn root_help_flags_are_intercepted_without_hiding_command_help() {
    assert!(root_help_requested(&["crab".into(), "--help".into()]));
    assert!(root_help_requested(&[
        "crab".into(),
        "--log-level".into(),
        "debug".into(),
        "help".into(),
    ]));
    assert!(!root_help_requested(&[
        "crab".into(),
        "hydrate".into(),
        "--help".into(),
    ]));
}

#[test]
fn bare_name_detected_as_remote_helper() {
    let argv0 = "git-remote-crab";
    assert!(
        Path::new(argv0)
            .file_stem()
            .is_some_and(|s| s == REMOTE_HELPER_STEM)
    );
}

#[test]
fn absolute_path_detected_as_remote_helper() {
    let argv0 = "/usr/local/bin/git-remote-crab";
    assert!(
        Path::new(argv0)
            .file_stem()
            .is_some_and(|s| s == REMOTE_HELPER_STEM)
    );
}

#[test]
fn relative_path_detected_as_remote_helper() {
    let argv0 = "./bin/git-remote-crab";
    assert!(
        Path::new(argv0)
            .file_stem()
            .is_some_and(|s| s == REMOTE_HELPER_STEM)
    );
}

#[test]
fn normal_binary_not_detected_as_remote_helper() {
    let argv0 = "crab";
    assert!(
        !Path::new(argv0)
            .file_stem()
            .is_some_and(|s| s == REMOTE_HELPER_STEM)
    );
}

#[test]
fn normal_binary_with_path_not_detected() {
    let argv0 = "/usr/local/bin/crab";
    assert!(
        !Path::new(argv0)
            .file_stem()
            .is_some_and(|s| s == REMOTE_HELPER_STEM)
    );
}

/// Extract the subcommand from a `crab-{cmd}` file stem, mirroring
/// the logic in `main()`.
fn extract_symlink_subcmd(argv0: &str) -> Option<String> {
    let stem = Path::new(argv0).file_stem()?.to_str()?;
    symlink_subcommand_for_stem(stem)
}

#[test]
fn only_credential_operations_finish_without_an_async_runtime() {
    for (args, helper) in [
        (vec!["crab", "auth", "git-credential", "store"], true),
        (vec!["crab", "auth", "git-credential", "erase"], true),
        (vec!["crab", "auth", "status"], false),
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        let Some(Cmd::Hosted(command)) = cli.cmd else {
            panic!("expected a hosted command");
        };
        assert_eq!(
            command.git_credential().transpose().unwrap().is_some(),
            helper
        );
    }
}

#[test]
fn symlink_gc_dispatches() {
    assert_eq!(extract_symlink_subcmd("crab-gc").as_deref(), Some("gc"));
}

#[test]
fn symlink_fsck_dispatches() {
    assert_eq!(extract_symlink_subcmd("crab-fsck").as_deref(), Some("fsck"));
}

#[test]
fn symlink_init_dispatches() {
    assert_eq!(extract_symlink_subcmd("crab-init").as_deref(), Some("init"));
}

#[test]
fn symlink_with_absolute_path() {
    assert_eq!(
        extract_symlink_subcmd("/usr/local/bin/crab-gc").as_deref(),
        Some("gc")
    );
}

#[test]
fn symlink_with_relative_path() {
    assert_eq!(
        extract_symlink_subcmd("./bin/crab-fsck").as_deref(),
        Some("fsck")
    );
}

#[test]
fn symlink_filter_process_dispatches() {
    assert_eq!(
        extract_symlink_subcmd("crab-filter-process").as_deref(),
        Some("filter-process")
    );
}

#[test]
fn plain_crab_no_symlink_subcmd() {
    assert_eq!(extract_symlink_subcmd("crab"), None);
}

#[test]
fn remote_helper_not_treated_as_symlink() {
    assert_eq!(extract_symlink_subcmd("git-remote-crab"), None);
}

#[test]
fn fuse_mount_not_treated_as_symlink() {
    assert_eq!(extract_symlink_subcmd("crab-fuse-mount"), None);
}

#[test]
fn nfs_mount_not_treated_as_symlink() {
    assert_eq!(extract_symlink_subcmd("crab-nfs-mount"), None);
}

#[test]
fn coordinator_start_is_identified_from_parsed_arguments() {
    parse_cli_on_large_stack(|| {
        for (args, standalone) in [
            ("coordinator start", true),
            ("--log-level debug coordinator start --foreground", true),
            ("coordinator stop", false),
            ("mount list", false),
        ] {
            let cli =
                Cli::try_parse_from(["crab"].into_iter().chain(args.split_whitespace())).unwrap();
            assert_eq!(
                matches!(
                    cli.cmd,
                    Some(Cmd::Coordinator(
                        crab::cmd::coordinator::CoordinatorCmd::Start { .. }
                    ))
                ),
                standalone
            );
        }
    });
}

#[test]
fn hydrate_remote_missing_allows_local_fallback() {
    let config = Config::default();

    let resolved = resolve_hydrate_remote_url(&config).unwrap();

    assert!(resolved.is_none());
}

#[test]
fn hydrate_remote_parses_crab_url() {
    let mut config = Config::default();
    config.remote_url = Some("crab://primary-bucket/org/repo".to_owned());

    let resolved = resolve_hydrate_remote_url(&config).unwrap().unwrap();

    assert_eq!(resolved.bucket, "primary-bucket");
    assert_eq!(resolved.repo_path, "org/repo");
}

#[test]
fn hydrate_remote_rejects_empty_configured_remote() {
    let mut config = Config::default();
    config.remote_url = Some(String::new());

    let err = resolve_hydrate_remote_url(&config).unwrap_err();

    assert!(matches!(
        err,
        CrabError::Configuration { ref key, .. } if key == "remote.url"
    ));
}

#[test]
fn hydrate_remote_rejects_malformed_configured_remote() {
    let mut config = Config::default();
    config.remote_url = Some("not-a-crab-url".to_owned());

    let err = resolve_hydrate_remote_url(&config).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn filter_process_skips_remote_smudge_for_plain_lazy_checkout() {
    let mut config = Config::default();
    config.checkout.lazy = true;
    config.hydrate.auto = false;

    assert!(!filter_process_should_wire_remote_smudge(&config));
}

#[test]
fn filter_process_wires_remote_smudge_for_eager_or_auto_checkout() {
    let mut eager = Config::default();
    eager.checkout.lazy = false;
    eager.hydrate.auto = false;

    let mut auto = Config::default();
    auto.checkout.lazy = true;
    auto.hydrate.auto = true;

    assert!(filter_process_should_wire_remote_smudge(&eager));
    assert!(filter_process_should_wire_remote_smudge(&auto));
}

fn parse_cli_on_large_stack<T>(f: impl FnOnce() -> T + Send + 'static) -> T
where
    T: Send + 'static,
{
    // The top-level Clap tree is large enough to exceed the default
    // test-thread stack on some platforms.
    std::thread::Builder::new()
        .name("cli-parse".to_owned())
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn retired_commands_cannot_select_a_service_or_change_local_state() {
    parse_cli_on_large_stack(|| {
        for command in [
            "organization",
            "member",
            "service-account",
            "login",
            "logout",
            "managed",
            "cache",
            "workflow",
            "run",
        ] {
            let error = Cli::try_parse_from(["crab", command]).err().unwrap();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::InvalidSubcommand,
                "{command}"
            );
        }
    });
}

#[test]
fn moved_commands_reject_retired_selectors() {
    parse_cli_on_large_stack(|| {
        for args in [
            "repo create team/models --service old",
            "repo list team --cursor old",
            "auth login --provider aws-oidc",
            "storage status --workflow",
            "storage auth login https://crab.build",
            "storage auth logout crab.build",
            "storage auth status --service crab.build",
            "data workflow status -R",
        ] {
            let error =
                Cli::try_parse_from(["crab"].into_iter().chain(args.split_ascii_whitespace()))
                    .err()
                    .unwrap();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{args}"
            );
        }
    });
}

#[test]
fn hosted_storage_and_data_commands_select_distinct_machine_schemas() {
    parse_cli_on_large_stack(|| {
        for (path, schema) in [
            (
                "auth login --hostname example.org --with-token",
                "server.auth.login",
            ),
            ("auth logout", "server.auth.logout"),
            ("auth setup-git", "server.auth.setup-git"),
            ("auth status", "server.auth.status"),
            ("repo list", "server.repo.list"),
            (
                "repo list team --visibility private --fork --archived --after cursor",
                "server.repo.list",
            ),
            ("repo list --source --no-archived", "server.repo.list"),
            ("issue list --after cursor", "server.issue.list"),
            ("pr list --after cursor", "server.pr.list"),
            ("search issues topic --after cursor", "server.search.issues"),
            ("label list --after cursor", "server.label.list"),
            ("org list --after cursor", "server.org.list"),
            ("repo view", "server.repo.view"),
            (
                "repo create demo --private --add-readme -g Rust -l MIT",
                "server.repo.create",
            ),
            ("repo license list", "server.repo.license.list"),
            ("repo gitignore view C++", "server.repo.gitignore.view"),
            ("repo edit -R team/docs --template", "server.repo.edit"),
            ("repo rename new -R team/old --yes", "server.repo.rename"),
            ("repo archive team/demo --yes", "server.repo.archive"),
            ("repo unarchive team/demo --yes", "server.repo.unarchive"),
            ("repo delete team/demo --preview", "server.repo.delete"),
            ("repo fork team/demo --org research", "server.repo.fork"),
            ("repo sync team/demo -b main", "server.repo.sync"),
            (
                "repo create demo --source . --remote upstream --push --private",
                "server.repo.create",
            ),
            ("repo clone me/demo", "server.repo.clone"),
            (
                "auth switch --hostname test.example --user bob",
                "server.auth.switch",
            ),
            ("auth login --web", "server.auth.login"),
            ("auth login --web --headless", "server.auth.login"),
            ("org list", "server.org.list"),
            ("label list", "server.label.list"),
            ("label create bug --color ff0000", "server.label.create"),
            ("label edit bug --name new", "server.label.edit"),
            ("label delete bug --yes", "server.label.delete"),
            ("label clone source/repo -R dest/repo", "server.label.clone"),
            (
                "issue create --title demo --label bug",
                "server.issue.create",
            ),
            ("issue list -R team/demo", "server.issue.list"),
            ("issue status", "server.issue.status"),
            ("issue view 1", "server.issue.view"),
            ("issue edit 1 --title demo", "server.issue.edit"),
            ("issue comment 1 --body test", "server.issue.comment"),
            ("issue close 1 --reason not-planned", "server.issue.close"),
            ("issue reopen 1", "server.issue.reopen"),
            ("status", "server.status"),
            (
                "status --relation assigned --cursor -token",
                "server.status",
            ),
            ("status --relation review-requested", "server.status"),
            (
                "repo read-dir -R team/tools --ref main",
                "server.repo.read-dir",
            ),
            (
                "repo read-file src/lib.rs -R team/tools",
                "server.repo.read-file",
            ),
            ("search repos guide", "server.search.repos"),
            (
                "search code -R team/tools --ref main guide",
                "server.search.code",
            ),
            ("search code guide", "server.search.code"),
            ("search issues --workspace guide", "server.search.issues"),
            (
                "search prs --workspace --owner team guide",
                "server.search.prs",
            ),
            ("search issues label:bug", "server.search.issues"),
            ("search prs author:alice", "server.search.prs"),
            ("pr list --state merged", "server.pr.list"),
            ("pr view 1", "server.pr.view"),
            ("pr create -H work -B main -t demo", "server.pr.create"),
            ("issue develop 1 --name fix", "server.issue.develop"),
            ("issue pin 1", "server.issue.pin"),
            ("issue unpin 1", "server.issue.unpin"),
            ("issue lock 1 --reason spam", "server.issue.lock"),
            ("issue unlock 1", "server.issue.unlock"),
            ("issue transfer 1 team/other --yes", "server.issue.transfer"),
            ("pr lock 1", "server.pr.lock"),
            ("pr unlock 1", "server.pr.unlock"),
            ("pr reviewers 1", "server.pr.reviewers"),
            ("pr update-branch 1 --rebase", "server.pr.update-branch"),
            ("pr edit 1 --base stable", "server.pr.edit"),
            ("pr edit 1 --add-reviewer bob", "server.pr.edit"),
            ("pr edit 1 --remove-reviewer bob", "server.pr.edit"),
            (
                "pr inline 1 --path guide --line 2 -b note --match-head-commit head",
                "server.pr.inline",
            ),
            ("pr pending-review 1", "server.pr.pending-review"),
            ("pr auto-merge 1", "server.pr.auto-merge"),
            ("pr merge 1 --auto --queue", "server.pr.merge"),
            ("pr merge 1 --disable-auto", "server.pr.merge"),
            ("pr status", "server.pr.status"),
            ("pr checkout 1", "server.pr.checkout"),
            ("pr edit 1 -t demo", "server.pr.edit"),
            ("pr comment 1 -b body", "server.pr.comment"),
            ("pr ready 1", "server.pr.ready"),
            ("pr close 1", "server.pr.close"),
            ("pr reopen 1", "server.pr.reopen"),
            ("pr review 1 --approve", "server.pr.review"),
            ("pr checks 1", "server.pr.checks"),
            ("pr merge 1 --merge --delete-branch", "server.pr.merge"),
            ("storage auth status", "auth.status"),
            ("storage status", "status"),
            ("storage cache stats", "cache.stats"),
            ("data workflow status --recursive", "workflow.status"),
            ("data run train", "workflow.stage_result"),
            ("data release list", "release.list"),
        ] {
            let cmd = Cli::try_parse_from(
                ["crab"]
                    .into_iter()
                    .chain(path.split_ascii_whitespace())
                    .chain(["--json"]),
            )
            .unwrap()
            .cmd
            .unwrap();
            assert_eq!(cmd.schema_name(), schema, "{path}");
            assert_eq!(cmd.output_mode(), OutputMode::Json, "{path}");
        }
    });
}

#[test]
fn collaboration_commands_reject_unsupported_and_conflicting_writes() {
    parse_cli_on_large_stack(|| {
        for args in [
            "repo create demo --source . --clone",
            "repo create demo --source . --license MIT",
            "repo create demo --push",
            "repo create demo --remote hosted",
            "repo delete",
            "repo delete team/demo --yes",
            "repo delete team/demo --preview --confirm expired",
            "repo delete team/demo --include-private-forks",
            "repo sync --force",
            "auth login --web --with-token",
            "auth login --headless --with-token",
            "pr review 1 --approve --request-changes",
            "pr merge 1 --rebase --squash",
            "pr merge 1 --admin",
            "pr edit 1 --base stable --title text",
            "pr edit 1 --add-reviewer bob --remove-reviewer alice",
            "issue transfer 1 --yes",
            "issue develop 1 --list --name main",
            "pr inline 1 --path file --line 0 -b note --match-head-commit head",
            "pr pending-review 1 --discard",
            "pr pending-review 1 --submit approve",
            "pr merge 1 --auto --disable-auto",
            "pr merge 1 --auto --delete-branch",
            "pr merge 1 --queue",
            "issue close 1 --reason duplicate",
            "issue list --limit 0",
            "search prs --limit 10001 bug",
            "search prs --workspace -R team/tools guide",
            "search issues --owner team guide",
            "search code --ref main guide",
            "repo read-dir --limit 201",
            "repo read-file path --path-hex 00",
            "status --workflow",
            "status --porcelain",
            "status --kind issue",
        ] {
            assert!(
                Cli::try_parse_from(["crab"].into_iter().chain(args.split_ascii_whitespace()))
                    .is_err(),
                "{args}"
            );
        }
        let cmd = Cli::try_parse_from(["crab", "pr", "diff", "12"])
            .unwrap()
            .cmd
            .unwrap();
        assert_eq!(cmd.schema_name(), "server.pr.diff");
        assert_eq!(cmd.output_mode(), OutputMode::Text);
    });
}

#[test]
fn download_cli_parses_hf_shaped_options() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "download",
            "crab://bucket/org/repo",
            "config.json",
            "models/",
            "--revision",
            "main",
            "--include",
            "*.gguf",
            "--exclude",
            "*Q8_0*",
            "--cache-dir",
            "cache",
            "--local-dir",
            "out",
            "--force-download",
            "--dry-run",
            "--max-workers",
            "16",
            "--quiet",
            "--jsonl",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Download {
                repo,
                paths,
                revision,
                include,
                exclude,
                cache_dir,
                local_dir,
                force_download,
                dry_run,
                max_workers,
                quiet,
                json,
                jsonl,
            }) => {
                assert_eq!(repo, "crab://bucket/org/repo");
                assert_eq!(paths, vec!["config.json", "models/"]);
                assert_eq!(revision.as_deref(), Some("main"));
                assert_eq!(include, vec!["*.gguf"]);
                assert_eq!(exclude, vec!["*Q8_0*"]);
                assert_eq!(cache_dir.as_deref(), Some(Path::new("cache")));
                assert_eq!(local_dir.as_deref(), Some(Path::new("out")));
                assert!(force_download);
                assert!(dry_run);
                assert_eq!(max_workers, Some(16));
                assert!(quiet);
                assert!(!json);
                assert!(jsonl);
            }
            _ => unreachable!("download command should parse"),
        }
    });
}

#[test]
fn get_alias_parses_as_download() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from(["crab", "get", "repo", "file.txt"]).unwrap();

        match cli.cmd {
            Some(Cmd::Download { repo, paths, .. }) => {
                assert_eq!(repo, "repo");
                assert_eq!(paths, vec!["file.txt"]);
            }
            _ => unreachable!("get should parse as download"),
        }
    });
}

#[test]
fn pull_machine_errors_keep_the_selected_mode_and_schema() {
    parse_cli_on_large_stack(|| {
        for (flag, mode) in [("--json", OutputMode::Json), ("--jsonl", OutputMode::Jsonl)] {
            let cli = Cli::try_parse_from(["crab", "pull", flag]).unwrap();
            let command = cli.cmd.as_ref().unwrap();
            assert_eq!(
                (command.output_mode(), command.schema_name()),
                (mode, "pull")
            );
        }
    });
}

#[test]
fn workflow_data_and_artifact_commands_keep_dispatch_contracts() {
    parse_cli_on_large_stack(|| {
        let artifacts = Cli::try_parse_from([
            "crab",
            "artifacts",
            "get",
            "model",
            "--version",
            &format!("b3:{}", "aa".repeat(32)),
            "--json",
        ])
        .unwrap();
        let artifact_command = artifacts.cmd.as_ref().unwrap();
        assert_eq!(artifact_command.schema_name(), "artifacts");
        assert_eq!(artifact_command.output_mode(), OutputMode::Json);

        let data = Cli::try_parse_from(["crab", "data", "list", "--jsonl"]).unwrap();
        let data_command = data.cmd.as_ref().unwrap();
        assert_eq!(data_command.schema_name(), "data");
        assert_eq!(data_command.output_mode(), OutputMode::Jsonl);

        let checkpoint =
            Cli::try_parse_from(["crab", "data", "workflow", "checkpoint", "--json"]).unwrap();
        let checkpoint_command = checkpoint.cmd.as_ref().unwrap();
        assert_eq!(checkpoint_command.schema_name(), "workflow.checkpoint");
        assert_eq!(checkpoint_command.output_mode(), OutputMode::Json);
    });
}

#[test]
fn recover_history_parses_list_prune_verify_and_explicit_restore() {
    parse_cli_on_large_stack(|| {
        let list = Cli::try_parse_from(["crab", "recover", "history", "list", "--json"]).unwrap();
        assert!(matches!(
            list.cmd,
            Some(Cmd::Recover(crab::cmd::recover::RecoverCmd::History {
                command: crab::cmd::history_recovery::HistoryCmd::List(_)
            }))
        ));

        let prune = Cli::try_parse_from([
            "crab",
            "recover",
            "history",
            "prune",
            "--keep-last",
            "10",
            "--apply",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            prune.cmd,
            Some(Cmd::Recover(crab::cmd::recover::RecoverCmd::History {
                command: crab::cmd::history_recovery::HistoryCmd::Prune(args)
            })) if args.keep_last == 10 && args.apply && args.json
        ));
        assert!(
            Cli::try_parse_from(["crab", "recover", "history", "prune", "--keep-last", "0",])
                .is_err()
        );

        let verify = Cli::try_parse_from([
            "crab",
            "recover",
            "history",
            "verify",
            "42",
            "--digest",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ])
        .unwrap();
        assert!(matches!(
            verify.cmd,
            Some(Cmd::Recover(crab::cmd::recover::RecoverCmd::History {
                command: crab::cmd::history_recovery::HistoryCmd::Verify(_)
            }))
        ));

        let restore =
            Cli::try_parse_from(["crab", "recover", "history", "restore", "42", "--apply"])
                .unwrap();
        assert!(matches!(
            restore.cmd,
            Some(Cmd::Recover(
                crab::cmd::recover::RecoverCmd::History {
                    command: crab::cmd::history_recovery::HistoryCmd::Restore(args)
                }
            )) if args.apply
        ));
    });
}

#[test]
fn recover_history_format_upgrade_is_preview_unless_apply_is_explicit() {
    parse_cli_on_large_stack(|| {
        for apply in [false, true] {
            let mut arguments = vec!["crab", "recover", "history", "upgrade-format", "--json"];
            if apply {
                arguments.push("--apply");
            }
            let parsed = Cli::try_parse_from(arguments).unwrap();
            let Some(Cmd::Recover(crab::cmd::recover::RecoverCmd::History { command })) =
                parsed.cmd
            else {
                panic!("expected history format upgrade");
            };
            assert_eq!(command.applies_upgrade(), apply);
            assert_eq!(command.schema_name(), "recover.history.upgrade-format");
            assert_eq!(command.output_mode(), OutputMode::Json);
        }
    });
}

#[test]
fn optimize_xorbs_parses_profile_args() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "optimize",
            "xorbs",
            "--profile",
            "ml",
            "--dry-run",
            "--json",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Optimize(OptimizeCmd::Xorbs(args))) => {
                assert_eq!(args.profile.as_deref(), Some("ml"));
                assert!(args.dry_run);
                assert!(args.json);
            }
            _ => unreachable!("optimize xorbs should parse"),
        }
    });
}

#[test]
fn optimize_plan_and_apply_parse_operator_workflow_args() {
    parse_cli_on_large_stack(|| {
        let plan = Cli::try_parse_from([
            "crab",
            "optimize",
            "plan",
            "--inventory-source",
            "live",
            "--sample",
            "0.25",
            "--include-xorbs",
            "--profile",
            "dataset",
            "--json",
        ])
        .unwrap();
        match plan.cmd {
            Some(Cmd::Optimize(OptimizeCmd::Plan(args))) => {
                assert_eq!(args.inventory_source.as_deref(), Some("live"));
                assert_eq!(args.sample, Some(0.25));
                assert!(args.include_xorbs);
                assert_eq!(args.profile.as_deref(), Some("dataset"));
                assert!(args.json);
            }
            _ => unreachable!("optimize plan should parse"),
        }

        let apply = Cli::try_parse_from([
            "crab",
            "optimize",
            "apply",
            "--skip-tiers",
            "--skip-cache",
            "--skip-replicas",
            "--json",
        ])
        .unwrap();
        match apply.cmd {
            Some(Cmd::Optimize(OptimizeCmd::Apply(args))) => {
                assert!(args.skip_tiers);
                assert!(args.skip_cache);
                assert!(args.skip_replicas);
                assert!(args.json);
            }
            _ => unreachable!("optimize apply should parse"),
        }
    });
}

#[test]
fn legacy_xorb_rewrite_command_is_removed() {
    parse_cli_on_large_stack(|| {
        assert!(Cli::try_parse_from(["crab", "restripe", "--dry-run"]).is_err());
    });
}

#[test]
fn metadb_generation_owner_parses_runtime_controls() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "metadb",
            "owner",
            "--once",
            "--interval",
            "7",
            "--jsonl",
        ])
        .unwrap();
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Metadb(crab::cmd::metadb::MetadbCommand::Owner {
                once: true,
                interval: 7,
                jsonl: true,
            }))
        ));
    });
}

#[test]
fn optimize_groups_parse_existing_maintenance_surfaces() {
    parse_cli_on_large_stack(|| {
        let packs =
            Cli::try_parse_from(["crab", "optimize", "packs", "--dry-run", "--json"]).unwrap();
        assert!(matches!(
            packs.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Packs {
                dry_run: true,
                json: true,
                ..
            }))
        ));

        let shards = Cli::try_parse_from([
            "crab",
            "optimize",
            "shards",
            "--repo",
            "org/models",
            "--bucket",
            "bucket",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            shards.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Shards {
                repo,
                bucket,
                dry_run: true,
                ..
            })) if repo == "org/models" && bucket == "bucket"
        ));

        let tiers =
            Cli::try_parse_from(["crab", "optimize", "tiers", "plan", "--dry-run"]).unwrap();
        assert!(matches!(
            tiers.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Tiers { .. }))
        ));

        let cache =
            Cli::try_parse_from(["crab", "optimize", "cache", "prune", "--dry-run"]).unwrap();
        assert!(matches!(
            cache.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Cache(OptimizeCacheCmd::Prune {
                dry_run: true,
                ..
            })))
        ));

        let indexes =
            Cli::try_parse_from(["crab", "optimize", "indexes", "diagnose", "--deep"]).unwrap();
        assert!(matches!(
            indexes.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Indexes(
                OptimizeIndexesCmd::Diagnose { deep: true, .. }
            )))
        ));

        let lfs = Cli::try_parse_from(["crab", "optimize", "lfs", "dedup", "--dry-run"]).unwrap();
        assert!(matches!(
            lfs.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Lfs(OptimizeLfsCmd::Dedup {
                dry_run: true,
                ..
            })))
        ));

        let workflow_cache = Cli::try_parse_from([
            "crab",
            "optimize",
            "workflow-cache",
            "journal-gc",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            workflow_cache.cmd,
            Some(Cmd::Optimize(OptimizeCmd::WorkflowCache(
                OptimizeWorkflowCacheCmd::JournalGc(_)
            )))
        ));

        let replicas =
            Cli::try_parse_from(["crab", "optimize", "replicas", "status", "--json"]).unwrap();
        assert!(matches!(
            replicas.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Replicas(
                OptimizeReplicasCmd::Status(_)
            )))
        ));

        let repo = Cli::try_parse_from(["crab", "optimize", "repo", "--json"]).unwrap();
        assert!(matches!(
            repo.cmd,
            Some(Cmd::Optimize(OptimizeCmd::Repo(args))) if args.json
        ));
    });
}

#[test]
fn mount_commit_uses_m_for_message() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "mount",
            "commit",
            "-m",
            "publish overlay",
            "--mountpoint",
            "view",
            "--push",
            "--json",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Mount {
                sub:
                    Some(super::MountCmd::Commit {
                        mountpoint,
                        message,
                        push,
                        json,
                    }),
                ..
            }) => {
                assert_eq!(mountpoint, Path::new("view"));
                assert_eq!(message, "publish overlay");
                assert!(push);
                assert!(json);
            }
            _ => unreachable!("mount commit should parse"),
        }
    });
}

#[test]
fn daemon_commit_parses_message_push_and_json() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "daemon",
            "commit",
            "--name",
            "repo-a",
            "-m",
            "publish overlay",
            "--push",
            "--json",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Daemon {
                sub:
                    Some(super::DaemonCmd::Commit {
                        name,
                        message,
                        push,
                        json,
                    }),
                ..
            }) => {
                assert_eq!(name, "repo-a");
                assert_eq!(message, "publish overlay");
                assert!(push);
                assert!(json);
            }
            _ => unreachable!("daemon commit should parse"),
        }
    });
}

#[test]
fn daemon_add_repo_parses_nfs_backend() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "daemon",
            "add-repo",
            "--name",
            "repo-a",
            "--remote",
            "https://github.com/example/repo-a.git",
            "--mount-root",
            "/mnt/repos",
            "--backend",
            "nfs",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Daemon {
                sub: Some(super::DaemonCmd::AddRepo { backend, .. }),
                ..
            }) => assert_eq!(backend, super::DaemonMountBackendArg::Nfs),
            _ => unreachable!("daemon add-repo should parse"),
        }
    });
}

#[test]
fn ship_rebase_retry_default_supports_large_swarms() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from([
            "crab",
            "ship",
            ".",
            "-m",
            "agent update",
            "--rebase-on-non-fast-forward",
        ])
        .unwrap();

        match cli.cmd {
            Some(Cmd::Ship {
                rebase_retry_limit,
                remote,
                ..
            }) => {
                assert_eq!(rebase_retry_limit, 256);
                assert_eq!(remote, None);
            }
            _ => unreachable!("ship command should parse"),
        }
    });
}

#[test]
fn parse_duration_hours() {
    let d = super::parse_duration_str("1h").unwrap();
    assert_eq!(d, std::time::Duration::from_secs(3600));
}

#[test]
fn parse_duration_minutes() {
    let d = super::parse_duration_str("30m").unwrap();
    assert_eq!(d, std::time::Duration::from_secs(1800));
}

#[test]
fn parse_duration_seconds() {
    let d = super::parse_duration_str("90s").unwrap();
    assert_eq!(d, std::time::Duration::from_secs(90));
}

#[test]
fn parse_duration_bare_number_defaults_to_seconds() {
    let d = super::parse_duration_str("120").unwrap();
    assert_eq!(d, std::time::Duration::from_secs(120));
}

#[test]
fn parse_duration_24h() {
    let d = super::parse_duration_str("24h").unwrap();
    assert_eq!(d, std::time::Duration::from_secs(86400));
}

#[test]
fn parse_duration_empty_errors() {
    assert!(super::parse_duration_str("").is_err());
}

#[test]
fn parse_duration_invalid_errors() {
    assert!(super::parse_duration_str("abc").is_err());
}

#[test]
fn gc_grace_period_uses_config_when_omitted() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from(["crab", "gc"]).unwrap();
        match cli.cmd {
            Some(Cmd::Gc { grace_period, .. }) => assert_eq!(grace_period, None),
            _ => unreachable!("gc command should parse"),
        }
    });
}

#[test]
fn gc_grace_period_preserves_explicit_override() {
    parse_cli_on_large_stack(|| {
        let cli = Cli::try_parse_from(["crab", "gc", "--grace-period", "2h"]).unwrap();
        match cli.cmd {
            Some(Cmd::Gc { grace_period, .. }) => {
                assert_eq!(grace_period.as_deref(), Some("2h"));
            }
            _ => unreachable!("gc command should parse"),
        }
    });
}

#[test]
fn hosted_planning_commands_select_versioned_schemas_and_reject_ambiguous_writes() {
    parse_cli_on_large_stack(|| {
        let id = "0195434a-b17f-7b6b-b855-d0bf045dd621";
        for line in [
            "project list --org ID",
            "project view ID",
            "project template-list",
            "project create --title Test",
            "project edit ID --title Renamed --version 2",
            "project close ID --version 2",
            "project mark-template ID --version 2",
            "project copy ID --version 3 -t Copy",
            "project field-list ID",
            "project field-create ID --version 1 --name Due --data-type date",
            "project field-delete ID --version 2 --id ID",
            "project item-list ID --cursor ID --revision 20",
            "project item-create ID --title Draft",
            "project item-add ID --issue 1",
            "project item-edit ID --id ID --version 2 --status Todo",
            "project item-delete ID --id ID --version 1",
            "project link ID --org ID --version 1 --repository ID",
            "project unlink ID --org ID --version 2 --repository ID",
            "release list -R dev/cli --limit 3 --cursor 4",
            "release view 1 --number",
            "release create v1 --target main --draft --request-id ID",
            "release edit v1 --version 1 --publish",
            "release delete v1 --version 2 --yes",
            "release upload v1 build.zip --version 1 --request-id ID",
            "release download v1 build.zip --dir out",
            "release delete-asset v1 build.zip --version 2 --yes",
            "ruleset list -R dev/cli",
            "ruleset view ID --inherited",
            "ruleset check main",
        ] {
            let args = line.replace("ID", id);
            let cmd = Cli::try_parse_from(
                ["crab"]
                    .into_iter()
                    .chain(args.split_ascii_whitespace())
                    .chain(["--json"]),
            )
            .unwrap()
            .cmd
            .unwrap();
            let path = args
                .split_ascii_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(".");
            assert_eq!(cmd.schema_name(), format!("server.{path}"));
            assert_eq!(cmd.output_mode(), OutputMode::Json);
        }
        for line in [
            "project list --org ID -R a/b",
            "project edit ID --version 1",
            "project close ID",
            "project field-create ID --version 1 --name Tag --data-type single-select",
            "project item-add ID --issue 1 --pr 2",
            "project item-add ID",
            "project item-edit ID --id ID --title change",
            "project item-edit ID --id ID --version 0 --title change",
            "project item-delete ID --id ID",
            "project item-list ID --revision 2",
            "project delete ID",
            "repo list --visibility internal",
            "repo list --archived --no-archived",
            "repo list --fork --source",
            "search issues guide --workspace --after old",
            "release publish",
            "release edit v1 --version 1",
            "release edit v1 --publish",
            "release delete v1 --version 1",
            "release upload v1 build.zip --version 0",
            "release delete-asset v1 build.zip --yes",
            "release list --limit 51",
            "ruleset check",
        ] {
            let args = line.replace("ID", id);
            assert!(
                Cli::try_parse_from(["crab"].into_iter().chain(args.split_ascii_whitespace()))
                    .is_err(),
                "{line}"
            );
        }
    });
}

#[test]
fn desktop_agent_is_absent_from_the_standalone_command_tree() {
    with_cli_command(|command| {
        assert!(command.find_subcommand("agent").is_none());
        let error = command
            .try_get_matches_from(["crab", "agent", "--skill"])
            .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
    });
}
