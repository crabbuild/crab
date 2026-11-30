use super::*;

pub(super) const UNPROFILED_ACCOUNT: Uuid = Uuid::from_u128(1_000_000);

pub(super) fn unprofiled_identity() -> IdentityKey {
    IdentityKey {
        issuer: "https://identity.test".into(),
        subject: "without-profile".into(),
    }
}

pub(in crate::cells::directory) struct SeedVersionTwo;
impl Mutation for SeedVersionTwo {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 65_531;
    type Input = Vec<RetainedProfileInput>;
    type Output = Vec<ActorProfile>;
    fn execute(
        context: &mut Transaction<'_>,
        inputs: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        for table in [
            "profile_submissions",
            "profiles",
            "account_origins",
            "accounts",
            "directory_identity",
            "directory_command_receipts",
        ] {
            context.query(&format!("DROP TABLE {table}"), &[])?;
        }
        // Frozen from v2.0.0-alpha.1: preparation must accept the actual tagged
        // schema, including accounts which never acquired a public profile.
        context.install_schema(include_str!("version_two.sql"))?;
        context.install_schema(include_str!("version_two_accounts.sql"))?;
        let mut profiles = Vec::new();
        for (index, input) in inputs.into_iter().enumerate() {
            let profile = ActorProfile {
                id: Uuid::from_u128(index as u128 + 1),
                handle: input.handle.clone(),
                name: input.name.clone(),
                version: 3,
                created_at_ms: 100,
                updated_at_ms: 200,
                avatar: None,
            };
            let digest = blake3::hash(&serde_json::to_vec(&(
                &input.identity,
                &input.handle,
                &input.name,
            ))?);
            context.query(
                "INSERT INTO accounts(id, issuer, subject, created_at_ms) VALUES (?, ?, ?, 90)",
                &[
                    SqlValue::Blob(profile.id.as_bytes().to_vec()),
                    SqlValue::Text(input.identity.issuer),
                    SqlValue::Text(input.identity.subject),
                ],
            )?;
            context.query("INSERT INTO profiles(id, handle, name, version, created_at_ms, updated_at_ms) VALUES (?, ?, ?, 3, 100, 200)", &[
                SqlValue::Blob(profile.id.as_bytes().to_vec()), SqlValue::Text(profile.handle.clone()), SqlValue::Text(profile.name.clone()),
            ])?;
            context.query(
                "INSERT INTO profile_submissions(request_id, digest, actor_id) VALUES (?, ?, ?)",
                &[
                    SqlValue::Blob(input.submission_id.as_bytes().to_vec()),
                    SqlValue::Blob(digest.as_bytes().to_vec()),
                    SqlValue::Blob(profile.id.as_bytes().to_vec()),
                ],
            )?;
            profiles.push(profile);
        }
        let identity = unprofiled_identity();
        context.query(
            "INSERT INTO accounts(id, issuer, subject, created_at_ms) VALUES (?, ?, ?, 90)",
            &[
                SqlValue::Blob(UNPROFILED_ACCOUNT.as_bytes().to_vec()),
                SqlValue::Text(identity.issuer),
                SqlValue::Text(identity.subject),
            ],
        )?;
        context.query(
            "UPDATE directory_identity SET app_revision = ? WHERE singleton = 1",
            &[SqlValue::Integer(profiles.len() as i64 * 3)],
        )?;
        Ok(MutationResult::Success(profiles))
    }
}
