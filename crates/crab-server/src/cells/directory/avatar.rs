use super::*;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum AvatarVariant {
    #[default]
    Beam,
    Marble,
    Pixel,
    Sunset,
    Ring,
    Bauhaus,
    Geometric,
    Abstract,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AvatarConfig {
    pub variant: AvatarVariant,
    pub seed: String,
    pub colors: Vec<String>,
}

impl AvatarConfig {
    pub(crate) fn validate(&self) -> std::result::Result<(), &'static str> {
        if self.seed.is_empty()
            || self.seed.trim() != self.seed
            || self.seed.chars().count() > 100
            || self.seed.chars().any(char::is_control)
        {
            return Err(
                "Avatar name must contain 1–100 characters without surrounding whitespace or controls",
            );
        }
        if self.colors.is_empty() || self.colors.len() > 6 {
            return Err("Avatar palette must contain between 1 and 6 colors");
        }
        if !self.colors.iter().all(|color| is_hex_color(color)) {
            return Err("Avatar colors must be 6-digit hex values such as #92A1C6");
        }
        Ok(())
    }
}

fn is_hex_color(color: &str) -> bool {
    let bytes = color.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn key(actor: Uuid) -> String {
    format!("directory/v1/avatar/{actor}")
}

pub(super) fn load(context: &Transaction<'_>, actor: Uuid) -> Result<Option<AvatarConfig>> {
    context.document(&key(actor))
}

pub(crate) struct GetOwnAvatar;

impl Read for GetOwnAvatar {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 34;
    type Input = IdentityKey;
    type Output = Option<AvatarConfig>;

    fn execute(context: &mut Transaction<'_>, identity: IdentityKey) -> Result<Self::Output> {
        let actor = LookupAccounts::execute(context, vec![identity])?
            .into_iter()
            .next()
            .flatten();
        match actor {
            Some(actor) => load(context, actor),
            None => Ok(None),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetAvatarInput {
    pub identity: IdentityKey,
    pub avatar: Option<AvatarConfig>,
}

pub(crate) struct SetOwnAvatar;

impl Mutation for SetOwnAvatar {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 34;
    type Input = SetAvatarInput;
    type Output = Option<AvatarConfig>;

    fn execute(
        context: &mut Transaction<'_>,
        input: SetAvatarInput,
    ) -> Result<MutationResult<Self::Output>> {
        input.identity.validate()?;
        if let Some(ref avatar) = input.avatar {
            avatar.validate().map_err(Error::Invalid)?;
        }
        let (actor, _) = accounts::ensure(context, &input.identity)?;
        let doc_key = key(actor);
        match input.avatar {
            Some(ref avatar) => context.put_document(&doc_key, avatar)?,
            None => {
                let _ = context.delete_document(&doc_key)?;
            }
        }
        advance(context)?;
        Ok(MutationResult::Success(input.avatar))
    }
}

// Store only fixed-size RGB pixels. No image decoders, metadata, remote
// URLs or variable-sized uploads enter the Directory or general roster.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Photo {
    // Only an explicit null removes a photo. Reject missing properties.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub rgb: Option<String>,
}

impl Photo {
    pub(crate) fn validate(&self) -> std::result::Result<(), &'static str> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        if let Some(rgb) = &self.rgb
            && (rgb.len() != 40 * 40 * 4
                || !matches!(STANDARD.decode(rgb), Ok(bytes) if bytes.len() == 40*40*3))
        {
            return Err("Expected a 40 by 40 RGB profile photo");
        }
        Ok(())
    }
}

fn photo_key(id: Uuid) -> String {
    format!("directory/v1/photo/{id}")
}

pub(crate) struct SetPhoto;

impl Mutation for SetPhoto {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 88;
    type Input = (IdentityKey, Photo);
    type Output = Photo;

    fn execute(
        ctx: &mut Transaction<'_>,
        (identity, photo): Self::Input,
    ) -> Result<MutationResult<Photo>> {
        identity.validate()?;
        photo.validate().map_err(Error::Invalid)?;
        let actor =
            own_profile(ctx, &identity)?.ok_or(Error::Invalid("Create a public profile first"))?;
        let key = photo_key(actor.id);
        if let Some(rgb) = &photo.rgb {
            ctx.put_document(&key, rgb)?;
        } else {
            ctx.delete_document(&key)?;
        }
        advance(ctx)?;
        Ok(MutationResult::Success(photo))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Portrait {
    pub profile: ActorSummary,
    pub rgb: Option<String>,
}

pub(crate) struct Portraits;

impl Read for Portraits {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 88;
    type Input = Vec<IdentityKey>;
    type Output = Vec<Option<Portrait>>;

    fn execute(ctx: &mut Transaction<'_>, keys: Self::Input) -> Result<Self::Output> {
        if keys.len() > 20 {
            return Err(Error::Invalid("Too many profile photos"));
        }
        LookupActors::execute(ctx, keys)?
            .into_iter()
            .map(|p| {
                p.map(|profile| {
                    Ok(Portrait {
                        rgb: ctx.document(&photo_key(profile.id))?,
                        profile,
                    })
                })
                .transpose()
            })
            .collect()
    }
}
