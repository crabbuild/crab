//! Merge leased, authenticated runs with one buffered row per source.
//! Only the bounded output and a small heap live in memory.
use super::{Problem, index::Error};
use crate::{
    cells::repository::{
        dataset_sql::{self, MAX_ROWS, RESULT_BYTES, Row, Task},
        iceberg_outputs::{OVERHEAD, PART_BYTES},
    },
    local_disk::StagingDirectory,
};
use crab_server_sql_protocol::Reduction;
use std::{
    cmp::{Ordering, Reverse},
    collections::{BTreeMap, BinaryHeap},
    fs::File,
    io::BufReader,
};
use tokio_util::sync::CancellationToken;

pub(super) struct Encoded {
    pub frames: Vec<Vec<u8>>,
    pub rows: usize,
}

pub(super) fn encode(ops: &[(String, Reduction)], mut rows: Vec<Row>) -> Result<Encoded, Problem> {
    dataset_sql::validate(ops, &rows).map_err(crate::app::Error::Cell)?;
    let order = Order::new(ops)?;
    rows.sort_unstable_by(|a, b| order.compare(a, b));
    let mut data = Vec::new();
    for row in &rows {
        let start = data.len();
        serde_json::to_writer(&mut data, row).map_err(Error::from)?;
        data.push(b'\n');
        if data.len() - start > RESULT_BYTES {
            return Err(Problem::Budget);
        }
    }
    Ok(Encoded {
        frames: vec![data],
        rows: rows.len(),
    })
}

#[derive(Default)]
struct Output {
    data: Vec<u8>,
    count: usize,
    preview: Option<usize>,
}

impl Output {
    fn push(&mut self, ops: &[(String, Reduction)], row: Row) -> Result<(), Problem> {
        let record = ops
            .iter()
            .map(|(name, _)| name)
            .zip(row)
            .collect::<BTreeMap<_, _>>();
        let start = self.data.len();
        serde_json::to_writer(&mut self.data, &record).map_err(Error::from)?;
        self.data.push(b'\n');
        if self.count >= 100_000
            || self.data.len() + 2 * OVERHEAD > PART_BYTES
            || self.data.len() - start > RESULT_BYTES
        {
            return Err(Problem::Budget);
        }
        if self.preview.is_none() && (self.count >= MAX_ROWS || self.data.len() > RESULT_BYTES) {
            self.preview = Some(start);
        }
        self.count += 1;
        Ok(())
    }

    fn finish(mut self) -> Encoded {
        // Seal the first frame separately so a status poll never downloads
        // the rest of a large result. Exports authenticate both frames.
        let frames = match self.preview {
            Some(end) => {
                let suffix = self.data.split_off(end);
                vec![self.data, suffix]
            }
            None => vec![self.data],
        };
        Encoded {
            frames,
            rows: self.count,
        }
    }
}

pub(super) fn merge(
    task: Task,
    rows: Vec<Row>,
    scratch: Option<StagingDirectory>,
    cancel: &CancellationToken,
) -> Result<Encoded, Problem> {
    let ops = &task.plan.reductions;
    let mut output = Output::default();
    let Some(dir) = scratch else {
        for row in rows {
            output.push(ops, row)?
        }
        return Ok(output.finish());
    };
    let inline = rows.len();
    let mut inputs: Vec<Box<dyn Iterator<Item = serde_json::Result<Row>>>> =
        vec![Box::new(rows.into_iter().map(Ok))];
    for i in 0..task.runs.len() {
        let file = File::open(dir.path().join(i.to_string())).map_err(Error::from)?;
        inputs.push(Box::new(
            serde_json::Deserializer::from_reader(BufReader::new(file)).into_iter::<Row>(),
        ));
    }
    let order = Order::new(ops)?;
    let mut heap = BinaryHeap::new();
    let mut advance = |i: usize, heap: &mut BinaryHeap<_>| -> Result<(), Problem> {
        if let Some(row) = inputs[i].next().transpose().map_err(Error::from)? {
            if row.len() != ops.len() {
                return Err(Error::Invalid.into());
            }
            heap.push(Reverse(Head {
                order,
                source: i,
                row,
            }));
        }
        Ok(())
    };
    for i in 0..=task.runs.len() {
        advance(i, &mut heap)?
    }
    let mut count = 0;
    while let Some(Reverse(Head {
        source: i, mut row, ..
    })) = heap.pop()
    {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        count += 1;
        advance(i, &mut heap)?;
        // Only GROUP BY collapses equal keys. ORDER BY preserves even
        // identical rows, including ties at a LIMIT boundary.
        while matches!(order, Order::Group(_))
            && heap
                .peek()
                .is_some_and(|Reverse(head)| order.compare(&head.row, &row).is_eq())
        {
            let Reverse(Head {
                source: i,
                row: next,
                ..
            }) = heap.pop().ok_or(Error::Invalid)?;
            dataset_sql::fold(ops, &mut row, next).map_err(crate::app::Error::Cell)?;
            count += 1;
            advance(i, &mut heap)?;
        }
        output.push(ops, row)?;
        if matches!(ops.first(),Some((_,Reduction::Order{limit:Some(limit),..})) if *limit==output.count)
        {
            return Ok(output.finish());
        }
    }
    if count != task.runs.iter().map(|run| run.rows).sum::<usize>() + inline {
        return Err(Error::Invalid.into());
    }
    Ok(output.finish())
}

#[derive(Clone, Copy)]
enum Order<'a> {
    Group(usize),
    Sorted(&'a [(String, Reduction)]),
}

impl<'a> Order<'a> {
    fn new(ops: &'a [(String, Reduction)]) -> Result<Self, Problem> {
        if matches!(ops.first(), Some((_, Reduction::Order { .. }))) {
            return Ok(Self::Sorted(ops));
        }
        let key = ops
            .iter()
            .position(|(_, op)| *op == Reduction::Group)
            .ok_or(Error::Invalid)?;
        Ok(Self::Group(key))
    }

    fn compare(self, left: &Row, right: &Row) -> Ordering {
        match self {
            Self::Group(key) => left[key].cmp(&right[key]),
            Self::Sorted(ops) => dataset_sql::compare(ops, left, right),
        }
    }
}

struct Head<'a> {
    order: Order<'a>,
    source: usize,
    row: Row,
}

impl Ord for Head<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order
            .compare(&self.row, &other.row)
            .then(self.source.cmp(&other.source))
    }
}

impl PartialOrd for Head<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Head<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Head<'_> {}
