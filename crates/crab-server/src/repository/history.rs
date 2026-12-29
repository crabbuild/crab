//! Older tips from first pushes, for the time before a checkpoint has them.

use crab_remote::prepare::BranchHistory;
use crab_remote_git::RepositoryIdentity;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

/// Objects that all repositories together list here at most. Each takes 20 bytes.
const MAX_OBJECTS: usize = 2 * 1024 * 1024;

struct Waiting {
    repository: RepositoryIdentity,
    history: Arc<BranchHistory>,
    is_recorded: bool,
}

/// What [`Prepared::take_history`] returned for each repository, latest first.
///
/// Only memory holds it. After a restart, or without room here, a branch from an older
/// commit takes longer to push, as it does without a [`BranchHistory`].
///
/// [`Prepared::take_history`]: crab_remote::prepare::Prepared::take_history
#[derive(Default)]
pub(crate) struct Histories(Mutex<VecDeque<Waiting>>);

/// The history of a push that the origin has, for its next checkpoint.
pub(crate) struct Recordable {
    all: Arc<Histories>,
    history: Arc<BranchHistory>,
}

impl Recordable {
    pub(super) fn history(&self) -> &BranchHistory {
        &self.history
    }

    /// Note that a checkpoint has it. Views from before still need it from memory.
    pub(super) fn recorded(&self) {
        self.all.change(|waiting| {
            for waiting in waiting {
                waiting.is_recorded |= Arc::ptr_eq(&waiting.history, &self.history);
            }
        });
    }
}

impl Histories {
    /// Keep the history of a first push that has committed.
    pub(crate) fn keep(&self, repository: &RepositoryIdentity, history: BranchHistory) {
        self.change(|waiting| {
            waiting.retain(|other| other.repository != *repository);
            waiting.push_front(Waiting {
                repository: repository.clone(),
                history: Arc::new(history),
                is_recorded: false,
            });
            let mut objects = 0;
            let fitting = waiting.iter().take_while(|waiting| {
                objects += waiting.history.objects();
                objects <= MAX_OBJECTS
            });
            let fitting = fitting.count();
            waiting.truncate(fitting);
        });
    }

    pub(crate) fn of(&self, repository: &RepositoryIdentity) -> Option<Arc<BranchHistory>> {
        self.change(|waiting| {
            let mut waiting = waiting.iter();
            let found = waiting.find(|waiting| waiting.repository == *repository);
            found.map(|found| Arc::clone(&found.history))
        })
    }

    /// What a pass can record if it captures the refs once the origin has every push
    /// that was accepted before this call.
    pub(super) fn recordable(
        self: &Arc<Self>,
        repository: &RepositoryIdentity,
    ) -> Option<Recordable> {
        let history = self.of(repository)?;
        let all = Arc::clone(self);
        Some(Recordable { all, history })
    }

    /// Drop what a checkpoint has, once every new push of `repository` can read it there.
    pub(super) fn drop_recorded(&self, repository: &RepositoryIdentity) {
        self.change(|waiting| {
            waiting.retain(|waiting| !waiting.is_recorded || waiting.repository != *repository);
        });
    }

    fn change<T>(&self, change: impl FnOnce(&mut VecDeque<Waiting>) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
