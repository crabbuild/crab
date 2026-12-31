//! The histories of long branches, for later branches and tags at their commits.

use crab_remote::prepare::BranchHistory;
use crab_remote_git::RepositoryIdentity;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

/// Bytes that the histories of all repositories take together at most.
const MAX_BYTES: usize = 40 * 1024 * 1024;

/// What a short history counts, so that a search passes few of them.
const LEAST_BYTES: usize = 64 * 1024;

struct Kept {
    repository: RepositoryIdentity,
    history: Arc<BranchHistory>,
    is_recorded: bool,
}

/// What [`Prepared::take_history`] returned last for each repository, latest used first.
///
/// Only memory holds them. After a restart, or without room here, a branch at an older
/// commit takes longer to push. It then has to build on one of the few older tips that a
/// checkpoint recorded.
///
/// [`Prepared::take_history`]: crab_remote::prepare::Prepared::take_history
#[derive(Default)]
pub(crate) struct Histories(Mutex<VecDeque<Kept>>);

/// The history of a push that the origin has, for its next checkpoint.
pub(crate) struct Recordable {
    all: Arc<Histories>,
    history: Arc<BranchHistory>,
}

impl Recordable {
    pub(super) fn history(&self) -> &BranchHistory {
        &self.history
    }

    /// Note that a checkpoint has what it can record of it.
    pub(super) fn recorded(&self) {
        self.all.change(|kept| {
            for kept in kept {
                kept.is_recorded |= Arc::ptr_eq(&kept.history, &self.history);
            }
        });
    }
}

impl Histories {
    /// Keep the history that a push brought, once it has committed.
    pub(crate) fn keep(&self, repository: &RepositoryIdentity, history: Arc<BranchHistory>) {
        self.change(|kept| {
            kept.retain(|other| other.repository != *repository);
            kept.push_front(Kept {
                repository: repository.clone(),
                history,
                is_recorded: false,
            });
            let mut bytes = 0;
            let fitting = kept.iter().take_while(|kept| {
                bytes += kept.history.size().max(LEAST_BYTES);
                bytes <= MAX_BYTES
            });
            let fitting = fitting.count();
            kept.truncate(fitting);
        });
    }

    pub(crate) fn of(&self, repository: &RepositoryIdentity) -> Option<Arc<BranchHistory>> {
        self.change(|kept| {
            let mut found = kept.iter();
            let found = found.position(|kept| kept.repository == *repository)?;
            let found = kept.remove(found)?;
            let history = Arc::clone(&found.history);
            kept.push_front(found);
            Some(history)
        })
    }

    /// What a pass can record if it captures the refs once the origin has every push
    /// that was accepted before this call. Nothing once a checkpoint did so.
    pub(super) fn recordable(
        self: &Arc<Self>,
        repository: &RepositoryIdentity,
    ) -> Option<Recordable> {
        let history = self.change(|kept| {
            let mut kept = kept.iter();
            let found = kept.find(|kept| kept.repository == *repository && !kept.is_recorded)?;
            Some(Arc::clone(&found.history))
        })?;
        let all = Arc::clone(self);
        Some(Recordable { all, history })
    }

    fn change<T>(&self, change: impl FnOnce(&mut VecDeque<Kept>) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
