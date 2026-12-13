//! Co-located visibility proofs keep compacted control reads away from Git payloads.
use super::*;

pub(super) fn build<C: CapsuleSource>(
    body: &mut Vec<u8>,
    body_offset: u64,
    level: u8,
    capsules: &[C],
    locations: &[RunCapsuleLocation],
) -> Result<Option<RunSectionLocation>> {
    if capsules.len() != locations.len() {
        return Err(contract_error("visibility pool capsule count differs"));
    }
    if level == 0 || locations.iter().all(|capsule| capsule.visibility.is_none()) {
        return Ok(None);
    }
    let offset = body.len();
    for (capsule, location) in capsules.iter().zip(locations) {
        let Some(range) = &location.visibility else {
            continue;
        };
        let bytes = section_bytes_for_kind(capsule, CapsuleSectionKind::VisibilityDelta)?
            .filter(|bytes| bytes.len() as u64 == range.length)
            .ok_or_else(|| contract_error("visibility pool source is outside its capsules"))?;
        body.extend_from_slice(&bytes);
    }
    Ok(Some(RunSectionLocation {
        offset: checked_run_body_offset(body_offset, offset)?,
        length: (body.len() - offset) as u64,
        hash: blake3::hash(&body[offset..]).to_hex().to_string(),
    }))
}

pub(super) fn validate(footer: &CapsuleRunFooter, offset: u64, control_offset: u64) -> Result<u64> {
    let required = footer.level > 0
        && footer
            .capsules
            .iter()
            .any(|capsule| capsule.visibility.is_some());
    if required != footer.visibility_pool.is_some() {
        return Err(corrupt(
            "visibility pool differs from its level and capsule sections",
        ));
    }
    let Some(pool) = &footer.visibility_pool else {
        return Ok(offset);
    };
    let end = footer
        .catalog
        .as_ref()
        .or(footer.admission.as_ref())
        .map_or(control_offset, |range| range.offset);
    validate_body_range(pool, offset, end)?;
    let length = footer
        .capsules
        .iter()
        .filter_map(|capsule| capsule.visibility.as_ref())
        .try_fold(0u64, |length, section| length.checked_add(section.length))
        .ok_or_else(|| corrupt("visibility pool length overflows"))?;
    if pool.length != length {
        return Err(corrupt(
            "visibility pool does not cover its capsule sections",
        ));
    }
    Ok(end)
}

pub(super) fn verify(bytes: &[u8], footer: &CapsuleRunFooter) -> Result<()> {
    let Some(pool) = &footer.visibility_pool else {
        return Ok(());
    };
    let body = bytes
        .get(pool.offset as usize..(pool.offset + pool.length) as usize)
        .ok_or_else(|| corrupt("visibility pool is outside its run"))?;
    if blake3::hash(body).to_hex().as_str() != pool.hash {
        return Err(corrupt("visibility pool hash differs"));
    }
    let mut offset = 0;
    for range in footer
        .capsules
        .iter()
        .filter_map(|capsule| capsule.visibility.as_ref())
    {
        let end = offset + range.length as usize;
        let section = body
            .get(offset..end)
            .ok_or_else(|| corrupt("pooled visibility section is truncated"))?;
        if blake3::hash(section).to_hex().as_str() != range.hash {
            return Err(corrupt(
                "pooled visibility differs from its original capsule",
            ));
        }
        offset = end;
    }
    Ok(())
}

#[cfg(test)]
#[path = "visibility_pool_tests.rs"]
mod tests;
