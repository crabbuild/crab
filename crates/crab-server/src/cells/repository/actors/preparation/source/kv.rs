use super::*;
use crate::cells::repository::actors::{AttributionTarget, identity_authority, marker_authority};

pub(super) fn entries(
    context: &Transaction<'_>,
    kind: SourceKind,
    key: &str,
    raw: &serde_json::Value,
) -> Result<Vec<Entry>> {
    if kind == SourceKind::TeamReviewReceipts {
        if raw.as_bool() != Some(true) {
            return Err(Error::Invalid("Retained team review decision is invalid"));
        }
        let (_, _, digest) = private_location(kind, key)?.ok_or(Error::SchemaUnavailable)?;
        return Ok(vec![Entry {
            address: SourceAddress::PrivateState {
                family: kind,
                key: key.to_owned(),
            },
            evidence: Evidence::Hashed {
                algorithm: HashKind::Reviewer,
                digest,
            },
            authority: reverse(context, key)?,
        }]);
    }
    if kind == SourceKind::RoutingState {
        let path = key
            .strip_prefix("collaboration/v1/team-review-rotation/")
            .ok_or(Error::SchemaUnavailable)?;
        let parts = path.split('/').collect::<Vec<_>>();
        let (team, digest) = match parts.as_slice() {
            [_] => return Ok(Vec::new()),
            [team, digest] => (*team, *digest),
            [team, "last", digest] => (*team, *digest),
            _ => return Err(Error::Invalid("Review routing source location is invalid")),
        };
        let team = Uuid::parse_str(team).map_err(Error::sdk)?;
        if raw.as_u64().is_none() {
            return Err(Error::Invalid("Review routing source value is invalid"));
        }
        let address = ActorAddress::Rotation {
            team,
            reviewer_hash: digest.to_owned(),
        };
        let marker = blake3::Hash::from_hex(digest).map_err(Error::sdk)?;
        return Ok(vec![Entry {
            authority: if optional_authority(context, &address)?.is_some() {
                Some(marker_authority(context, &address, *marker.as_bytes())?)
            } else {
                None
            },
            address: SourceAddress::Actor { address },
            evidence: Evidence::Hashed {
                algorithm: HashKind::Reviewer,
                digest: digest.to_owned(),
            },
        }]);
    }
    if kind == SourceKind::EditHistory {
        let Some((path, _)) = key
            .strip_prefix("collaboration/v1/edit-history/")
            .and_then(|path| path.split_once("/revisions/"))
        else {
            return Ok(Vec::new());
        };
        let target = mapping::target(path)?;
        let revision: collaboration::edit_history::Revision = serde_json::from_value(raw.clone())?;
        let event: collaboration::activity::Event = context
            .document(&format!(
                "collaboration/v1/activity/events/{:016x}",
                revision.number
            ))?
            .ok_or(Error::Invalid("Retained edit activity is missing"))?;
        if event.target != target
            || event.actor != revision.editor
            || event.created_at != revision.edited_at
        {
            return Err(Error::Invalid(
                "Retained edit does not match its original activity",
            ));
        }
        let mut entries = vec![actor_entry(
            context,
            ActorAddress::Activity {
                number: revision.number,
            },
            revision.editor,
        )?];
        if let Some(redaction) = revision.redaction {
            entries.push(actor_entry(
                context,
                ActorAddress::Attribution {
                    target: AttributionTarget::EditRedactor {
                        target,
                        revision: revision.number,
                    },
                },
                redaction.author,
            )?);
        }
        return Ok(entries);
    }
    if kind == SourceKind::DeletedReleaseAssets {
        let release = raw
            .get("release")
            .and_then(serde_json::Value::as_u64)
            .ok_or(Error::Invalid("Deleted asset release is invalid"))?;
        let request: [u8; 16] = serde_json::from_value(
            raw.get("request_id")
                .cloned()
                .ok_or(Error::Invalid("Deleted asset request is missing"))?,
        )?;
        let request = Uuid::from_bytes(request);
        if key != format!("releases/v1/deleted-assets/{release:016x}/{request}") {
            return Err(Error::Invalid(
                "Deleted asset reservation does not match its key",
            ));
        }
        let attribution = serde_json::from_value(
            raw.get("uploader")
                .cloned()
                .ok_or(Error::Invalid("Deleted asset uploader is missing"))?,
        )?;
        return Ok(vec![actor_entry(
            context,
            ActorAddress::ReleaseAsset { release, request },
            attribution,
        )?]);
    }
    if kind == SourceKind::Activity {
        let event: collaboration::activity::Event = serde_json::from_value(raw.clone())?;
        return Ok(vec![actor_entry(
            context,
            ActorAddress::Activity {
                number: event.number,
            },
            event.actor,
        )?]);
    }
    if kind == SourceKind::Attachment {
        if raw.get("record").and_then(serde_json::Value::as_str) != Some("live") {
            return Ok(Vec::new());
        }
        let upload = raw
            .get("upload")
            .ok_or(Error::Invalid("Retained attachment owner is missing"))?;
        let id: Uuid = serde_json::from_value(
            upload
                .get("id")
                .cloned()
                .ok_or(Error::Invalid("Retained attachment ID is missing"))?,
        )?;
        let attribution = serde_json::from_value(
            upload
                .get("owner")
                .cloned()
                .ok_or(Error::Invalid("Retained attachment actor is missing"))?,
        )?;
        return Ok(vec![actor_entry(
            context,
            ActorAddress::Attachment { id },
            attribution,
        )?]);
    }
    if kind == SourceKind::PushAttribution {
        let epoch = raw
            .get("epoch")
            .and_then(serde_json::Value::as_str)
            .ok_or(Error::Invalid("Retained publication epoch is missing"))?;
        let transitions = raw
            .get("transitions")
            .and_then(serde_json::Value::as_array)
            .ok_or(Error::Invalid("Retained publication journal is invalid"))?;
        let mut entries = Vec::new();
        for transition in transitions {
            let Some(value) = transition.get("actor").filter(|v| !v.is_null()) else {
                continue;
            };
            let actor: [u8; 32] = serde_json::from_value(value.clone())?;
            let transaction = transition
                .get("transaction")
                .and_then(serde_json::Value::as_str)
                .ok_or(Error::Invalid(
                    "Retained publication transaction is missing",
                ))?;
            // The hashed reference is an immutable storage address, not an identity.
            let address = ActorAddress::Push {
                reference_key: key.to_owned(),
                epoch: epoch.to_owned(),
                transaction: transaction.to_owned(),
            };
            entries.push(Entry {
                authority: if optional_authority(context, &address)?.is_some() {
                    Some(marker_authority(context, &address, actor)?)
                } else {
                    None
                },
                address: SourceAddress::Actor { address },
                evidence: Evidence::Hashed {
                    algorithm: HashKind::PushActor,
                    digest: blake3::Hash::from_bytes(actor).to_hex().to_string(),
                },
            });
        }
        return Ok(entries);
    }
    if kind == SourceKind::DomainReceipts || kind == SourceKind::QueuePriority {
        let value = raw
            .as_str()
            .or_else(|| raw.get("digest").and_then(serde_json::Value::as_str))
            .map(str::to_owned);
        let Some(digest) = value else {
            return Err(Error::Invalid("Retained domain decision is invalid"));
        };
        return Ok(vec![Entry {
            address: SourceAddress::Receipt {
                family: kind,
                key: key.to_owned(),
            },
            evidence: Evidence::OpaqueReceipt { digest },
            authority: None,
        }]);
    }
    if kind == SourceKind::TransferJobs {
        let owner = raw.get("reservation").unwrap_or(raw);
        let (request, identity) = if key.starts_with("collaboration/v1/issue-transfers/staged/") {
            let id = key
                .strip_prefix("collaboration/v1/issue-transfers/staged/")
                .ok_or(Error::SchemaUnavailable)?;
            (
                Uuid::parse_str(id).map_err(Error::sdk)?,
                serde_json::from_value(
                    owner
                        .get("actor")
                        .cloned()
                        .ok_or(Error::Invalid("Staged transfer actor is missing"))?,
                )?,
            )
        } else {
            (
                serde_json::from_value(
                    owner
                        .get("request")
                        .cloned()
                        .ok_or(Error::Invalid("Transfer request is missing"))?,
                )?,
                serde_json::from_value(
                    owner
                        .get("actor")
                        .cloned()
                        .ok_or(Error::Invalid("Transfer actor is missing"))?,
                )?,
            )
        };
        let identity: crate::cells::directory::IdentityKey = identity;
        let address = ActorAddress::IssueTransfer { request };
        let authority = if optional_authority(context, &address)?.is_some() {
            Some(identity_authority(context, &address, &identity)?)
        } else {
            None
        };
        return Ok(vec![Entry {
            address: SourceAddress::Actor { address },
            evidence: Evidence::Qualified { identity },
            authority,
        }]);
    }
    if kind == SourceKind::CommitPublications {
        return crate::cells::repository::collaboration::links::commits::preparation_actor(
            context,
            key,
            raw.clone(),
        )?
        .map(|(plan, attribution)| {
            actor_entry(
                context,
                ActorAddress::CommitPublication { plan },
                attribution,
            )
            .map(|entry| vec![entry])
        })
        .transpose()
        .map(|entries| entries.unwrap_or_default());
    }
    if kind == SourceKind::DevelopmentBranches {
        let request = raw.get("request").ok_or(Error::Invalid(
            "Development branch source request is missing",
        ))?;
        let id: Uuid = serde_json::from_value(
            request
                .get("id")
                .cloned()
                .ok_or(Error::Invalid("Development branch source id is missing"))?,
        )?;
        let expected = format!("collaboration/v1/development-branch-creation/requests/{id}");
        if key != expected {
            return Err(Error::Invalid(
                "Development branch source does not match its key",
            ));
        }
        let identity: crate::cells::directory::IdentityKey =
            serde_json::from_value(request.get("actor").cloned().ok_or(Error::Invalid(
                "Development branch original actor is missing",
            ))?)?;
        identity.validate()?;
        let address = ActorAddress::DevelopmentBranch { request: id };
        let authority = if optional_authority(context, &address)?.is_some() {
            Some(identity_authority(context, &address, &identity)?)
        } else {
            None
        };
        return Ok(vec![Entry {
            address: SourceAddress::Actor { address },
            evidence: Evidence::Qualified { identity },
            authority,
        }]);
    }
    if kind == SourceKind::QueueCandidateState {
        let (account, attribution) =
            crate::cells::repository::pulls::auto_merge::candidate::preparation_record(
                context, key, raw,
            )?;
        let authority = ActorAuthority::Account { account };
        authority.validate().map_err(Error::Invalid)?;
        crate::cells::repository::validate_author(&attribution)?;
        return Ok(vec![Entry {
            address: SourceAddress::PrivateState {
                family: SourceKind::WorkerRecipes,
                key: key.to_owned(),
            },
            evidence: Evidence::Recorded { attribution },
            authority: Some(authority),
        }]);
    }
    if kind == SourceKind::WorkerRecipes {
        use crate::cells::repository::worker_accounts::{self, Authority, Kind};
        let worker_kind = if key.starts_with("collaboration/v1/auto-merge/active/") {
            Kind::ActiveMerge
        } else if key.starts_with("collaboration/v1/auto-merge/stopped/") {
            Kind::StoppedMerge
        } else if key.starts_with("pulls/branch-cleanup/v1/prepared/") {
            Kind::PreparedCleanup
        } else {
            Kind::PendingCleanup
        };
        let inspected = worker_accounts::inspect(worker_kind, key, raw)?;
        let owner = raw.get("job").or_else(|| raw.get("plan")).unwrap_or(raw);
        let attribution: RepositoryAuthor = serde_json::from_value(
            owner
                .get("actor")
                .cloned()
                .ok_or(Error::Invalid("Retained worker attribution is missing"))?,
        )?;
        let authority = match inspected.authority {
            Authority::Account { account } => Some(ActorAuthority::Account { account }),
            Authority::Local => Some(ActorAuthority::Local),
            Authority::Unbound { .. } => None,
        };
        let mut entries = vec![Entry {
            address: SourceAddress::PrivateState {
                family: kind,
                key: key.to_owned(),
            },
            evidence: Evidence::Recorded { attribution },
            authority,
        }];
        if let Some(attempt) =
            crate::cells::repository::pulls::auto_merge::candidate::preparation_attempt(
                context,
                worker_kind,
                key,
                raw,
            )?
        {
            if !attempt.canonical {
                // Retained attempts cannot acquire a fresh publication plan during cutover.
                entries.push(Entry {
                    address: SourceAddress::Receipt {
                        family: kind,
                        key: key.to_owned(),
                    },
                    evidence: Evidence::OpaqueReceipt {
                        digest: attempt.source_digest,
                    },
                    authority: None,
                });
            }
        }
        return Ok(entries);
    }
    if kind == SourceKind::PrivatePullState
        || kind == SourceKind::Reactions
        || kind == SourceKind::RecentPushes
    {
        if kind == SourceKind::RecentPushes {
            crate::cells::repository::recent_pushes::validate_retained(raw)?;
        }
        let receipt = if kind == SourceKind::PrivatePullState
            && (key.contains("/base/requests/")
                || key.contains("/head/")
                || key.contains("/pending-reviews/") && key.contains("/submissions/"))
        {
            let digest = if key.contains("/head/") {
                if raw.as_bool() != Some(true) {
                    return Err(Error::Invalid("Retained head decision is invalid"));
                }
                key.rsplit('/').next().ok_or(Error::SchemaUnavailable)?
            } else {
                raw.as_str()
                    .or_else(|| raw.get("digest").and_then(serde_json::Value::as_str))
                    .ok_or(Error::Invalid("Retained pull decision is invalid"))?
            };
            blake3::Hash::from_hex(digest).map_err(Error::sdk)?;
            Some(Entry {
                address: SourceAddress::Receipt {
                    family: kind,
                    key: key.to_owned(),
                },
                evidence: Evidence::OpaqueReceipt {
                    digest: digest.to_owned(),
                },
                authority: None,
            })
        } else {
            None
        };
        let Some((location, algorithm, digest)) = private_location(kind, key)? else {
            return Ok(receipt.into_iter().collect());
        };
        let evidence = if algorithm == HashKind::Reviewer {
            Evidence::Recorded {
                attribution: serde_json::from_value(
                    raw.get("reviewer")
                        .cloned()
                        .ok_or(Error::Invalid("Retained reviewer is missing"))?,
                )?,
            }
        } else {
            Evidence::Hashed { algorithm, digest }
        };
        let authority = reverse(context, &location)?;
        let requester = if algorithm == HashKind::Reviewer {
            let path = location
                .strip_prefix("collaboration/v1/pulls/")
                .ok_or(Error::SchemaUnavailable)?;
            let (pull, tail) = path
                .split_once("/review-requests/")
                .ok_or(Error::SchemaUnavailable)?;
            let pull = u64::from_str_radix(pull, 16).map_err(Error::sdk)?;
            Some(actor_entry(
                context,
                ActorAddress::Attribution {
                    target: AttributionTarget::ReviewRequester {
                        pull,
                        recipient_key: tail.to_owned(),
                    },
                },
                serde_json::from_value(
                    raw.get("requested_by")
                        .cloned()
                        .ok_or(Error::Invalid("Retained review requester is missing"))?,
                )?,
            )?)
        } else {
            None
        };
        let mut entries = vec![Entry {
            address: SourceAddress::PrivateState {
                family: kind,
                key: location,
            },
            evidence,
            authority,
        }];
        if let Some(requester) = requester {
            entries.push(requester);
        }
        if let Some(receipt) = receipt {
            entries.push(receipt);
        }
        return Ok(entries);
    }
    Err(Error::Invalid("Retained actor family is invalid"))
}
