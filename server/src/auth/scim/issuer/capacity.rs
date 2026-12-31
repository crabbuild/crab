use super::*;
use std::io::{self, Write};

struct Budget {
    bytes: usize,
    limit: usize,
}

impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .filter(|size| *size <= self.limit)
            .ok_or_else(|| io::Error::other("SCIM snapshot exceeds its encoded budget"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encoded(value: &impl Serialize, limit: usize) -> Result<usize> {
    let mut budget = Budget { bytes: 0, limit };
    serde_json::to_writer(&mut budget, value).map_err(|_| Error::capacity())?;
    Ok(budget.bytes)
}

fn add(total: &mut usize, bytes: usize, limit: usize) -> Result<()> {
    *total = total
        .checked_add(bytes)
        .filter(|size| *size <= limit)
        .ok_or_else(Error::capacity)?;
    Ok(())
}

impl Snapshot {
    pub(super) fn validate(&self, issuer: &str) -> Result<()> {
        if self.format != 2
            || self.issuer != issuer
            || self.users.len() > MAX_RECORDS
            || self.groups.len() > MAX_RECORDS
        {
            return Err(Error::busy());
        }
        for (id, row) in &self.users {
            if id.is_nil()
                || *id != row.resource.id
                || row.resource.version == 0
                || !super::super::profile::valid_subject(&row.resource.external_id)
                || row.actor.is_some_and(|actor| actor.is_nil())
                || row
                    .work
                    .as_ref()
                    .is_some_and(|work| work.version == 0 || work.version > row.resource.version)
                || row.negative.as_ref().is_some_and(|work| {
                    work.active
                        || row
                            .work
                            .as_ref()
                            .is_none_or(|old| work.version <= old.version)
                        || work.version != row.resource.version
                })
            {
                return Err(Error::busy());
            }
            if let Some(deletion) = &row.deletion {
                deletion.validate(&self.issuer, &row.resource)?;
            }
            for work in [&row.work, &row.negative].into_iter().flatten() {
                if work.groups.iter().any(|(id, revision)| {
                    *revision == 0
                        || self
                            .groups
                            .get(id)
                            .is_none_or(|group| *revision > group.revision)
                }) {
                    return Err(Error::busy());
                }
            }
        }
        for (id, row) in &self.groups {
            if id.is_nil()
                || *id != row.resource.id
                || row.resource.revision == 0
                || row.revision > crate::cells::organization::MAX_VERSION
                || row.applied > row.revision
                || row.links.len() > MAX_TARGETS
                || row.resource.members.len() > 1000
                || row
                    .resource
                    .members
                    .iter()
                    .any(|id| !self.users.contains_key(id))
            {
                return Err(Error::busy());
            }
            let mut scopes = BTreeSet::new();
            for link in &row.links {
                if link.organization.is_nil()
                    || link.team.is_nil()
                    || !scopes.insert((link.organization, link.team))
                    || link.current.as_ref().is_some_and(|binding| {
                        binding.group != *id || binding.generation.is_nil() || binding.revision == 0
                    })
                    || link.intent.as_ref().is_some_and(|intent| {
                        intent.request.team != link.team
                            || intent.request.actor != intent.consent.actor
                            || intent.request.request_id != intent.consent.request_id
                            || !intent.request.valid()
                            || !intent.consent.valid()
                            || intent.binding.group != *id
                            || intent.binding.generation.is_nil()
                            || !(1..=crate::cells::organization::MAX_VERSION)
                                .contains(&intent.binding.revision)
                    })
                {
                    return Err(Error::busy());
                }
            }
            if let Some(demand) = &row.demand
                && (demand.from == 0
                    || demand.from > demand.through
                    || demand.through != row.revision
                    || demand.targets.windows(2).any(|pair| pair[0] >= pair[1]))
            {
                return Err(Error::busy());
            }
            if let Some(work) = &row.work
                && (work.from == 0
                    || work.from > work.through
                    || work.through > row.revision
                    || work.people.len() > 1000
                    || work.people.windows(2).any(|pair| pair[0].id >= pair[1].id)
                    || work
                        .targets
                        .windows(2)
                        .any(|pair| pair[0].target >= pair[1].target)
                    || work.targets.iter().any(|target| {
                        target.target.organization.is_nil()
                            || target.target.team.is_nil()
                            || target.target.generation.is_nil()
                            || target.target.generation != target.binding.generation
                            || target.binding.group != *id
                            || target.binding.revision != work.through
                            || !target.origin.valid(target.action)
                            || target.origin.issuer() != self.issuer
                            || target.after == Some(Uuid::nil())
                    })
                    || work.people.iter().any(|person| {
                        person.id.is_nil()
                            || person.version == 0
                            || person.actor == Some(Uuid::nil())
                    }))
            {
                return Err(Error::busy());
            }
        }
        Ok(())
    }

    pub(super) fn reserve(&self) -> Result<()> {
        let mut users = encoded(&self.users, SECTION_BYTES)?;
        let mut groups = encoded(&self.groups, SECTION_BYTES)?;
        for (id, row) in &self.users {
            if !row.resource.deleted || row.work.is_some() || row.negative.is_some() {
                let mut future = row.clone();
                if !row.resource.deleted {
                    if row.resource.version == u64::MAX {
                        return Err(Error::capacity());
                    }
                    future.resource.version = u64::MAX;
                    future.resource.deleted = true;
                    // timestamp() emits UTC Rfc3339: four year digits and at most
                    // nine fractional digits. Reserve its longest successful value.
                    future.resource.updated = "9999-12-31T23:59:59.999999999Z".into();
                    let mut deletion =
                        audit::PendingDeletion::reserved(&self.issuer, &future.resource)?;
                    // Only a size reservation: every actual digest byte may
                    // require three JSON digits.
                    deletion.digest = [u8::MAX; 32];
                    future.deletion = Some(deletion);
                    if !row.resource.profile.active {
                        let work = UserWork {
                            version: u64::MAX,
                            active: false,
                            groups: BTreeMap::new(),
                        };
                        if future.work.is_none() {
                            future.work = Some(work);
                        } else if future.negative.is_none() {
                            future.negative = Some(work);
                        } else {
                            // The existing negative must settle before DELETE.
                            // Retain both old requirement maps; their maximum
                            // widths also cover its later promotion plus DELETE.
                            if let Some(work) = &mut future.work {
                                work.version = u64::MAX - 1;
                                work.active = false;
                            }
                            if let Some(work) = &mut future.negative {
                                work.version = u64::MAX;
                            }
                        }
                    }
                }
                if (!row.resource.profile.active || row.resource.deleted)
                    && (future.work.is_some() || future.negative.is_some())
                {
                    // advance_user may still record an actor and either proof.
                    // Coverage has the largest encoding. Keep the remaining
                    // headroom after DELETE until that admitted work clears.
                    future.actor = Some(Uuid::max());
                    future.fence = Some(ManagedProof::InactiveCoverage {
                        id: row.resource.id,
                        requested_version: u64::MAX - 1,
                        applied_version: u64::MAX,
                        account_revision: u64::MAX,
                    });
                }
                let growth =
                    encoded(&future, SECTION_BYTES)?.saturating_sub(encoded(row, SECTION_BYTES)?);
                add(&mut users, growth, SECTION_BYTES)?;
            }
            if row.resource.profile.active && !row.resource.deleted {
                let identity = crate::cells::directory::IdentityKey {
                    issuer: self.issuer.clone(),
                    subject: row.resource.external_id.clone(),
                };
                let requirements = self
                    .affected_groups(*id, &identity)
                    .into_iter()
                    .map(|id| (id, u64::MAX))
                    .collect();
                let negative = UserWork {
                    version: u64::MAX,
                    active: false,
                    groups: requirements,
                };
                // This slot exists before an active lifecycle can be admitted.
                // Its 256-byte padding covers at most 222 bytes of actor/proof
                // growth; inactive/deleted work retains its concrete remainder.
                add(
                    &mut users,
                    encoded(&negative, SECTION_BYTES)? + 256,
                    SECTION_BYTES,
                )?;
            }
        }
        for row in self.groups.values() {
            let targets = row.targets().len();
            if targets == 0 {
                continue;
            }
            let mut roster = 2;
            for id in &row.resource.members {
                let user = &self.users[id];
                let person = CapturedUser {
                    id: *id,
                    version: u64::MAX,
                    subject: user.resource.external_id.clone(),
                    active: false,
                    actor: Some(Uuid::max()),
                };
                add(
                    &mut roster,
                    encoded(&person, SECTION_BYTES)? + 1,
                    SECTION_BYTES,
                )?;
            }
            // A later Owner may have the longest valid qualified identity. JSON
            // UTF-8 needs at most four bytes per admitted non-control character.
            // Reserve that unlink slot, progress/error growth and a shared roster.
            let per_target = 4 * (4096 + 1024) + 2048 + self.issuer.len();
            add(&mut groups, roster, SECTION_BYTES)?;
            add(
                &mut groups,
                targets
                    .checked_mul(per_target)
                    .ok_or_else(Error::capacity)?,
                SECTION_BYTES,
            )?;
            add(&mut groups, 256, SECTION_BYTES)?;
        }
        let actual = encoded(self, SNAPSHOT_BYTES)?;
        let current_sections =
            encoded(&self.users, SECTION_BYTES)? + encoded(&self.groups, SECTION_BYTES)?;
        let reserve = users + groups - current_sections;
        // Ordinary saves still advance this counter. Reserve only its possible
        // encoded digit growth, never a numeric quota on worker continuation.
        let counter_bytes = if self.users.values().any(|row| !row.resource.deleted) {
            u64::MAX.to_string().len() - self.revision.to_string().len()
        } else {
            0
        };
        if actual
            .checked_add(reserve)
            .and_then(|size| size.checked_add(counter_bytes))
            .is_none_or(|size| size > SNAPSHOT_BYTES)
        {
            return Err(Error::capacity());
        }
        Ok(())
    }
}
