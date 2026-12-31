//! Canonical Crab Server repository targets for hosted CLI commands.
use std::collections::BTreeSet;

/// Canonicalizes a bare HTTPS authority without accepting credentials or paths.
pub fn authority(value: &str) -> Result<String, &'static str> {
    let invalid = "expected an HTTPS hostname or hostname:port";
    if value.is_empty()
        || value.ends_with(':')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err(invalid);
    }
    let url = url::Url::parse(&format!("https://{value}")).map_err(|_| invalid)?;
    if url.port() == Some(0) || url.host_str().is_none() {
        return Err(invalid);
    }
    Ok(url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
}

/// Checks one owner or repository name without decoding path separators.
pub fn component(value: &str) -> bool {
    (1..=100).contains(&value.len())
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Parses an explicit repository argument and rejects a conflicting host.
pub fn target(
    value: &str,
    hostname: Option<&str>,
) -> Result<(Option<String>, String), &'static str> {
    let invalid = "Expected [HOST/]OWNER/NAME";
    let mut parts = value.rsplit('/');
    let name = parts
        .next()
        .filter(|s| component(s))
        .ok_or("Invalid repository name")?;
    let owner = parts.next().filter(|s| component(s)).ok_or(invalid)?;
    let host = parts.next().map(authority).transpose()?;
    if parts.next().is_some() || host.as_deref().zip(hostname).is_some_and(|(a, b)| a != b) {
        return Err("Invalid target or conflicting hostnames");
    }
    Ok((
        host.or_else(|| hostname.map(str::to_owned)),
        format!("{owner}/{name}"),
    ))
}

/// Recognizes the supported signed-in HTTPS remote layouts.
pub fn remote(value: &str) -> Option<(String, String)> {
    let (host, path) = value.strip_prefix("https://")?.split_once('/')?;
    let host = authority(host).ok()?;
    let path = path.strip_prefix("git/").unwrap_or(path);
    let path = path.strip_suffix(".git")?;
    let (owner, name) = path.split_once('/')?;
    (component(owner) && component(name)).then(|| (host, path.to_owned()))
}

/// Selects one distinct repository among the remotes with a matching login.
pub fn infer(
    remotes: &[String],
    hostname: Option<&str>,
    signed_in: impl Fn(&str) -> bool,
) -> Result<(String, String), &'static str> {
    let mut choices = BTreeSet::new();
    for url in remotes {
        if let Some((host, name)) = remote(url)
            && signed_in(&host)
            && hostname.is_none_or(|h| h == host)
        {
            choices.insert((host, name));
        }
    }
    if choices.len() > 1 {
        return Err("Multiple Crab Server remotes. Specify HOST/OWNER/NAME.");
    }
    choices
        .pop_first()
        .ok_or("No signed-in HTTPS remote. Specify OWNER/NAME.")
}

#[cfg(test)]
mod tests;
