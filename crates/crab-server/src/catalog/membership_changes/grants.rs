use super::*;

pub(super) struct SelectedGrants {
    pub actor: Uuid,
    pub removed_version: u64,
    pub grants: DepartureGrants,
}

pub(super) struct GrantImpact {
    pub change: OutsideGrantChange,
    pub retired_forks: Vec<Uuid>,
}

impl CatalogDocument {
    // Human removal and final managed departure use the same archive/retirement
    // owner. Source-only changes must never reach this effect set.
    pub(super) fn prepare_departure_grants(
        &mut self,
        organization: Uuid,
        selected: &[SelectedGrants],
        mode: DepartureMode,
        initiator: &MembershipInitiator,
        current: u64,
    ) -> Result<GrantImpact, CatalogError> {
        let mut change = OutsideGrantChange {
            collaborators: selected.len(),
            repositories: 0,
            grants: 0,
        };
        if selected.is_empty() {
            return Ok(GrantImpact {
                change,
                retired_forks: Vec::new(),
            });
        }
        let mut archives = BTreeMap::new();
        let mut retired_forks = Vec::new();
        let conversion = mode == DepartureMode::Convert;
        let prune_after = current.saturating_add(ARCHIVE_SECONDS);
        for repo in self
            .repositories
            .iter_mut()
            .chain(
                self.deleted_repositories
                    .iter_mut()
                    .filter(|_| !conversion)
                    .map(|entry| &mut entry.repository),
            )
            .filter(|repo| {
                repo.holds_organization_grants(organization)
                    || (repo.organization_id() == Some(organization) && repo.fork_creator.is_some())
            })
        {
            let mut changed = 0;
            for member in selected {
                let requested = member;
                let member = &member.grants;
                let Some(identity) = &member.identity else {
                    continue;
                };
                if repo.fork_creator.as_ref() == Some(identity) {
                    repo.fork_creator = None;
                    changed += 1;
                    continue;
                }
                let subject = &identity.subject;
                let direct = repo
                    .members
                    .iter()
                    .position(|entry| &entry.subject == subject);
                if !conversion {
                    if let Some(index) = direct {
                        let archived = archives.entry(requested.actor).or_insert_with(|| {
                            FormerGrants::new(requested.removed_version, prune_after)
                        });
                        archived.grants.insert(
                            repo.id,
                            ArchivedGrant {
                                ownership_epoch: repo.ownership_epoch,
                                member: repo.members.remove(index),
                            },
                        );
                        changed += 1;
                    }
                    continue;
                }
                let Some(access) = repo
                    .organization
                    .iter()
                    .flat_map(|org| &org.teams)
                    .filter(|grant| member.teams.contains(&grant.team))
                    .map(|grant| grant.access)
                    .max()
                else {
                    continue;
                };
                if let Some(index) = direct {
                    let old = &mut repo.members[index];
                    if old.access < access {
                        old.access = access;
                        changed += 1;
                    }
                } else {
                    insert_member(
                        repo,
                        RepositoryMember {
                            subject: subject.clone(),
                            name: member.name.clone(),
                            access,
                        },
                        requested.actor,
                    )?;
                    changed += 1;
                }
            }
            change.grants += changed;
            change.repositories += usize::from(changed > 0);
        }

        if !conversion {
            for member in selected {
                let requested = member;
                let member = &member.grants;
                if let Some(identity) = &member.identity {
                    let forks = self.retire_personal_forks(
                        organization,
                        identity,
                        initiator,
                        current.saturating_mul(1_000),
                    )?;
                    retired_forks.extend(forks.keys().copied());
                    if !forks.is_empty() {
                        archives
                            .entry(requested.actor)
                            .or_insert_with(|| {
                                FormerGrants::new(requested.removed_version, prune_after)
                            })
                            .forks = forks;
                    }
                }
            }
        }
        self.former_repository_grants
            .retain(|archived_organization, people| {
                if self
                    .pending_membership_changes
                    .contains_key(archived_organization)
                {
                    return true;
                }
                people.retain(|actor, archived| {
                    archived.prune_after > current
                        && (*archived_organization != organization
                            || !selected.iter().any(|member| member.actor == *actor))
                });
                !people.is_empty()
            });
        if !archives.is_empty() {
            self.former_repository_grants
                .entry(organization)
                .or_default()
                .extend(archives);
        }
        retired_forks.sort_unstable();
        Ok(GrantImpact {
            change,
            retired_forks,
        })
    }
}
