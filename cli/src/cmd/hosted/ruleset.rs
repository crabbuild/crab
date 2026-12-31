//! Ruleset inspection. Matching and actor bypass belong to the receive policy on the server.
use clap::Subcommand;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Error, Result,
    collaboration::{Target, field, safe},
    discovery::url,
    snapshot,
};

#[derive(Subcommand)]
pub enum Ruleset {
    /// List repository rules and inherited organization rules.
    List,
    /// Inspect a rule by UUID. Use --inherited for an organization rule.
    View {
        id: Uuid,
        #[arg(long)]
        inherited: bool,
    },
    /// Show active rules for a branch or tag. This does not authorize a push.
    Check {
        name: String,
        #[arg(long)]
        tag: bool,
    },
}

impl Ruleset {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::List => "server.ruleset.list",
            Self::View { .. } => "server.ruleset.view",
            Self::Check { .. } => "server.ruleset.check",
        }
    }

    pub(super) async fn run(
        self,
        target: &Target,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let repo = target.resolve(&accounts).await?;
        let path = format!("/api/v3/crab/repos/{}/rulesets", repo.full);
        let data = match self {
            Self::Check { name, tag } => {
                let prefix = if tag { "refs/tags/" } else { "refs/heads/" };
                let reference = if name.starts_with("refs/") {
                    if tag && !name.starts_with(prefix) {
                        return Err(Error::Input("Expected a tag reference").into());
                    }
                    name
                } else {
                    format!("{prefix}{name}")
                };
                let path = url(&format!("{path}/check"), &[("reference", &reference)]);
                let data: Value = repo.client.get(&path).await?;
                if data["reference"] != reference || !data["matches"].is_array() {
                    return Err(Error::Invalid("Invalid ruleset evaluation").into());
                }
                data
            }
            action => {
                let data: Value = repo.client.get(&path).await?;
                let items = rules(&data)?;
                if let Self::View { id, inherited } = action {
                    items
                        .into_iter()
                        .find(|r| {
                            r["ruleset"]["id"] == id.to_string() && r["inherited"] == inherited
                        })
                        .ok_or(Error::Input("No visible ruleset with that UUID and scope"))?
                } else {
                    json!({"items":items, "repository_id":data["repository_id"],"version":data["version"]})
                }
            }
        };
        target.options.print(schema, &data, || {
            if let Some(items) = data["items"].as_array() {
                for row in items {
                    let rule = &row["ruleset"];
                    let source = if row["inherited"] == true {
                        "organization"
                    } else {
                        "repository"
                    };
                    println!(
                        "{}  {source}  {}  {}",
                        text(&rule["id"]),
                        text(&rule["enforcement"]),
                        text(&rule["name"])
                    );
                }
            } else if let Some(matches) = data["matches"].as_array() {
                println!(
                    "{}  classic protection: {}",
                    text(&data["reference"]),
                    data["classic_protection"]
                );
                if matches.is_empty() {
                    println!("No active rulesets match");
                }
                for row in matches {
                    println!(
                        "{}  {}  blocks direct updates: {}  can bypass: {}",
                        text(&row["ruleset"]["id"]),
                        text(&row["ruleset"]["name"]),
                        row["blocks_direct_update"],
                        row["can_bypass"]
                    );
                }
            } else {
                println!("{data:#}");
            }
        })
    }
}

fn text(value: &Value) -> String {
    safe(value.as_str().unwrap_or(""))
}

fn rules(data: &Value) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for inherited in [false, true] {
        let source = if inherited { &data["inherited"] } else { data };
        if inherited && source.is_null() {
            continue;
        }
        for rule in source["rulesets"]
            .as_array()
            .ok_or(Error::Invalid("Missing ruleset list"))?
        {
            field(rule, "id")?;
            field(rule, "name")?;
            rows.push(
                json!({"inherited":inherited,"organization":source["organization"],"ruleset":rule}),
            );
        }
    }
    Ok(rows)
}
