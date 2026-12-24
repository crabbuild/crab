//! Plans every workflow of a sample of projects as the server does, and lists
//! why it refuses the others. `SURVEY` names the checkouts, separated by colons.
//! `DEFS` names a folder with `uses.json`, whose keys are action names, and one
//! `owner__name.yml` for the definition of each action.
use crate::actions::{Discovery, Workflow, plan};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn definitions() -> BTreeMap<String, String> {
    let Ok(folder) = std::env::var("DEFS") else {
        return Default::default();
    };
    let uses = std::fs::read_to_string(format!("{folder}/uses.json")).unwrap();
    let uses: BTreeMap<String, usize> = serde_json::from_str(&uses).unwrap();
    let read = |name: &String| {
        let file = format!("{folder}/{}.yml", name.replace('/', "__"));
        Some((name.clone(), std::fs::read_to_string(file).ok()?))
    };
    uses.keys().filter_map(read).collect()
}

fn files(folder: &Path, found: &mut Vec<PathBuf>, depth: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() && !path.is_symlink() {
            if depth > 0 && !matches!(name.as_str(), "node_modules" | "target" | ".git") {
                files(&path, found, depth - 1);
            }
        } else if matches!(name.as_str(), "action.yml" | "action.yaml") {
            found.push(path);
        }
    }
}

// The reasons of refused references to actions that the sample lacks.
fn import(uses: &str, known: &BTreeMap<String, String>) -> Result<plan::Import, &'static str> {
    let (name, _) = uses.split_once('@').ok_or("unavailable action revision")?;
    let source = known.get(name).ok_or("unavailable action repository")?;
    Ok(plan::Import {
        repository: uuid::Uuid::from_u128(1),
        commit: "a".repeat(40),
        file: "action.yml".into(),
        source: source.clone(),
    })
}

// What a person would enter for the inputs that a workflow requires.
fn required(text: &str) -> serde_json::Map<String, serde_json::Value> {
    use yaml_rust2::{Yaml, YamlLoader};
    let Ok(docs) = YamlLoader::load_from_str(text) else {
        return Default::default();
    };
    let Some(Yaml::Hash(root)) = docs.first() else {
        return Default::default();
    };
    let on = root
        .iter()
        .find(|(k, _)| matches!(k, Yaml::Boolean(true)) || k.as_str() == Some("on"));
    let mut inputs = serde_json::Map::new();
    if let Some((_, on)) = on
        && let Yaml::Hash(map) = &on["workflow_dispatch"]["inputs"]
    {
        for (name, spec) in map {
            if spec["required"].as_bool() != Some(true) || !spec["default"].is_badvalue() {
                continue;
            }
            let value = match spec["type"].as_str() {
                Some("boolean") => serde_json::Value::Bool(true),
                Some("number") => 1.into(),
                Some("choice") => spec["options"][0].as_str().unwrap_or("x").into(),
                _ => "x".into(),
            };
            inputs.insert(name.as_str().unwrap_or("x").into(), value);
        }
    }
    inputs
}

#[test]
#[ignore = "needs checkouts of other projects"]
fn survey() {
    let known = definitions();
    let sample = std::env::var("SURVEY").expect("SURVEY names the checkouts to read");
    let mut roots: Vec<_> = sample.split(':').map(PathBuf::from).collect();
    roots.sort();
    let mut seen = BTreeSet::new();
    let mut table: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut all, mut good, mut named) = (0, 0, 0);
    for root in roots {
        let mut discovery = Discovery::default();
        let read = |path: &Path| std::fs::read_to_string(path).ok();
        let mut names: Vec<_> = std::fs::read_dir(root.join(".github/workflows"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        names.sort();
        let mut digest = String::new();
        for path in names {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
                continue;
            }
            let source = read(&path);
            digest.push_str(source.as_deref().unwrap_or_default());
            let source = source.filter(|text| text.len() <= 64 * 1024);
            discovery.workflows.push(Workflow {
                path: format!(".github/workflows/{name}"),
                oid: "a".repeat(40),
                diagnostic: None,
                source,
            });
        }
        // Several checkouts of one project count once.
        if !seen.insert(digest) {
            continue;
        }
        let mut actions = Vec::new();
        files(&root, &mut actions, 5);
        for path in actions {
            if let Some(source) = read(&path) {
                discovery.actions.insert(
                    path.strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    source,
                );
            }
        }
        // The server looks up every action that a definition names.
        let mut texts: Vec<String> = discovery
            .workflows
            .iter()
            .filter_map(|w| w.source.clone())
            .collect();
        texts.extend(discovery.actions.values().cloned());
        texts.extend(known.values().cloned());
        for text in texts {
            for uses in text
                .lines()
                .filter_map(|l| l.split_once("uses:"))
                .map(|(_, v)| {
                    v.split('#')
                        .next()
                        .unwrap()
                        .trim()
                        .trim_matches(['"', '\''])
                })
            {
                discovery
                    .imports
                    .insert(uses.to_owned(), import(uses, &known));
            }
        }
        let paths: Vec<_> = discovery.workflows.iter().map(|w| w.path.clone()).collect();
        for path in paths {
            let Some(text) = discovery
                .workflows
                .iter()
                .find(|w| w.path == path)
                .unwrap()
                .source
                .clone()
            else {
                table
                    .entry("file above 64 KiB".into())
                    .or_default()
                    .push(format!("{}/{path}", root.display()));
                all += 1;
                continue;
            };
            let has = |event: &str| text.lines().any(|line| line.contains(event));
            // Paths that the filters of this workflow can select.
            let mut changed: Vec<String> = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix("- "))
                .map(|item| {
                    item.split(" #")
                        .next()
                        .unwrap()
                        .trim()
                        .trim_matches(['"', '\''])
                })
                .filter(|item| {
                    !item.contains([' ', ':', '$', '!', '?', '[', '{'])
                        && item.contains(['.', '/', '*'])
                })
                .map(|item| item.replace("**", "a").replace('*', "a"))
                .take(290)
                .collect();
            changed.push("src/a".into());
            let changed = || Some(changed.clone());
            let events: Vec<(&str, plan::Event)> = vec![
                (
                    "push",
                    plan::Event::Push {
                        branch: "main".into(),
                        changed_paths: changed(),
                    },
                ),
                (
                    "push",
                    plan::Event::Push {
                        branch: "master".into(),
                        changed_paths: changed(),
                    },
                ),
                (
                    "pull_request",
                    plan::Event::PullRequest {
                        base: "main".into(),
                        activity: "synchronize".into(),
                        changed_paths: changed(),
                    },
                ),
                (
                    "pull_request",
                    plan::Event::PullRequest {
                        base: "master".into(),
                        activity: "synchronize".into(),
                        changed_paths: changed(),
                    },
                ),
                (
                    "workflow_dispatch",
                    plan::Event::WorkflowDispatch {
                        inputs: required(&text),
                    },
                ),
            ];
            let mut refused_events: Vec<String> = Vec::new();
            let mut result: Option<Result<bool, String>> = None;
            let mut labels: Vec<String> = Vec::new();
            for (name, event) in events {
                if !has(name) {
                    continue;
                }
                if matches!(result, Some(Ok(_))) {
                    match plan::preview(&discovery, &path, event, "refs/heads/main") {
                        Ok(plan) if !plan.jobs.is_empty() && !plan.supports_executor() => {
                            refused_events.push(format!("{name}: executor"))
                        }
                        Ok(_) => {}
                        Err(e) => refused_events.push(format!(
                            "{name}: {} {}:{}",
                            e.reason,
                            e.path,
                            e.line.unwrap_or(0)
                        )),
                    }
                    continue;
                }
                match plan::preview(&discovery, &path, event, "refs/heads/main") {
                    Ok(plan) if !plan.jobs.is_empty() => {
                        result = Some(Ok(plan.supports_executor()));
                        labels = plan.labels().iter().map(|l| l.to_string()).collect();
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if result.is_none() {
                            let line = e.line.unwrap_or(0);
                            let source = if e.path == path { &text } else { "" };
                            let near = source
                                .lines()
                                .nth(line.max(1) as usize - 1)
                                .unwrap_or("")
                                .trim()
                                .chars()
                                .take(110)
                                .collect::<String>();
                            result = Some(Err(format!("{}\t{}:{line}\t{near}", e.reason, e.path)));
                        }
                    }
                }
            }
            let project = root.display().to_string();
            if matches!(result, Some(Ok(true))) && !refused_events.is_empty() {
                table
                    .entry("[another trigger is refused]".into())
                    .or_default()
                    .push(format!("{project}/{path}\t{}", refused_events.join("; ")));
            }
            match result {
                None => table
                    .entry("(no supported trigger)".into())
                    .or_default()
                    .push(format!("{project}/{path}")),
                Some(Ok(true)) if !labels.is_empty() => {
                    all += 1;
                    named += 1;
                    table
                        .entry("(plans and runs once an approval names its labels)".into())
                        .or_default()
                        .push(format!("{project}/{path}\t{}", labels.join(", ")))
                }
                Some(Ok(true)) => {
                    all += 1;
                    good += 1;
                    table
                        .entry("(plans and runs)".into())
                        .or_default()
                        .push(format!("{project}/{path}"))
                }
                Some(Ok(false)) => {
                    all += 1;
                    table
                        .entry("(plans, but the executor refuses)".into())
                        .or_default()
                        .push(format!("{project}/{path}"))
                }
                Some(Err(text)) => {
                    all += 1;
                    let (reason, rest) = text.split_once('\t').unwrap();
                    table
                        .entry(reason.into())
                        .or_default()
                        .push(format!("{project}\t{rest}"));
                }
            }
        }
    }
    let mut rows: Vec<_> = table.into_iter().collect();
    rows.sort_by_key(|(_, list)| std::cmp::Reverse(list.len()));
    for (reason, list) in &rows {
        println!("## {:4} {reason}", list.len())
    }
    println!("== {good} of {all} workflows run, {named} more with approved labels");
    for (reason, list) in rows {
        for item in list {
            println!("{reason}\t{item}")
        }
    }
}
