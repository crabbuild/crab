use super::*;

#[test]
fn catalog_contains_all_crab_skill_domains() {
    for name in [
        "crab-cli-core",
        "crab-diagnostics-recovery",
        "crab-git-sync",
        "crab-large-files",
        "crab-lfs",
        "crab-managed-operations",
        "crab-mount",
        "crab-repository-lifecycle",
        "crab-storage-ops",
        "crab-tier-replication",
        "crab-workflow",
    ] {
        assert!(find_skill(name).is_ok(), "missing catalog entry: {name}");
    }
}

#[test]
fn provider_registry_covers_major_agent_hosts() {
    for provider in [
        "codex",
        "claude-code",
        "gemini-cli",
        "cursor",
        "windsurf",
        "cline",
        "roo",
        "github-copilot",
        "opencode",
        "openhands",
        "goose",
        "continue",
        "amp",
        "replit",
        "antigravity",
        "qwen-code",
        "kimi-code-cli",
        "junie",
        "droid",
        "trae",
        "qoder",
        "pi",
        "crush",
        "zed",
    ] {
        assert!(
            resolve_provider(provider, Some(Path::new("skills"))).is_ok(),
            "missing provider: {provider}"
        );
    }
    assert!(PROVIDER_SPECS.len() >= 70);
}

#[test]
fn provider_names_are_case_insensitive_and_project_roots_are_supported() -> Result<()> {
    let root = Path::new("project/.agents/skills");
    let (provider, resolved) = resolve_provider("OpenCode", Some(root))?;
    assert_eq!(provider, "opencode");
    assert_eq!(resolved, root);

    assert!(resolve_provider("eve", None).is_err());
    let (_, resolved) = resolve_provider("eve", Some(root))?;
    assert_eq!(resolved, root);
    Ok(())
}

#[test]
fn install_writes_a_self_contained_skill() -> Result<()> {
    let root = tempfile::tempdir().map_err(CrabError::Io)?;
    let destination = root.path().join("skill");
    let asset = find_skill("crab-large-files")?;

    install_skill(&destination, asset.content, false)?;

    let installed = std::fs::read_to_string(destination.join("SKILL.md"))?;
    assert_eq!(installed, asset.content);
    Ok(())
}

#[test]
fn install_requires_force_for_existing_skill_directory() -> Result<()> {
    let root = tempfile::tempdir().map_err(CrabError::Io)?;
    let destination = root.path().join("skill");
    std::fs::create_dir_all(&destination)?;
    std::fs::write(destination.join("SKILL.md"), "old")?;

    let error = install_skill(&destination, "new", false).expect_err("existing skill must fail");
    assert!(error.to_string().contains("--force"));
    Ok(())
}

#[test]
fn force_replaces_skill_without_removing_other_files() -> Result<()> {
    let root = tempfile::tempdir().map_err(CrabError::Io)?;
    let destination = root.path().join("skill");
    std::fs::create_dir_all(&destination)?;
    std::fs::write(destination.join("SKILL.md"), "old")?;
    std::fs::write(destination.join("local-notes.txt"), "keep")?;

    install_skill(&destination, "new", true)?;

    assert_eq!(
        std::fs::read_to_string(destination.join("SKILL.md"))?,
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("local-notes.txt"))?,
        "keep"
    );
    Ok(())
}

#[test]
fn install_rejects_path_traversal_names() {
    assert!(validate_name("../skill", "name").is_err());
    assert!(validate_name("nested/skill", "name").is_err());
    assert!(validate_name("skill-name", "name").is_ok());
}
