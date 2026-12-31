use super::management_request;
use crab_server::{Config, Error, Result};
use serde_json::{Value, json};
use std::io::Write;

pub(super) async fn post(config: &Config, path: &str) -> Result<Vec<u8>> {
    Ok(
        management_request(config, reqwest::Method::POST, path, None)
            .await?
            .bytes()
            .await
            .map_err(|source| Error::Healthcheck { source })?
            .to_vec(),
    )
}

pub(super) async fn prepare_accounts(config: &Config) -> Result<()> {
    prepare_source(config, "/internal/accounts/security-audit").await
}

pub(super) async fn prepare_credentials(config: &Config) -> Result<()> {
    prepare_source(config, "/internal/accounts/credentials").await
}

async fn prepare_source(config: &Config, path: &str) -> Result<()> {
    loop {
        let bytes = post(config, path).await?;
        let value: Value = serde_json::from_slice(&bytes)?;
        match value["state"].as_str() {
            Some("ready") => {
                println!("{}", serde_json::to_string(&value)?);
                return Ok(());
            }
            Some("preparing") => (),
            Some("blocked") => {
                println!("{}", serde_json::to_string(&value)?);
                return Err(Error::Config(
                    "Credential preparation requires explicit operator review or revocation; no serving migration is available",
                ));
            }
            _ => {
                return Err(Error::Config(
                    "Authentication source preparation returned an invalid state",
                ));
            }
        }
    }
}

fn csv_cell(value: &str) -> String {
    // Quoting alone does not stop spreadsheet formula evaluation. This includes
    // identities beginning with whitespace before a formula sigil.
    let formula = value.trim_start().starts_with(['=', '+', '-', '@'])
        || value.starts_with(['\t', '\r', '\n']);
    let escaped = value.replace('"', "\"\"");
    format!("\"{}{escaped}\"", if formula { "'" } else { "" })
}

fn csv_entry(entry: &Value) -> Result<String> {
    let event = &entry["event"];
    let delta = &event["delta"];
    // Flow and repository-owned credentials have no account target.
    // Preserve empty identity cells rather than fabricating a subject.
    let (issuer, subject) = if event.get("target") == Some(&Value::Null)
        && matches!(event["source"].as_str(), Some("flow" | "deploy_token"))
    {
        ("", "")
    } else {
        (
            event["target"]["issuer"]
                .as_str()
                .ok_or(Error::Config("Security audit export identity is invalid"))?,
            event["target"]["subject"]
                .as_str()
                .ok_or(Error::Config("Security audit export identity is invalid"))?,
        )
    };
    let cells = [
        entry["sequence"].to_string(),
        entry["recorded_at_ms"].to_string(),
        delta["id"]
            .as_str()
            .ok_or(Error::Config("Security audit export identity is invalid"))?
            .to_owned(),
        event["source"]
            .as_str()
            .ok_or(Error::Config("Security audit export source is invalid"))?
            .to_owned(),
        issuer.to_owned(),
        subject.to_owned(),
        serde_json::to_string(&delta["initiator"])?,
        serde_json::to_string(&delta["change"])?,
        delta["previous_revision"].to_string(),
        delta["revision"].to_string(),
    ];
    let line = cells
        .iter()
        .map(|value| csv_cell(value))
        .collect::<Vec<_>>()
        .join(",");
    Ok(line)
}

pub(super) async fn export(
    config: &Config,
    issuer: Option<String>,
    subject: Option<String>,
    csv: bool,
) -> Result<()> {
    let target = match (issuer, subject) {
        (None, None) => Value::Null,
        (Some(issuer), Some(subject)) => json!({"issuer":issuer,"subject":subject}),
        _ => {
            return Err(Error::Config(
                "Security audit filtering requires both issuer and subject",
            ));
        }
    };
    let filter = json!({"target":target});
    let mut continuation = Value::Null;
    let mut through = None;
    let mut after = 0;
    let mut output = std::io::stdout().lock();
    let mut first = true;
    if csv {
        writeln!(
            output,
            "sequence,recorded_at_ms,event_id,source,issuer,subject,initiator,change,previous_revision,revision"
        )?;
    } else {
        write!(output, "[")?;
    }
    loop {
        let input = json!({"filter":filter,"continuation":continuation});
        let body = management_request(
            config,
            reqwest::Method::POST,
            "/internal/security-audit/export",
            Some(&input),
        )
        .await?
        .bytes()
        .await
        .map_err(|source| Error::Healthcheck { source })?;
        let page: Value = serde_json::from_slice(&body)?;
        let observed = page["through"]
            .as_u64()
            .ok_or(Error::Config("Security audit export bound is invalid"))?;
        if through.is_some_and(|old| old != observed) {
            return Err(Error::Config("Security audit export bound changed"));
        }
        through = Some(observed);
        let entries = page["entries"]
            .as_array()
            .ok_or(Error::Config("Security audit export entries are invalid"))?;
        for entry in entries {
            if csv {
                writeln!(output, "{}", csv_entry(entry)?)?;
            } else {
                if !first {
                    write!(output, ",")?;
                }
                serde_json::to_writer(&mut output, entry)?;
                first = false;
            }
        }
        let next = page.get("next").ok_or(Error::Config(
            "Security audit export continuation is missing",
        ))?;
        if next.is_null() {
            break;
        }
        let position = next["after"]
            .as_u64()
            .ok_or(Error::Config("Security audit export position is invalid"))?;
        if next["filter"] != filter
            || next["through"].as_u64() != through
            || position <= after
            || position > observed
        {
            return Err(Error::Config("Security audit export continuation changed"));
        }
        after = position;
        continuation = next.clone();
    }
    if !csv {
        writeln!(output, "]")?;
    }
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_flow_csv_has_blank_identity_cells_and_preserves_formula_protection() {
        let entry = json!({"sequence":1,"recorded_at_ms":2,"event":{"source":"flow","target":null,"delta":{"id":"opaque-attempt-event","previous_revision":1,"revision":2,"initiator":{"kind":"sign_in"},"change":{"kind":"sign_in_rejected","issuer":"https://issuer.example"}}}});
        let line = csv_entry(&entry).unwrap();
        assert!(line.contains("\"flow\",\"\",\"\","));
        assert!(!line.contains("subject"));
        let mut malformed = entry.clone();
        malformed["event"]["source"] = json!("account");
        assert!(csv_entry(&malformed).is_err());
        let mut attributed = entry;
        attributed["event"]["source"] = json!("account");
        attributed["event"]["target"] = json!({"issuer":"=cmd()","subject":"+1"});
        assert!(
            csv_entry(&attributed)
                .unwrap()
                .contains("\"'=cmd()\",\"'+1\"")
        );
    }

    #[test]
    fn repository_credentials_export_without_a_fabricated_account_target() {
        let entry = json!({"sequence":1,"recorded_at_ms":2,"event":{"source":"deploy_token","target":null,"delta":{"id":"opaque-event","previous_revision":0,"revision":1,"initiator":{"kind":"browser","sign_in_id":"opaque-sign-in"},"change":{"kind":"deploy_token_issued","repository_id":"repository-id","credential_id":"credential-id","expires_at":5000}}}});
        let line = csv_entry(&entry).unwrap();
        assert!(line.contains("\"deploy_token\",\"\",\"\","));
        assert!(line.contains("repository-id"));
        assert!(line.contains("opaque-sign-in"));
    }

    #[test]
    fn csv_identities_cannot_be_spreadsheet_formulas() {
        for value in [
            "=cmd()", "+1", "-1", "@SUM(A1)", "  =cmd()", "\tvalue", "\rvalue", "\nvalue",
        ] {
            assert!(csv_cell(value).starts_with("\"'"), "{value:?}");
        }
        assert_eq!(
            csv_cell("Alice, \"Reviewer\""),
            "\"Alice, \"\"Reviewer\"\"\""
        );
        assert_eq!(csv_cell("😀"), "\"😀\"");
    }
}
