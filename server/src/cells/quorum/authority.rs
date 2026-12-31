//! Pin the Cell namespace family before either runtime creates state.
use cellule::{bucket::Bucket, raft::hosting::LogOpenMode};
use uuid::Uuid;

use super::{Error, Manifest, Result, Voter};

const ROOT: &str = "crab-authority";
const ORDINARY: &[u8] = b"bucket-or-fleet";

pub(crate) async fn check_ordinary(bucket: &Bucket) -> Result<()> {
    let pinned = bucket.get(ROOT).await.map_err(Error::sdk)?;
    if let Some((bytes, _)) = pinned {
        if bytes == ORDINARY {
            return Ok(());
        }
        return Err(Error::Invalid("storage root is reserved for quorum"));
    }
    // Bucket and Fleet share the same histories. The first opener claims the
    // prefix atomically against a concurrent quorum-provision command.
    if bucket
        .put_cas(ROOT, ORDINARY, None)
        .await
        .map_err(Error::sdk)?
        .is_none()
        && !bucket
            .get(ROOT)
            .await
            .map_err(Error::sdk)?
            .is_some_and(|(bytes, _)| bytes == ORDINARY)
    {
        return Err(Error::Invalid("conflicting storage root authority"));
    }
    Ok(())
}

impl Manifest {
    pub(in crate::cells) async fn verify_root(
        &self,
        bucket: &Bucket,
        provision: bool,
    ) -> Result<()> {
        let mut pin = format!("quorum/{}", self.cluster);
        for v in &self.voters {
            pin.push_str(&format!("/{}/{}", v.node, v.disk));
        }
        match bucket.get(ROOT).await.map_err(Error::sdk)? {
            Some((actual, _)) if actual == pin.as_bytes() => Ok(()),
            None if provision && !bucket.list_any("").await.map_err(Error::sdk)? => {
                bucket
                    .put_cas(ROOT, pin.into_bytes(), None)
                    .await
                    .map_err(Error::sdk)?
                    .ok_or(Error::Invalid("concurrent storage root initialization"))?;
                Ok(())
            }
            _ => Err(Error::Invalid(
                "quorum requires a fresh root or its original voter roster",
            )),
        }
    }
}

impl Voter {
    // Losing a disk is not an initial boot. In particular a blank replacement
    // must never cast another vote under the lost member's disk lineage.
    pub(super) async fn log_mode(&self, bucket: &Bucket, retained: bool) -> Result<LogOpenMode> {
        let key = format!("crab-voters/{}", self.node);
        let last = bucket.get(&key).await.map_err(Error::sdk)?;
        let (token, mode) = match last {
            Some((bytes, token)) if retained => {
                let previous = Uuid::from_slice(&bytes).map_err(Error::sdk)?;
                if previous == self.process {
                    return Err(Error::Invalid(
                        "quorum restart requires fresh process identities",
                    ));
                }
                (Some(token), LogOpenMode::Resume)
            }
            None if !retained => (None, LogOpenMode::Create),
            _ => return Err(Error::Invalid("quorum disk and voter history disagree")),
        };
        bucket
            .put_cas(&key, self.process.as_bytes().to_vec(), token.as_deref())
            .await
            .map_err(Error::sdk)?
            .ok_or(Error::Invalid("concurrent voter boot"))?;
        Ok(mode)
    }
}
