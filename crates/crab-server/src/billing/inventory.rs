use super::{Billing, Error, payloads::save_frontier, write};
use crate::cells::billing::{
    assets,
    inventory::{self, Asset, Change, Find, Git, Header, Origin},
    payload,
    physical::Target,
};
use crab_read::capsule_protocol::{CapsuleRepositoryCapture, CapsuleRepositoryView};
use crab_storage::ETag;
use uuid::Uuid;

impl Header {
    pub(super) fn new(scope: Target, provider: &str, prefix: &str, origin: Origin) -> Self {
        Self {
            scope,
            provider: provider.into(),
            prefix: prefix.into(),
            origin,
            retired: None,
            sealed: false,
            git: None,
            asset: None,
        }
    }

    pub(super) fn pin_asset(&mut self, id: Uuid, head: assets::Cursor, cursor: Option<String>) {
        let completed = match self.origin {
            Origin::Empty(ms) => Some(ms),
            _ => None,
        };
        self.asset = Some(Asset {
            id,
            head,
            cursor,
            completed,
        });
    }

    pub(super) async fn pin_git(
        &mut self,
        billing: &Billing,
        capture: &CapsuleRepositoryCapture,
        view: &CapsuleRepositoryView,
        sequence: i64,
        token: ETag,
    ) -> Result<(), Error> {
        let record = view.root();
        let bytes = record.bytes();
        let mut git = Git {
            id: Uuid::now_v7(),
            sequence,
            root: record.digest().to_owned(),
            size: i64::try_from(bytes.len()).map_err(|_| Error::Reconcile)?,
            view: view.state_digest(),
            frontier: super::payloads::frontier_digest(capture)?,
            etag: token.e_tag,
            version: token.version,
            next: 0,
            completed: None,
            projected: None,
        };
        if let Origin::Empty(ms) = self.origin {
            git.completed = Some(ms);
            git.next = 1;
            git.projected = Some(git.initial());
        }
        // Keep the header below the request limit even for large roots and
        // frontiers. A partial staging attempt never publishes an inventory.
        billing
            .stage_root(self.scope.repository, &git.root, bytes.as_ref())
            .await?;
        save_frontier(billing, git.id, capture).await?;
        self.git = Some(git);
        Ok(())
    }
}

impl Billing {
    pub(crate) async fn inventories(&self, range: inventory::Range) -> Result<Vec<Header>, Error> {
        let mut rows = Vec::new();
        let mut after = None;
        loop {
            let page = self.read::<inventory::List>((range, after)).await?;
            let done = page.len() < 64;
            after = page
                .last()
                .map(|h| (h.scope.repository, h.scope.epoch, h.scope.generation));
            rows.extend(page);
            if done {
                return Ok(rows);
            }
        }
    }

    pub(super) async fn live_inventory(&self, t: Target) -> Result<Option<Header>, Error> {
        Ok(self
            .read::<inventory::Lookup>(Find::Live(t.repository))
            .await?
            .filter(|h| h.scope == t))
    }

    pub(super) async fn header(
        &self,
        scope: Target,
        provider: &str,
        prefix: &str,
    ) -> Result<Option<Header>, Error> {
        let found = self
            .read::<inventory::Lookup>(Find::Epoch(scope.repository, scope.epoch, scope.generation))
            .await?;
        if found
            .as_ref()
            .is_some_and(|h| !h.matches(scope, provider, prefix))
        {
            return Err(Error::Reconcile);
        }
        Ok(found)
    }

    pub(super) async fn inventory(&self, change: Change) -> Result<bool, Error> {
        Ok(write::<inventory::Update>(&self.cells, change)
            .await?
            .output)
    }

    pub(super) async fn open_header(&self, h: Header) -> Result<(), Error> {
        if self
            .inventory(Change::Open(Box::new(h.clone()), None, Vec::new()))
            .await?
        {
            return Ok(());
        }
        // A concurrent retry can win while we stage the immutable parts.
        // Only the same allocation can satisfy a repeated capture.
        if let Some(old) = self.header(h.scope, &h.provider, &h.prefix).await?
            && old.retired.is_none()
            && (old.origin == h.origin
                || matches!((old.origin, h.origin), (Origin::Empty(_), Origin::Empty(_))))
            && old.pair().zip(h.pair()).is_some_and(|((a, x), (b, y))| {
                a.sequence == b.sequence
                    && a.root == b.root
                    && a.frontier == b.frontier
                    && x.head == y.head
            })
        {
            return Ok(());
        }
        Err(Error::Reconcile)
    }

    pub(super) async fn fork_inventory(
        &self,
        old: Uuid,
        old_asset: Uuid,
        incoming: &Header,
    ) -> Result<(), Error> {
        let previous = self
            .read::<inventory::Lookup>(Find::Payload(old))
            .await?
            .ok_or(Error::Reconcile)?;
        let step = previous
            .git
            .and_then(|g| g.projected)
            .ok_or(Error::Reconcile)?
            .step;
        let (g, a) = incoming.pair().ok_or(Error::Reconcile)?;
        if !previous.sealed
            || !write::<payload::Fork>(&self.cells, (old, step, g.id, g.sequence))
                .await?
                .output
            || !write::<assets::Fork>(&self.cells, (old_asset, a.id, a.head.clone()))
                .await?
                .output
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}
