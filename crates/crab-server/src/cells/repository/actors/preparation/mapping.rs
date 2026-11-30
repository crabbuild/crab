use super::super::{PrivateFamily, PrivateScope};
use super::*;
use crate::cells::{
    directory::IdentityKey,
    repository::{
        RepositoryActor,
        collaboration::{Target, reactions},
    },
};

fn hash_text(hash: &mut blake3::Hasher, value: &str) {
    hash.update(&(value.len() as u64).to_be_bytes());
    hash.update(value.as_bytes());
}
fn original_hash(kind: HashKind, identity: &IdentityKey) -> Result<String> {
    let mut hash = match kind {
        HashKind::RecentPush => {
            return Ok(blake3::hash(&serde_json::to_vec(identity)?)
                .to_hex()
                .to_string());
        }
        HashKind::PendingReview => blake3::Hasher::new_derive_key("crab pending review account v1"),
        HashKind::Viewed => blake3::Hasher::new_derive_key("crab pull viewed files account v1"),
        HashKind::PushActor => blake3::Hasher::new_derive_key("crab repository push actor v1"),
        HashKind::Reviewer => {
            let mut hash = blake3::Hasher::new();
            hash.update(b"crab.pull-reviewer.v1\0");
            hash
        }
        HashKind::Reaction => {
            return Ok(
                blake3::hash(&serde_json::to_vec(&(&identity.issuer, &identity.subject))?)
                    .to_hex()
                    .to_string(),
            );
        }
    };
    hash_text(&mut hash, &identity.issuer);
    hash_text(&mut hash, &identity.subject);
    Ok(hash.finalize().to_hex().to_string())
}
fn qualified(identity: &IdentityKey, authority: ActorAuthority) -> Result<()> {
    identity.validate()?;
    authority.validate().map_err(Error::Invalid)?;
    let valid = match authority {
        ActorAuthority::Account { .. } => !identity.issuer.starts_with("urn:crab:"),
        ActorAuthority::Local => {
            identity.issuer == "urn:crab:local" && identity.subject == "operator"
        }
        ActorAuthority::Automation { identity: id, .. } => {
            identity.issuer == "urn:crab:automation"
                && identity.subject == format!("automation:{id}")
        }
        ActorAuthority::Integration { integration, .. } => {
            identity.issuer == "urn:crab:integration:github-actions"
                && identity.subject == integration.to_string()
        }
    };
    if !valid {
        return Err(Error::Invalid(
            "Retained actor kind does not match its original provenance",
        ));
    }
    Ok(())
}
fn number(value: &str) -> Result<u64> {
    if value.len() != 16 {
        return Err(Error::Invalid("Retained actor scope number is invalid"));
    }
    let value = u64::from_str_radix(value, 16)
        .map_err(|_| Error::Invalid("Retained actor scope number is invalid"))?;
    crate::cells::repository::validate_number(value)?;
    Ok(value)
}
pub(super) fn target(value: &str) -> Result<Target> {
    let parts = value.split('/').collect::<Vec<_>>();
    Ok(match parts.as_slice() {
        ["issue", n] => Target::Issue { number: number(n)? },
        ["pull", n] => Target::Pull { number: number(n)? },
        ["issue", issue, "comment", n] => Target::IssueComment {
            issue: number(issue)?,
            number: number(n)?,
        },
        ["pull", pull, "comment", n] => Target::PullComment {
            pull: number(pull)?,
            number: number(n)?,
        },
        ["pull", pull, "review", n] => Target::PullReview {
            pull: number(pull)?,
            number: number(n)?,
        },
        ["pull", pull, "thread", n] => Target::PullThread {
            pull: number(pull)?,
            number: number(n)?,
        },
        ["pull", pull, "thread", thread, "reply", n] => Target::PullReply {
            pull: number(pull)?,
            thread: number(thread)?,
            number: number(n)?,
        },
        _ => return Err(Error::Invalid("Retained private actor target is invalid")),
    })
}
fn private_address(
    kind: SourceKind,
    key: &str,
    owner: ActorAuthority,
) -> Result<(ActorAddress, HashKind, String)> {
    let Some((location, algorithm, digest)) = source::private_location(kind, key)? else {
        return Err(Error::Invalid("Retained private actor location is invalid"));
    };
    let (family, scope) = if kind == SourceKind::RecentPushes {
        if !matches!(
            owner,
            ActorAuthority::Account { .. } | ActorAuthority::Local
        ) {
            return Err(Error::Invalid(
                "Recent push owner must be an account or local operator",
            ));
        }
        (PrivateFamily::RecentPush, PrivateScope::Repository)
    } else if kind == SourceKind::TeamReviewReceipts {
        let path = location
            .strip_prefix("collaboration/v1/team-review-submissions/")
            .ok_or(Error::SchemaUnavailable)?;
        let parts = path.split('/').collect::<Vec<_>>();
        let [pull, team, version, _] = parts.as_slice() else {
            return Err(Error::Invalid("Team receipt source scope is invalid"));
        };
        (
            PrivateFamily::TeamReviewReceipt,
            PrivateScope::TeamReviewReceipt {
                pull: number(pull)?,
                team: Uuid::parse_str(team).map_err(Error::sdk)?,
                version: number(version)?,
            },
        )
    } else if kind == SourceKind::Reactions {
        let path = location
            .strip_prefix("collaboration/v1/reactions/")
            .ok_or(Error::Invalid("Retained reaction location is invalid"))?;
        let (target_path, tail) = path
            .split_once("/actors/")
            .ok_or(Error::Invalid("Retained reaction location is invalid"))?;
        let (_, reaction) = tail
            .split_once('/')
            .ok_or(Error::Invalid("Retained reaction kind is missing"))?;
        let reaction: reactions::Kind =
            serde_json::from_value(serde_json::Value::String(reaction.to_owned()))?;
        (
            PrivateFamily::Reaction,
            PrivateScope::Reaction {
                target: target(target_path)?,
                reaction,
            },
        )
    } else {
        let path = location
            .strip_prefix("collaboration/v1/pulls/")
            .ok_or(Error::Invalid("Retained private pull location is invalid"))?;
        let (pull, tail) = path
            .split_once('/')
            .ok_or(Error::Invalid("Retained private pull location is invalid"))?;
        let family = match tail.split('/').next() {
            Some("pending-reviews") => PrivateFamily::PendingReview,
            Some("viewed") => PrivateFamily::Viewed,
            Some("review-requests") => PrivateFamily::ReviewRequest,
            _ => return Err(Error::Invalid("Retained private actor family is invalid")),
        };
        (
            family,
            PrivateScope::Pull {
                pull: number(pull)?,
            },
        )
    };
    let address = ActorAddress::PrivateOwner {
        family,
        scope,
        owner,
    };
    super::super::locations::checked(&address, &location)?;
    Ok((address, algorithm, digest))
}

pub(super) fn apply(
    context: &Transaction<'_>,
    entry: &Entry,
    identity: &IdentityKey,
    authority: ActorAuthority,
) -> Result<()> {
    qualified(identity, authority)?;
    if let ActorAuthority::Integration {
        repository,
        integration,
    } = authority
    {
        if super::super::repository(context)? != repository {
            return Err(Error::Invalid(
                "Retained integration belongs to another repository",
            ));
        }
        let connections = context
            .document::<Vec<crate::cells::repository::integrations::Connection>>(
                "ci/v1/connections",
            )?
            .ok_or(Error::Invalid("Retained integration metadata is missing"))?;
        if !connections
            .iter()
            .any(|connection| connection.id == integration)
        {
            return Err(Error::Invalid(
                "Retained integration metadata does not prove this actor",
            ));
        }
    }

    match &entry.evidence {
        Evidence::Qualified { identity: recorded } => {
            if recorded != identity {
                return Err(Error::Invalid(
                    "Retained job witness does not match its recorded qualified actor",
                ));
            }
        }
        Evidence::Recorded { attribution } => {
            if attribution.issuer != identity.issuer || attribution.subject != identity.subject {
                return Err(Error::Invalid(
                    "Actor mapping does not match recorded provenance",
                ));
            }
        }
        Evidence::Hashed { algorithm, digest } => {
            if original_hash(*algorithm, identity)? != *digest {
                return Err(Error::Invalid(
                    "Actor witness is not the exact original hash preimage",
                ));
            }
        }
        Evidence::OpaqueReceipt { .. } => {
            return Err(Error::Invalid(
                "An opaque decision cannot adopt an account owner",
            ));
        }
    }
    match &entry.address {
        SourceAddress::Actor { address } => match &entry.evidence {
            Evidence::Qualified { identity } => {
                super::super::bind_identity(context, address, authority, identity)
            }
            Evidence::Recorded { attribution } => {
                let actor = RepositoryActor {
                    authority,
                    attribution: attribution.clone(),
                };
                super::super::bind(context, address, &actor)?;
                if let ActorAddress::CheckRun { number } = address {
                    crate::cells::repository::checks::scans::prepare_owner(
                        context, *number, &actor,
                    )?;
                }
                Ok(())
            }
            Evidence::Hashed {
                algorithm: HashKind::PushActor | HashKind::Reviewer | HashKind::Reaction,
                digest,
            } => {
                let digest = blake3::Hash::from_hex(digest).map_err(Error::sdk)?;
                super::super::bind_source(context, address, authority, *digest.as_bytes())
            }
            _ => Err(Error::Invalid(
                "Actor witness does not match its native address",
            )),
        },
        SourceAddress::PrivateState {
            family: SourceKind::WorkerRecipes,
            ..
        } => Err(Error::Invalid(
            "Prepare retained worker accounts before repository actors",
        )),
        SourceAddress::PrivateState { family, key } => {
            let (address, algorithm, digest) = private_address(*family, key, authority)?;
            if original_hash(algorithm, identity)? != digest {
                return Err(Error::Invalid(
                    "Actor witness does not own the retained private locator",
                ));
            }
            if matches!(
                address,
                ActorAddress::PrivateOwner {
                    family: PrivateFamily::PendingReview,
                    ..
                }
            ) {
                let draft = context
                    .document::<serde_json::Value>(key)?
                    .ok_or(Error::Invalid(
                        "Retained pending review container is missing",
                    ))?;
                let comments = draft
                    .get("comments")
                    .and_then(serde_json::Value::as_array)
                    .ok_or(Error::Invalid(
                        "Retained pending review comments are invalid",
                    ))?;
                for comment in comments {
                    let attribution: crate::cells::repository::RepositoryAuthor =
                        serde_json::from_value(comment.get("author").cloned().ok_or(
                            Error::Invalid("Retained pending comment attribution is missing"),
                        )?)?;
                    crate::cells::repository::validate_author(&attribution)?;
                    if attribution.issuer != identity.issuer
                        || attribution.subject != identity.subject
                    {
                        return Err(Error::Invalid(
                            "Retained pending comment is outside its reviewed owner container",
                        ));
                    }
                }
            }
            super::super::bind_location(context, &address, key)
        }
        SourceAddress::Receipt { .. } => Err(Error::Invalid(
            "An opaque receipt requires an unchanged reservation",
        )),
    }
}
