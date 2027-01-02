//! Task-oriented root help for the Crab CLI.

use std::fmt::Write;

use clap::Command;

use crate::core::output::OutputMode;
use crate::core::style::CliStyle;

/// User-facing top-level commands grouped by common task.
pub const COMMAND_SECTIONS: &[(&str, &[&str])] = &[
    (
        "Crab Server",
        &[
            "auth", "repo", "org", "label", "issue", "pr", "project", "ruleset", "release",
            "search", "status", "api",
        ],
    ),
    (
        "Get started",
        &["configure", "init", "setup", "clone", "mirror", "doctor"],
    ),
    (
        "Repositories and everyday Git",
        &[
            "add", "reset", "push", "pull", "ship", "download", "worktree", "import", "export",
        ],
    ),
    (
        "Large files and working tree",
        &[
            "track",
            "untrack",
            "why",
            "hydrate",
            "dehydrate",
            "ls-files",
            "fetch",
            "prune",
            "adopt",
            "unadopt",
            "undo",
            "migrate",
            "diff",
            "lock",
            "unlock",
            "locks",
        ],
    ),
    (
        "Workflows, data, and experiments",
        &[
            "data",
            "artifacts",
            "repro",
            "stage",
            "freeze",
            "unfreeze",
            "exp",
            "results",
            "queue",
            "params",
            "metrics",
            "plots",
        ],
    ),
    (
        "Storage and performance",
        &[
            "du",
            "stat",
            "gc",
            "fsck",
            "compact",
            "repack",
            "maintenance",
            "optimize",
            "tier",
            "metadb",
            "storage",
            "staging",
            "replica",
        ],
    ),
    (
        "Mounts and compatibility",
        &["mount", "unmount", "daemon", "lfs"],
    ),
    ("Audit and recovery", &["audit", "recover"]),
    (
        "Configuration and tools",
        &[
            "config",
            "env",
            "logs",
            "install",
            "uninstall",
            "completions",
            "errors",
            "skills",
            "upgrade",
            "version",
        ],
    ),
];

/// Print the root help with commands organized into task-oriented sections.
pub fn print_root_help(command: &Command) {
    print!("{}", render_root_help(command));
}

/// Render the task-oriented root help.
#[must_use]
pub fn render_root_help(command: &Command) -> String {
    let columns = console::Term::stdout()
        .size_checked()
        .map_or(80, |(_, cols)| usize::from(cols));
    render_at_width(command, columns)
}

fn render_at_width(command: &Command, columns: usize) -> String {
    let style = CliStyle::resolve(OutputMode::Text);
    let width = COMMAND_SECTIONS
        .iter()
        .flat_map(|(_, commands)| *commands)
        .map(|command| command.len())
        .max()
        .unwrap_or_default();
    let mut output = format!(
        "{}   Git for code, models and data\n\nUsage: crab [OPTIONS] [COMMAND]\n\n{}\n",
        style.bold("Crab"),
        style.bold("Start here")
    );
    for (example, purpose) in [
        ("crab auth login", "Sign in to Crab Server"),
        ("crab clone <remote>", "Open a repository locally"),
        ("crab storage status", "Check local file hydration"),
        ("crab configure", "Set up a storage remote"),
    ] {
        let _ = writeln!(output, "  {example:<21} {purpose}");
    }

    for (heading, names) in COMMAND_SECTIONS {
        output.push('\n');
        output.push_str(&style.bold(heading));
        output.push('\n');
        for name in *names {
            let description = command
                .find_subcommand(name)
                .and_then(Command::get_about)
                .map_or_else(String::new, ToString::to_string);
            let _ = write!(output, "  {name:width$} ");
            let mut used = width + 3;
            for word in description.split_whitespace() {
                let len = if word.is_ascii() {
                    word.len()
                } else {
                    console::measure_text_width(word)
                };
                if used + 1 + len > columns {
                    output.push_str("\n    ");
                    used = 4;
                } else {
                    output.push(' ');
                    used += 1;
                }
                output.push_str(word);
                used += len;
            }
            output.push('\n');
        }
    }
    output.push('\n');
    output.push_str(&style.bold("Options"));
    output.push_str("\n      --log-level <LOG_LEVEL>  Set the log verbosity level\n");
    output.push_str("  -h, --help                   Print help\n");
    output.push_str("  -V, --version                Print version\n\n");
    output.push_str(&style.dim("Run `crab <command> --help` for command options."));
    output.push_str("\nDocs: https://crab.build/docs/cli\n");
    output
}
