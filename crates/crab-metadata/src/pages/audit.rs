use super::*;

/// Complete browse scans bound decoded bytes across every layer they retain.
pub(crate) struct PageAudit {
    remaining: u64,
    visited: VisitedPages,
}

impl PageAudit {
    pub(crate) fn new(maximum: u64) -> Self {
        Self {
            remaining: maximum,
            visited: VisitedPages::new(),
        }
    }

    pub(crate) fn record(&mut self, kind: Kind, reference: &PageRef, path: &str) -> Result<()> {
        if let Some((previous_kind, previous)) = self.visited.get(&reference.offset) {
            return check_reference(kind, reference, *previous_kind, previous, path);
        }
        self.remaining = self
            .remaining
            .checked_sub(u64::from(reference.decoded_bytes()))
            .ok_or_else(|| corrupt_object(path, "metadata scan exceeds its decoded byte limit"))?;
        self.visited
            .insert(reference.offset, (kind, reference.clone()));
        Ok(())
    }

    pub(crate) fn scan(
        &mut self,
        source: &[u8],
        root: &PageRef,
        kind: Kind,
        path: &str,
    ) -> Result<Rows> {
        scan_pages(source, root, kind, path, |reference| {
            self.record(kind, reference, path)
        })
    }

    pub(crate) fn finish_layer(&mut self, bytes: u64, path: &str) -> Result<()> {
        let mut offset = 0u64;
        for (start, (_, page)) in &self.visited {
            if *start != offset {
                return corrupt_at(path, "layer pages overlap or leave unused bytes");
            }
            offset = offset
                .checked_add(u64::from(page.bytes))
                .ok_or_else(|| corrupt_object(path, "layer coverage overflows"))?;
        }
        if offset != bytes {
            return corrupt_at(path, "layer contains trailing unreferenced bytes");
        }
        self.leave_layer();
        Ok(())
    }

    /// Go on with another layer, although some pages of this one were not read.
    pub(crate) fn leave_layer(&mut self) {
        self.visited.clear();
    }
}
