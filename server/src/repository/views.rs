//! The last Git view of each repository, for its next request.
//!
//! An open push log session keeps a view of its own. Without one, every request would
//! read and decode the checkpoint again, although it rarely changed since the last one.

use super::GIT_VIEW_LIMITS;
use crab_read::capsule_protocol::{CapsuleRepositoryCapture, CapsuleRepositoryView};
use crab_remote_git::RepositoryIdentity;
use crab_storage::{Store, StoreLayout};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, PoisonError, Weak},
};

/// What a view keeps besides pages, refs and pushes.
const BASE_BYTES: u64 = 64 * 1024;
/// Pages that a view of a large checkpoint keeps. A small one has fewer.
const PAGE_BYTES: u64 = 8 * 1024 * 1024;
const REF_BYTES: u64 = 1024;
const PUSH_BYTES: u64 = 8 * 1024;

/// One Git view and the refs that it was opened for.
#[derive(Clone)]
pub(crate) struct Opened {
    pub(crate) refs: Arc<CapsuleRepositoryCapture>,
    pub(crate) view: Arc<CapsuleRepositoryView>,
}

impl Opened {
    /// About as much memory as this takes.
    fn bytes(&self) -> u64 {
        let root = self.refs.root_snapshot().record().root();
        let checkpoint = root.checkpoint().map_or(0, |checkpoint| checkpoint.size());
        // Pages take a few times their stored size.
        let pages = checkpoint.saturating_mul(4).min(PAGE_BYTES);
        let refs = self.view.refs().len() as u64 * REF_BYTES;
        let pushes = self.view.capsule_controls().len() as u64 * PUSH_BYTES;
        BASE_BYTES + pages + refs + pushes
    }
}

/// Views of what the origin shows, latest first.
///
/// None of them tells what a repository looks like now. A reader first captures its
/// refs, which costs less after a view of the same ones.
pub(crate) struct LastViews {
    memory: u64,
    views: Mutex<VecDeque<(RepositoryIdentity, Opened)>>,
    /// Requests that arrive together open a view once.
    turns: Mutex<HashMap<RepositoryIdentity, Weak<tokio::sync::Mutex<()>>>>,
}

impl LastViews {
    pub(crate) fn new(memory: u64) -> Self {
        Self {
            memory,
            views: Mutex::default(),
            turns: Mutex::default(),
        }
    }

    pub(crate) fn of(&self, identity: &RepositoryIdentity) -> Option<Opened> {
        let views = self.views.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, last) = views.iter().find(|(owner, _)| owner == identity)?;
        Some(last.clone())
    }

    /// The last view, once every opening under way has replaced it.
    pub(crate) async fn latest(&self, identity: &RepositoryIdentity) -> Option<Opened> {
        drop(self.turn(identity).lock().await);
        self.of(identity)
    }

    /// Open the Git view of `refs`, at the cost of what the last one lacks.
    pub(crate) async fn open(
        &self,
        identity: &RepositoryIdentity,
        refs: CapsuleRepositoryCapture,
    ) -> crab_read::Result<Arc<CapsuleRepositoryView>> {
        let turn = self.turn(identity);
        let _turn = turn.lock().await;
        // Leaves that a push log still holds leave memory with its session.
        let is_kept = refs.layout().store().pending_objects().is_none();
        let view = match self.of(identity) {
            Some(last) if is_kept && last.refs.shows_the_same(&refs) => {
                let view = Arc::clone(&last.view);
                self.keep(identity, Some(last));
                return Ok(view);
            }
            Some(last) => refs.git_view_after(&last.view, GIT_VIEW_LIMITS).await,
            None => refs.git_view(GIT_VIEW_LIMITS).await,
        };
        let view = view.map(Arc::new);
        if is_kept || view.is_err() {
            // After a failure, the next reader starts over from nothing.
            let opened = view.as_ref().ok().map(|view| Opened {
                refs: Arc::new(refs),
                view: Arc::clone(view),
            });
            self.keep(identity, opened);
        }
        view
    }

    /// Open the view of what `origin` shows now, for a request that comes later.
    pub(crate) async fn renew(
        &self,
        identity: &RepositoryIdentity,
        origin: &StoreLayout<Store>,
    ) -> crab_read::Result<()> {
        let last = self.latest(identity).await;
        let last = last.as_ref().map(|last| &*last.refs);
        let refs = CapsuleRepositoryCapture::current(origin.clone(), last, None).await?;
        self.open(identity, refs).await.map(drop)
    }

    /// Continue the last view, if any, for a request that probably follows `refs`.
    pub(crate) fn prepare(
        self: &Arc<Self>,
        identity: &RepositoryIdentity,
        refs: CapsuleRepositoryCapture,
    ) {
        // A repository without one is rarely read, and many clients only list refs.
        let last = self.of(identity);
        if last.is_none_or(|last| last.refs.shows_the_same(&refs)) {
            return;
        }
        let (views, identity) = (Arc::clone(self), identity.clone());
        tokio::spawn(async move {
            // That request reports what is wrong.
            if let Err(error) = views.open(&identity, refs).await {
                tracing::debug!(%error, "Git view was not continued in advance");
            }
        });
    }

    fn turn(&self, identity: &RepositoryIdentity) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(turn) = turns.get(identity).and_then(Weak::upgrade) {
            return turn;
        }
        turns.retain(|_, turn| turn.strong_count() > 0);
        let turn = Arc::default();
        turns.insert(identity.clone(), Arc::downgrade(&turn));
        turn
    }

    /// Replace the last view of a repository, and drop the oldest ones without room.
    fn keep(&self, identity: &RepositoryIdentity, opened: Option<Opened>) {
        let mut views = self.views.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = views.iter().position(|(owner, _)| owner == identity);
        let previous = previous.and_then(|position| views.remove(position));
        if let Some(opened) = opened {
            views.push_front((identity.clone(), opened));
        }
        let mut bytes = 0;
        let fitting = views.iter().take_while(|(_, opened)| {
            bytes += opened.bytes();
            bytes <= self.memory
        });
        let fitting = fitting.count();
        let rest = views.split_off(fitting);
        drop(views);
        // Large views take a while to free.
        drop((previous, rest));
    }
}
