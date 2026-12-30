//! A worker can pull only the next projected group of the pinned split.
use super::*;
use crate::cells::repository::dataset_sql::{
    Batch, LANES, MAX_ROWS, Position, RESULT_BYTES, Row, Task, result_bytes,
};
use crate::iceberg::scan_plan::{Operation, Reduction};
use crate::iceberg::{
    CatalogError,
    query::Worker,
    scan_plan::{Comparison, InputKind, Literal, Predicate, ScanPlan},
};
use serde_json::Value;

fn worker_error(error: CatalogError) -> Problem {
    match error {
        CatalogError::BadRequest(_) | CatalogError::Worker(_) => {
            input("Unsupported SELECT or SQL worker limit exceeded")
        }
        _ => Problem::Busy,
    }
}

fn binding(schema: &Schema) -> Result<Vec<u8>, Error> {
    use inventory::Logical;
    let mut sources = serde_json::Map::new();
    let mut fields = Vec::new();
    for (index, field) in schema.fields.iter().enumerate() {
        let kind = match field.kind {
            Logical::Int64 => "long",
            Logical::Boolean => "boolean",
            Logical::Utf8 => "string",
            Logical::Float64 => "double",
        };
        // Synthetic IDs only bind this worker's table. Footer::parse checks
        // actual Parquet IDs and types against the pinned declaration.
        sources.insert(field.source[0].clone(), json!(index + 1));
        fields.push(json!({"id":index+1,"name":field.name,"type":kind,"required":!field.nullable}));
    }
    Ok(serde_json::to_vec(
        &json!({"fields":fields,"identity-ids":[],"dataset-sources":sources}),
    )?)
}

struct Projection<'a> {
    fields: Vec<usize>,
    predicates: Vec<&'a Predicate>,
}

impl<'a> Projection<'a> {
    fn new(schema: &Schema, plan: &'a ScanPlan) -> Self {
        let mut fields = Vec::new();
        let mut predicates = Vec::new();
        for (i, field) in schema.fields.iter().enumerate() {
            if plan.columns.contains(&field.name) {
                fields.push(i);
            }
            if Some(field.id) == schema.equality {
                predicates.extend(
                    plan.filters
                        .iter()
                        .filter(|(name, _)| name == &field.name)
                        .map(|(_, p)| p),
                );
            }
        }
        Self { fields, predicates }
    }

    fn accepts(&self, bounds: Option<Bounds>) -> bool {
        // Missing min/max on the indexed column means all values are null.
        // Unknown expressions remain residuals in the original SQL plan.
        self.predicates.iter().all(|p| match p {
            Predicate::Compare(op, Literal::Integer(n)) => {
                use rows::Operator;
                let op = match op {
                    Comparison::Eq => Operator::Eq,
                    Comparison::Ne => Operator::Ne,
                    Comparison::Lt => Operator::Lt,
                    Comparison::Le => Operator::Le,
                    Comparison::Gt => Operator::Gt,
                    Comparison::Ge => Operator::Ge,
                };
                bounds.is_some_and(|b| b.includes(op, *n))
            }
            Predicate::In(values) => values.iter().any(|v| match v {
                Literal::Integer(n) => bounds.is_some_and(|b| b.includes(rows::Operator::Eq, *n)),
                _ => true,
            }),
            Predicate::IsNull(false) => bounds.is_some(),
            _ => true,
        })
    }
}

struct Cursor {
    page: usize,
    shards: std::iter::Enumerate<std::vec::IntoIter<Shard>>,
    shard: usize,
    partition: Option<(usize, Position)>,
    stripe_small_splits: bool,
    striped: bool,
    current: Option<page::Opened>,
    group: usize,
    sent_header: bool,
    scanned: u64,
}

impl Cursor {
    fn new(task: Option<&Task>) -> Self {
        Self {
            page: task.map_or(0, |t| t.start.page),
            shards: Vec::new().into_iter().enumerate(),
            shard: 0,
            partition: task.map(|t| (t.lane, t.start)),
            stripe_small_splits: task.is_some_and(|t| t.stripe_small_splits),
            striped: false,
            current: None,
            group: 0,
            sent_header: false,
            scanned: 0,
        }
    }

    fn position(&self) -> Position {
        Position {
            page: self.page.saturating_sub(1),
            shard: self.shard,
            group: self.group,
        }
    }

    async fn next(
        &mut self,
        reader: &Reader<'_>,
        root: &Root,
        projection: &Projection<'_>,
        budget: &mut page::ReadBudget,
        limit: usize,
    ) -> Result<Vec<u8>, Problem> {
        loop {
            if let Some(file) = &mut self.current {
                while let Some(group) = file.verified.groups.get(self.group) {
                    let index = self.group;
                    self.group += 1;
                    if self.striped
                        && self.partition.is_some_and(|(lane, _)| {
                            group_lane(self.page - 1, self.shard, index) != lane
                        })
                    {
                        continue;
                    }
                    let start = if index == 0 {
                        0
                    } else {
                        file.verified.groups[index - 1].end
                    };
                    if group.end - start != file.footer.groups()[index].num_rows() as u64 {
                        return Err(Error::Invalid.into());
                    }
                    if !projection.accepts(group.bounds) {
                        continue;
                    }
                    self.scanned += group.end - start;
                    budget.group(projection.fields.len())?;
                    let loaded = file
                        .footer
                        .read(
                            reader,
                            &mut file.source,
                            index,
                            &projection.fields,
                            &mut budget.bytes,
                        )
                        .await?;
                    let frame =
                        loaded.worker_frame((!self.sent_header).then_some(&file.bytes), limit)?;
                    self.sent_header = true;
                    return Ok(frame);
                }
                self.current = None;
            }
            // Rotate the first lane across pages so a long inventory of
            // single-shard pages does not serialize on lane zero.
            let rotation = if self.stripe_small_splits {
                self.page.saturating_sub(1)
            } else {
                0
            };
            if let Some((ordinal, shard)) = self.shards.find(|(i, s)| {
                self.partition.is_none_or(|(lane, start)| {
                    (self.striped || (rotation + *i) % LANES == lane)
                        && (self.page - 1, *i) >= (start.page, start.shard)
                }) && projection.accepts(s.bounds)
            }) {
                self.shard = ordinal;
                self.current = Some(page::open_shard(reader, &root.schema, &shard, budget).await?);
                self.group = self
                    .partition
                    .filter(|(_, start)| (start.page, start.shard) == (self.page - 1, ordinal))
                    .map_or(0, |(_, start)| start.group);
                self.sent_header = false;
                continue;
            }
            let Some(page) = root.pages.get(self.page) else {
                return Ok(Vec::new());
            };
            self.page += 1;
            if projection.accepts(page.bounds) {
                let cache = &reader.server.dataset_indexes.sharded;
                self.shards = page::open_page(cache, reader.repo, page, budget)
                    .await?
                    .into_iter()
                    .enumerate();
                // With fewer shards than lanes, share the groups instead.
                // Limit duplicate footer reads to at most two short pages.
                self.striped = self.stripe_small_splits
                    && root.pages.len() < LANES
                    && self.shards.len() < LANES;
            }
        }
    }
}

async fn bind(
    worker: &mut Worker,
    sql: &str,
    schema: &Schema,
    kind: InputKind,
) -> Result<ScanPlan, Problem> {
    let statement = serde_json::to_vec(&(sql, ["data"], kind)).map_err(Error::from)?;
    let plans = worker
        .prepare(&statement, &[binding(schema)?])
        .await
        .map_err(worker_error)?;
    let [plan]: [ScanPlan; 1] = plans.try_into().map_err(|_| Error::Invalid)?;
    Ok(plan)
}

pub(in crate::api::datasets) async fn reductions(
    server: &Server,
    repo: &Repository,
    artifact: &Artifact,
    rows: u64,
    sql: &str,
) -> Result<Vec<(String, Reduction)>, Problem> {
    let _slot = server
        .iceberg
        .queries
        .try_acquire()
        .map_err(|_| Problem::Busy)?;
    let root: Root = server
        .dataset_indexes
        .sharded
        .json(repo, artifact, ROOT_BYTES)
        .await?;
    root.schema.validate()?;
    page::check_pages(&root)?;
    if root.rows != rows {
        return Err(Error::Invalid.into());
    }
    let mut worker = Worker::spawn(None).await.map_err(worker_error)?;
    let plan = bind(&mut worker, sql, &root.schema, InputKind::Dataset).await?;
    if plan.reductions.is_empty() || plan.join {
        return Err(input(
            "Background queries require COUNT or integer SUM, MIN or MAX, optionally grouped by one projected text or integer key, or projected text and integer columns with ORDER BY and LIMIT 1–256",
        ));
    }
    Ok(plan.reductions)
}

pub(in crate::api::datasets) async fn execute(
    reader: &Reader<'_>,
    artifact: &Artifact,
    sql: &str,
    full: bool,
) -> Result<Value, Problem> {
    let _slot = reader
        .server
        .iceberg
        .queries
        .try_acquire()
        .map_err(|_| Problem::Busy)?;
    let (rows, _) = scan(reader, artifact, sql, full, None).await?;
    Ok(Value::Array(rows))
}

// The dispatcher reserves the SQL slot before taking the partition lease.
pub(in crate::api::datasets) async fn partition(
    reader: &Reader<'_>,
    task: &Task,
) -> Result<(Option<Position>, Option<Batch>), Problem> {
    let (rows, next) = scan(reader, &task.plan.root, &task.plan.sql, true, Some(task)).await?;
    let ops = &task.plan.reductions;
    let grouped = ops.iter().any(|(_, op)| *op == Reduction::Group);
    if !grouped && rows.len() > MAX_ROWS {
        return Ok((next, None));
    }
    let decode = |row: &Value| -> Result<Row, Error> {
        ops.iter()
            .map(|(name, _)| match row.get(name) {
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(Value::Null) => Ok(None),
                _ => Err(Error::Invalid),
            })
            .collect()
    };
    let batch = if ops
        .iter()
        .any(|(_, op)| matches!(op, Reduction::Group | Reduction::Order { .. }))
    {
        let rows = rows.iter().map(decode).collect::<Result<Vec<_>, _>>()?;
        if !grouped && result_bytes(ops, &rows).map_err(app::Error::Cell)? > RESULT_BYTES {
            return Ok((next, None));
        }
        Batch::Multiple { rows }
    } else {
        let [row] = rows.as_slice() else {
            return Err(Error::Invalid.into());
        };
        Batch::Scalar(decode(row)?)
    };
    Ok((next, Some(batch)))
}

async fn scan(
    reader: &Reader<'_>,
    artifact: &Artifact,
    sql: &str,
    full: bool,
    task: Option<&Task>,
) -> Result<(Vec<Value>, Option<Position>), Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let mut budget = page::ReadBudget::default();
    budget.full = full;
    budget.metadata(artifact)?;
    let root: Root = cache.json(reader.repo, artifact, ROOT_BYTES).await?;
    root.schema.validate()?;
    page::check_pages(&root)?;
    let kind = if full {
        InputKind::FullDataset { rows: root.rows }
    } else {
        InputKind::Dataset
    };
    let scratch = if full {
        Some(
            reader
                .server
                .local_staging
                .create(crate::iceberg::scan_plan::SPILL_BYTES, reader.cancel)
                .await
                .map_err(|_| Problem::Busy)?,
        )
    } else {
        None
    };
    let mut worker = Worker::spawn(scratch).await.map_err(worker_error)?;
    let plan = bind(&mut worker, sql, &root.schema, kind).await?;
    if task.is_some_and(|t| {
        root.rows != t.plan.rows
            || plan.join
            || plan.reductions.is_empty()
            || plan.reductions != t.plan.reductions
    }) {
        return Err(Error::Invalid.into());
    }
    let operation = if task.is_some() {
        Operation::DatasetSlice
    } else {
        Operation::Execute
    };
    worker
        .send(&serde_json::to_vec(&operation).map_err(Error::from)?)
        .await
        .map_err(worker_error)?;
    let projection = Projection::new(&root.schema, &plan);
    let mut cursors = [Cursor::new(task), Cursor::new(None)];
    let mut next = None;
    let mut groups = 0;
    // Large-cardinality projections can produce a row per input. Cut
    // checkpoints between whole groups without changing scalar scan costs.
    let buffered = task.is_some_and(|t| {
        t.plan
            .reductions
            .iter()
            .any(|(_, op)| *op == Reduction::Group)
    });
    let slice = tokio::time::Instant::now();
    let mut renew = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Some(request) = worker.request().await.map_err(worker_error)? {
        if reader.cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        if full && tokio::time::Instant::now() >= renew {
            app::membership(reader.server, reader.principal, reader.repo).await?;
            renew = tokio::time::Instant::now() + Duration::from_secs(10);
        }
        let cursor = match request {
            0 => &mut cursors[0],
            2 if plan.join => &mut cursors[1],
            _ => return Err(Error::Invalid.into()),
        };
        // Only a proven mergeable plan may see a synthetic EOF. The Cell
        // merges its exact state and advances the pinned cursor atomically.
        if task.is_some()
            && groups > 0
            && (groups >= 64
                || (buffered && cursor.scanned >= 32_768)
                || slice.elapsed() >= Duration::from_secs(60))
        {
            next = Some(cursor.position());
            worker.send(&[]).await.map_err(worker_error)?;
            continue;
        }
        let frame = cursor
            .next(
                reader,
                &root,
                &projection,
                &mut budget,
                kind.transfer_limit(),
            )
            .await?;
        groups += usize::from(!frame.is_empty());
        worker.send(&frame).await.map_err(worker_error)?;
    }
    let output = worker.output().await.map_err(worker_error)?;
    let rows: Vec<Value> = serde_json::from_slice(&output).map_err(Error::from)?;
    Ok((rows, next))
}

fn group_lane(page: usize, shard: usize, group: usize) -> usize {
    (page + shard + group) % LANES
}

#[test]
fn striped_groups_resume_at_absolute_ordinals_without_overlap() {
    let mut visits = [0; 400];
    for lane in 0..LANES {
        for page in 0..2 {
            for shard in 0..2 {
                for group in 0..100 {
                    if group_lane(page, shard, group) == lane {
                        visits[page * 200 + shard * 100 + group] += 1;
                    }
                }
            }
        }
    }
    assert_eq!(visits, [1; 400]);
}
