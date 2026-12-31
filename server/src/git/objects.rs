use crab_remote_git::GitPath;
use gix_hash::ObjectId;
use std::collections::{BTreeMap, BTreeSet};

use crate::auth::Identity;

pub(crate) fn commit_bytes(
    tree: ObjectId,
    parents: &[ObjectId],
    actor: &Identity,
    message: &str,
    seconds: u64,
) -> Result<Vec<u8>, crab_remote::objects::Error> {
    let (name, email) = commit_identity(actor);
    let identity = crab_remote::objects::Signature {
        name: &name,
        email: &email,
        seconds: i64::try_from(seconds).map_err(|_| {
            crab_remote::objects::Error::Identity("timestamp exceeds signed Git seconds")
        })?,
        offset_minutes: 0,
    };
    commit_bytes_from_signature(tree, parents, identity, message)
}

pub(crate) fn commit_bytes_from_signature(
    tree: ObjectId,
    parents: &[ObjectId],
    identity: crab_remote::objects::Signature<'_>,
    message: &str,
) -> Result<Vec<u8>, crab_remote::objects::Error> {
    // Both live and frozen HTTP authors use the same trailing-newline policy.
    let mut bytes =
        crab_remote::objects::encode_commit(tree, parents, identity, identity, message.as_bytes())?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(crate) fn commit_identity(actor: &Identity) -> (String, String) {
    let name: String = actor
        .name
        .chars()
        .filter(|character| !matches!(character, '<' | '>' | '\n' | '\r' | '\0'))
        .take(160)
        .collect();
    let name = if name.trim().is_empty() {
        "Crab user"
    } else {
        name.trim()
    };
    let email_key = blake3::hash(format!("{}\0{}", actor.issuer, actor.subject).as_bytes());
    let email = format!("{}@users.crab.invalid", email_key.to_hex());
    (name.to_owned(), email)
}

// Rewrite Git's exact author, encoding, and message while assigning the new
// committer. Existing signatures cover the old object and cannot be carried over.
pub(crate) fn rebased_commit_bytes(
    tree: ObjectId,
    parent: ObjectId,
    original: &[u8],
    actor: &Identity,
    seconds: u64,
) -> Result<Vec<u8>, crab_remote::objects::Error> {
    use gix_object::{CommitRef, WriteTo};
    let original = CommitRef::from_bytes(original, gix_hash::Kind::Sha1)?;
    let template = commit_bytes(tree, &[parent], actor, "", seconds)?;
    let mut rewritten = CommitRef::from_bytes(&template, gix_hash::Kind::Sha1)?;
    rewritten.author = original.author;
    rewritten.encoding = original.encoding;
    rewritten.message = original.message;
    let mut bytes = Vec::new();
    rewritten.write_to(&mut bytes)?;
    Ok(bytes)
}

/// Records the literal rule that filters an uploaded file in its folder.
pub(crate) fn track(
    tracked: &mut BTreeMap<Vec<u8>, Vec<String>>,
    path: &GitPath,
    attributes_line: fn(&[u8]) -> String,
) {
    let bytes = path.as_bytes();
    let (attributes, filename) = match bytes.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => (
            [&bytes[..=slash], b".gitattributes".as_slice()].concat(),
            &bytes[slash + 1..],
        ),
        None => (b".gitattributes".to_vec(), bytes),
    };
    tracked
        .entry(attributes)
        .or_default()
        .push(attributes_line(filename));
}

pub(crate) fn tracked_attributes(current: Vec<u8>, lines: &[String]) -> Vec<u8> {
    // Keep the last occurrence after all wildcards. Scan existing rules only
    // once, even when an entire directory needs LFS tracking.
    let mut rules = BTreeSet::new();
    let additions: Vec<_> = lines
        .iter()
        .rev()
        .map(String::as_bytes)
        .filter(|line| rules.insert(*line))
        .collect();
    let mut result = Vec::with_capacity(current.len());
    for line in current.split_inclusive(|byte| *byte == b'\n') {
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        if !rules.contains(text.strip_suffix(b"\r").unwrap_or(text)) {
            result.extend_from_slice(line);
        }
    }
    for line in additions.into_iter().rev() {
        if !result.is_empty() && !result.ends_with(b"\n") {
            result.push(b'\n');
        }
        result.extend_from_slice(line);
        result.push(b'\n');
    }
    result
}
