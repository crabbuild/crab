//! The programs of JavaScript actions.
use super::{Check, Value, fields, workspace_directory};

/// What a JavaScript action runs. Paths start at the root of its repository.
#[derive(Debug, PartialEq)]
pub(super) struct Script {
    /// The major version of Node.js.
    pub node: u8,
    pub main: String,
    /// The program that cleans up at the end of the job, and its condition.
    pub post: Option<(String, Value)>,
}

impl Script {
    /// Reads the `runs` of an action. None for the other kinds of actions.
    pub(super) fn parse(runs: &Value, folder: &str) -> Check<Option<Self>> {
        let using = runs["using"].as_str().unwrap_or_default();
        let node = match using.to_ascii_lowercase().as_str() {
            // GitHub also runs the oldest actions with a newer version.
            "node12" | "node16" | "node20" => 20,
            "node24" => 24,
            _ => return Ok(None),
        };
        if runs.get("pre").is_some() {
            return Err("unsupported pre phase of an action");
        }
        let runs = fields(runs, &["using", "main", "post", "post-if"])?;
        let program = |file: &Value| program(folder, file).ok_or("invalid program of an action");
        let post = match runs.get("post") {
            None => None,
            Some(file) => {
                let condition = runs.get("post-if").cloned();
                Some((program(file)?, condition.unwrap_or("always()".into())))
            }
        };
        Ok(Some(Self {
            node,
            main: program(runs.get("main").unwrap_or(&Value::Null))?,
            post,
        }))
    }
}

// An action in a folder can share the programs of its repository.
fn program(folder: &str, file: &Value) -> Option<String> {
    let mut path: Vec<_> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in file.as_str()?.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                path.pop()?;
            }
            part => path.push(part),
        }
    }
    let path = path.join("/");
    workspace_directory(&path).then_some(path)
}

#[cfg(test)]
#[test]
fn a_program_stays_in_the_repository_of_its_action() {
    use serde_json::json;
    let main = |folder: &str, main: Value| {
        let runs = json!({"using": "node20", "main": main});
        Script::parse(&runs, folder).map(|script| script.unwrap().main)
    };
    for (folder, file, expected) in [
        ("", "dist/index.js", Some("dist/index.js")),
        ("", "./dist//index.js", Some("dist/index.js")),
        ("save", "../dist/save/index.js", Some("dist/save/index.js")),
        ("save", "index.mjs", Some("save/index.mjs")),
        ("", "../index.js", None),
        ("save", "../../index.js", None),
        ("", ".git/config", None),
        ("", "", None),
        ("save", "", Some("save")),
    ] {
        let expected = expected.map(str::to_owned);
        let expected = expected.ok_or("invalid program of an action");
        assert_eq!(main(folder, file.into()), expected, "{folder} {file}");
    }
    assert!(main("", Value::Null).is_err() && main("", json!(["index.js"])).is_err());
}

#[cfg(test)]
#[test]
fn a_definition_selects_the_version_of_node_and_the_phases() {
    use serde_json::json;
    for (using, node) in [
        ("node12", Some(20)),
        ("node16", Some(20)),
        ("Node20", Some(20)),
        ("node24", Some(24)),
        ("node18", None),
        ("composite", None),
        ("docker", None),
        ("", None),
    ] {
        let script = Script::parse(&json!({"using": using, "main": "a.js"}), "").unwrap();
        assert_eq!(script.map(|script| script.node), node, "{using}");
    }
    let post = |mut runs: Value| {
        runs["using"] = "node24".into();
        runs["main"] = "a.js".into();
        Script::parse(&runs, "").map(|script| script.unwrap().post)
    };
    let always = Some(("b.js".to_owned(), json!("always()")));
    assert_eq!(post(json!({})), Ok(None));
    assert_eq!(post(json!({"post": "b.js"})), Ok(always));
    let success = Some(("b.js".to_owned(), json!("success()")));
    let runs = json!({"post": "b.js", "post-if": "success()"});
    assert_eq!(post(runs), Ok(success));
    let refused = post(json!({"pre": "c.js"}));
    assert_eq!(refused, Err("unsupported pre phase of an action"));
    assert!(post(json!({"image": "Dockerfile"})).is_err());
}
