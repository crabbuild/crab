use super::*;

pub(super) const MAX_REVISION: u64 = 9_007_199_254_740_991;

pub(super) fn intent(input: &Certify) -> Result<[u8; 32], Error> {
    Ok(blake3::derive_key(
        "crab lock inventory certification intent v2",
        &serde_json::to_vec(input)?,
    ))
}

pub(super) fn next_revision(revision: u64) -> Result<u64, Error> {
    revision
        .checked_add(1)
        .filter(|value| *value <= MAX_REVISION)
        .ok_or(Error::Invalid("certificate revision exhausted"))
}

fn frames(records: u64) -> u64 {
    records.saturating_sub(1) / PAGE_SIZE as u64 + 1
}

impl LfsLockManager {
    fn validate_certificate(&self, certificate: &Certificate) -> Result<(), Error> {
        let seed = self.seed()?;
        let summary = |digest: &[u8; 32], records: u64| records != 0 || *digest == seed;
        let cursor = |after: &Option<String>, digest: &[u8; 32], records: u64| {
            summary(digest, records)
                && match after {
                    None => records == 0,
                    Some(key) => {
                        let namespace = format!("{}/", Path::from(self.namespace_path()));
                        let Some(name) = key.strip_prefix(&namespace) else {
                            return false;
                        };
                        records > 0
                            && records.is_multiple_of(PAGE_SIZE as u64)
                            && name.len() == 64
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    }
                }
        };
        let valid = match &certificate.phase {
            Phase::Capturing {
                after,
                digest,
                records,
            } => {
                cursor(after, digest, *records)
                    && certificate.revision >= (*records / PAGE_SIZE as u64).max(1)
            }
            Phase::Verifying {
                after,
                digest,
                records,
                captured,
                captured_records,
            } => {
                cursor(after, digest, *records)
                    && summary(captured, *captured_records)
                    && (after.is_none() || *records < *captured_records)
                    && certificate.revision
                        >= frames(*captured_records) + *records / PAGE_SIZE as u64
            }
            Phase::Complete { digest, records } => {
                summary(digest, *records) && certificate.revision >= frames(*records) * 2
            }
        };
        if certificate.format != 2
            || certificate.source != self.preparation_source()?
            || !(1..=MAX_REVISION).contains(&certificate.revision)
            || !valid
        {
            return Err(Error::Changed);
        }
        certificate.operator.validate()?;
        let action = match &certificate.phase {
            Phase::Capturing { after: None, .. } => CertificationAction::Restart,
            _ => CertificationAction::Advance,
        };
        let expected = intent(&Certify {
            source: certificate.source,
            expected_revision: certificate.revision - 1,
            action,
            operator: certificate.operator.clone(),
            writers_drained: true,
        })?;
        if certificate.intent != expected {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub(super) async fn certificate_record(&self) -> Result<Option<(Certificate, ETag)>, Error> {
        match self
            .store
            .get_with_etag_bounded(
                &self.preparation_path("inventory.json"),
                MAX_CERTIFICATE_BYTES,
            )
            .await
        {
            Ok((bytes, etag)) => {
                let certificate: Certificate = serde_json::from_slice(&bytes)?;
                self.validate_certificate(&certificate)?;
                Ok(Some((certificate, etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}
