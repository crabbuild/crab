use crate::cells::{
    Result,
    application::{Mutation, MutationResult, Read, Transaction},
    directory::issue_views::{Collection, Outcome, Update},
    repository::{CLASS, advance_revision, settings},
};

// Repository views belong to this cell. Account views remain in Directory
// and are never copied into the shared collection during a save.
const KEY: &str = "issues/v1/shared-views";

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 493;
    type Input = ();
    type Output = Collection;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Collection> {
        Ok(context.document(KEY)?.unwrap_or_default())
    }
}

pub(crate) struct Replace;

impl Mutation for Replace {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 493;
    type Input = Update;
    type Output = Option<Outcome>;

    fn execute(
        context: &mut Transaction<'_>,
        update: Update,
    ) -> Result<MutationResult<Self::Output>> {
        if settings::archived(context)? {
            return Ok(MutationResult::Rejected(None));
        }
        let current = List::execute(context, ())?;
        let version = current.version;
        let Outcome::Saved(saved) = update.apply(current)? else {
            return Ok(MutationResult::Rejected(Some(Outcome::Conflict)));
        };
        if saved.version != version {
            context.put_document(KEY, &saved)?;
            advance_revision(context)?;
        }
        Ok(MutationResult::Success(Some(Outcome::Saved(saved))))
    }
}
