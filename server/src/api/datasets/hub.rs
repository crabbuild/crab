//! Dataset reads for the Hugging Face listener, pinned to one commit.
//!
//! `open` admits the caller with current repository grants and resolves the
//! revision once. Every later read uses that commit, so a branch that moves
//! during a request cannot mix two commits into one answer.

use std::{ops::Range, sync::Arc};

use arrow_schema::{Schema, SchemaRef};
use bytes::Bytes;
use crab_remote_git::{GitPath, Revision};
use crab_server_dataset_schema::Features;
use crab_storage::Store;
use datafusion::{
    common::ScalarValue,
    logical_expr::{
        BinaryExpr, Expr, Operator as SqlOperator, SortExpr,
        expr::{InList, Like},
    },
};
use gix_hash::ObjectId;
use parquet::{
    arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions},
    file::metadata::ParquetMetaDataReader,
};
use serde_json::Value;

use super::{
    Configuration, DEADLINE, Dataset, Manifest, Problem, SplitView, dataset_path, index, input,
    open_snapshot, read_admission,
    rows::{self, Condition, Operator, Row, Selection, Sort},
    sharded,
};
use crate::{
    api::dataset_timing::ReadTiming,
    app,
    auth::Principal,
    cells::repository::dataset_jobs::{Converted, DatasetJob, DatasetJobState, Receipt, Status},
    repository::Repository,
    server::Server,
};

// One tail read covers the footer of typical files. Larger footers take one
// more range, up to the limit the sharded reader also enforces.
const FOOTER_TAIL: u64 = 64 * 1024;
const MAX_FOOTER: u64 = 4 * 1024 * 1024;
const CANCELLED: &str = "Dataset preparation was cancelled";
/// The longest row window, the Reference_Viewer `/rows` limit.
pub(crate) const MAX_WINDOW: usize = 100;

pub(crate) struct Snapshot {
    repo: Arc<Repository>,
    commit: ObjectId,
    manifest: Manifest,
}

/// Viewer capabilities a prepared Split answers from its existing artifacts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Capabilities {
    /// A page index serves `preview` and `viewer` rows.
    pub(crate) page: bool,
    /// String columns are searchable.
    pub(crate) search: bool,
    /// Typed predicates run over the prepared index.
    pub(crate) filter: bool,
    /// A complete column profile exists.
    pub(crate) statistics: bool,
}

#[derive(Debug)]
pub(crate) enum SplitState {
    Ready(Capabilities),
    /// Not prepared yet, whether or not preparation is queued.
    Pending,
    Failed(String),
    /// The worker cannot prepare this Split, for example an unknown format or option.
    Unsupported(Problem),
}

#[derive(Debug)]
pub(crate) struct Scoped<'a> {
    pub(crate) config: &'a str,
    pub(crate) split: &'a str,
    pub(crate) state: SplitState,
}

pub(crate) struct Conversion {
    pub(crate) files: Vec<ConversionFile>,
    pub(crate) rows: u64,
    pub(crate) schema: SchemaRef,
    /// Uncompressed column data bytes across the files, from their footers.
    /// The closest footer value to the Arrow in-memory size.
    pub(crate) uncompressed: u64,
}

/// What one Parquet footer says about its file.
struct Footer {
    rows: u64,
    schema: SchemaRef,
    uncompressed: u64,
}

pub(crate) struct ConversionFile {
    /// `{config}/{split}/NNNN.parquet`, ordinals contiguous from `0000`.
    pub(crate) name: String,
    pub(crate) sha256: [u8; 32],
    pub(crate) bytes: u64,
    pub(crate) source: FileSource,
}

pub(crate) enum FileSource {
    /// A Parquet Data_File served as its own conversion.
    Data(GitPath),
    /// The derived `converted.parquet` object in the repository's storage.
    Derived(object_store::path::Path),
}

/// Up to `length` results starting at result `offset`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub(crate) offset: u64,
    /// From 1 to `MAX_WINDOW`.
    pub(crate) length: usize,
}

pub(crate) struct Page {
    /// The window's results in order. `row_idx` is the row's Split position.
    pub(crate) rows: Vec<Row>,
    /// Rows in the Split for `page`, matching rows for `search` and `filter`.
    pub(crate) total: u64,
    /// Arrow schema of the Split's Parquet conversion, which types `rows`.
    pub(crate) schema: SchemaRef,
}

/// A Viewer `where` and `orderby`, lowered to DataFusion logical expressions.
///
/// Execution supports the Viewer allowlist: `AND`, `OR` and `NOT` over
/// column-literal comparisons, `IN` lists, `LIKE`/`ILIKE` without `ESCAPE`
/// and `IS [NOT] NULL`, ordered by any number of columns. Other expressions
/// return `Problem::Capability`. Evaluation follows SQL three-valued logic,
/// and a missing cell is NULL.
pub(crate) struct Filter {
    pub(crate) predicate: Option<Expr>,
    pub(crate) order: Vec<SortExpr>,
}

pub(crate) struct Statistics {
    pub(crate) rows: u64,
    /// Data Studio profile columns: `name`, `absent`, `nulls`, `types`,
    /// `numeric` and `categories`. Numeric `min` and `max` are decimal
    /// strings, so 64-bit values stay exact.
    pub(crate) columns: Vec<Value>,
    /// True when the profile leaves columns or field statistics out. Every
    /// profile covers all rows of the complete conversion.
    pub(crate) partial: bool,
}

impl Snapshot {
    pub(crate) fn commit(&self) -> ObjectId {
        self.commit
    }

    pub(crate) fn layout(&self) -> &[Configuration] {
        &self.manifest.configurations
    }

    /// Observes only matching splits, in layout order. An absent job can cost
    /// a receipt GET, so apply both selectors before observing any job.
    pub(crate) async fn state(
        &self,
        server: &Server,
        config: Option<&str>,
        split: Option<&str>,
    ) -> Result<Vec<Scoped<'_>>, Problem> {
        within_deadline(async {
            let mut states = Vec::new();
            for view in self.manifest.splits() {
                if config.is_some_and(|name| name != view.config)
                    || split.is_some_and(|name| name != view.split)
                {
                    continue;
                }
                let state = match self.key(&view) {
                    Ok(key) => observed(index::observe(server, &self.repo, &key).await?),
                    Err(problem) => SplitState::Unsupported(problem),
                };
                states.push(Scoped {
                    config: view.config,
                    split: view.split,
                    state,
                });
            }
            Ok(states)
        })
        .await
    }

    /// Whether any Split has a Parquet conversion, observing Splits in
    /// `layout` order and stopping at the first. Inventory checks also read
    /// at most the root and one index page per split.
    pub(crate) async fn has_conversion(&self, server: &Server) -> Result<bool, Problem> {
        within_deadline(async {
            for view in self.manifest.splits() {
                let Ok(key) = self.key(&view) else {
                    continue;
                };
                match index::observe(server, &self.repo, &key).await? {
                    Some(Status::Complete(Receipt::Ready { .. } | Receipt::Columnar { .. })) => {
                        return Ok(true);
                    }
                    Some(Status::Complete(Receipt::Sharded { root, rows, .. })) => {
                        match sharded::conversion(
                            &server.dataset_indexes.sharded,
                            &self.repo,
                            &key,
                            &root,
                            rows,
                        )
                        .await
                        {
                            Ok(_) => return Ok(true),
                            Err(Problem::Capability) => continue,
                            Err(problem) => return Err(problem),
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        })
        .await
    }

    /// Lists prepared files without reading any data or footer ranges.
    pub(crate) async fn files(
        &self,
        server: &Server,
        config: &str,
        split: &str,
    ) -> Result<Vec<ConversionFile>, Problem> {
        let view = self.split(config, split)?;
        let key = self.key(&view)?;
        within_deadline(async {
            let receipt = self.prepared(server, &key).await?;
            if let Receipt::Sharded { root, rows, .. } = receipt {
                return Ok(sharded::conversion(
                    &server.dataset_indexes.sharded,
                    &self.repo,
                    &key,
                    &root,
                    rows,
                )
                .await?
                .files);
            }
            self.listed(&key, &receipt, view.files)
        })
        .await
    }

    fn listed(
        &self,
        key: &index::Key,
        receipt: &Receipt,
        paths: &[String],
    ) -> Result<Vec<ConversionFile>, Problem> {
        let prefix = format!("{}/{}", key.config, key.split);
        let native = match receipt {
            Receipt::Ready {
                parquet: Some(converted),
                ..
            } => {
                let path = self.repo.layout.repo_path(&converted.artifact.path(key));
                return Ok(vec![ConversionFile {
                    name: format!("{prefix}/0000.parquet"),
                    sha256: converted.sha256,
                    bytes: converted.artifact.bytes,
                    source: FileSource::Derived(path),
                }]);
            }
            Receipt::Ready { native, .. } | Receipt::Columnar { native, .. } => native,
            Receipt::Sharded { .. } | Receipt::Search { .. } | Receipt::Failed { .. } => {
                return Err(Problem::Capability);
            }
        };
        if native.len() != paths.len() || index::format(paths)?.0 != index::Format::Parquet {
            return Err(index::Error::Invalid.into());
        }
        paths
            .iter()
            .zip(native)
            .enumerate()
            .map(|(ordinal, (path, file))| {
                Ok(ConversionFile {
                    name: format!("{prefix}/{ordinal:04}.parquet"),
                    sha256: file.sha256,
                    bytes: file.bytes,
                    source: FileSource::Data(dataset_path(path)?),
                })
            })
            .collect()
    }

    /// Reads the logical schema for validating a Viewer filter before scanning rows.
    pub(crate) async fn filter_schema(
        &self,
        server: &Server,
        config: &str,
        split: &str,
    ) -> Result<SchemaRef, Problem> {
        let view = self.split(config, split)?;
        if view.inventory.is_none() {
            return Ok(self.conversion(server, config, split).await?.schema);
        }
        let key = self.key(&view)?;
        within_deadline(async {
            let Receipt::Sharded { root, .. } = self.prepared(server, &key).await? else {
                return Err(index::Error::Invalid.into());
            };
            sharded::viewer_schema(&server.dataset_indexes.sharded, &self.repo, &root).await
        })
        .await
    }

    /// Measures a prepared split from its receipts and Parquet footers.
    pub(crate) async fn conversion(
        &self,
        server: &Server,
        config: &str,
        split: &str,
    ) -> Result<Conversion, Problem> {
        let view = self.split(config, split)?;
        let key = self.key(&view)?;
        within_deadline(async {
            let receipt = self.prepared(server, &key).await?;
            if let Receipt::Sharded { root, rows, .. } = receipt {
                return sharded::conversion(
                    &server.dataset_indexes.sharded,
                    &self.repo,
                    &key,
                    &root,
                    rows,
                )
                .await;
            }
            check_schema(&receipt)?;
            let files = self.listed(&key, &receipt, view.files)?;
            let (rows, footer) = match receipt {
                Receipt::Ready {
                    rows,
                    parquet: Some(converted),
                    ..
                } => (rows, self.derived_footer(&key, &converted).await?),
                Receipt::Ready { rows, .. } | Receipt::Columnar { rows, .. } => {
                    (rows, self.native(server, view.files).await?)
                }
                Receipt::Sharded { .. } | Receipt::Search { .. } | Receipt::Failed { .. } => {
                    return Err(Problem::Capability);
                }
            };
            if footer.rows != rows {
                return Err(index::Error::Invalid.into());
            }
            Ok(Conversion {
                files,
                rows,
                schema: footer.schema,
                uncompressed: footer.uncompressed,
            })
        })
        .await
    }

    /// Queues preparation of a Split. Repeating it, or queuing a Split that
    /// already has a job or receipt, changes nothing. Returns `Problem::Busy`
    /// when the repository's preparation queue is full.
    pub(crate) async fn queue(
        &self,
        server: &Server,
        config: &str,
        split: &str,
    ) -> Result<(), Problem> {
        let view = self.split(config, split)?;
        let key = self.key(&view)?;
        within_deadline(async {
            // A legacy ready receipt has no Cell job, and admitting it would
            // prepare the Split again. The worker checks the same way.
            if index::observe(server, &self.repo, &key).await?.is_some()
                || index::admit(server, &self.repo, &key).await?
            {
                return Ok(());
            }
            Err(Problem::Busy)
        })
        .await
    }

    /// Reads rows `[offset, offset + length)` of a prepared Split.
    ///
    /// Costs at most one Parquet footer read plus the Split's page index or
    /// block reads. Returns `Problem::ParquetPending` before preparation,
    /// `Problem::Conversion` after a failed one, and `Problem::Budget` when the window does not fit
    /// the interactive read budget.
    pub(crate) async fn page(
        &self,
        server: &Server,
        config: &str,
        split: &str,
        window: Window,
    ) -> Result<Page, Problem> {
        self.rows(server, (config, split), Selection::Rows, window, false)
            .await
    }

    /// Returns a window of the rows whose string values contain `query`,
    /// case-insensitively, in row order. `total` counts every match. Queries
    /// need three to 256 bytes of text. Errors are those of `page`.
    pub(crate) async fn search(
        &self,
        server: &Server,
        config: &str,
        split: &str,
        query: &str,
        window: Window,
    ) -> Result<Page, Problem> {
        let term = rows::search_term(query).ok_or_else(|| input(rows::SEARCH_TERM))?;
        let selection = Selection::Search { term, column: None };
        self.rows(server, (config, split), selection, window, false)
            .await
    }

    /// Returns a window of the rows that satisfy `filter`, in its order and
    /// then row order. `total` counts every match. Unsupported expressions
    /// return `Problem::Capability`, and a columnar scan or sort past the
    /// interactive budget returns `Problem::Budget`. Other errors are those
    /// of `page`.
    pub(crate) async fn filter(
        &self,
        server: &Server,
        config: &str,
        split: &str,
        filter: &Filter,
        window: Window,
    ) -> Result<Page, Problem> {
        let selection = filter.selection()?;
        self.rows(server, (config, split), selection, window, false)
            .await
    }

    /// Reads per-column statistics of a prepared Split from its complete
    /// profile with one `GET`. Errors are those of `conversion`.
    pub(crate) async fn statistics(
        &self,
        server: &Server,
        config: &str,
        split: &str,
    ) -> Result<Statistics, Problem> {
        let view = self.split(config, split)?;
        let key = self.key(&view)?;
        let Ok(_admission) = read_admission::acquire_metadata(server) else {
            return Err(Problem::Busy);
        };
        within_deadline(async {
            let receipt = self.prepared(server, &key).await?;
            let (columns, partial) = index::statistics(server, &self.repo, &key, &receipt).await?;
            let rows = match receipt {
                Receipt::Ready { rows, .. }
                | Receipt::Columnar { rows, .. }
                | Receipt::Sharded { rows, .. } => rows,
                Receipt::Search { .. } => return Err(Problem::Capability),
                Receipt::Failed { message } => return Err(Problem::Conversion(message)),
            };
            Ok(Statistics {
                rows,
                columns,
                partial,
            })
        })
        .await
    }

    /// A preview can truncate a bounded prefix. Paginated reads must
    /// return the full requested window to avoid skipping matches.
    pub(crate) async fn preview(
        &self,
        server: &Server,
        split: (&str, &str),
    ) -> Result<Page, Problem> {
        let window = Window {
            offset: 0,
            length: MAX_WINDOW,
        };
        self.rows(server, split, Selection::Rows, window, true)
            .await
    }

    async fn rows(
        &self,
        server: &Server,
        (config, split): (&str, &str),
        selection: Selection,
        window: Window,
        preview: bool,
    ) -> Result<Page, Problem> {
        if !(1..=MAX_WINDOW).contains(&window.length) {
            return Err(input("length must be between 1 and 100"));
        }
        let view = self.split(config, split)?;
        let key = self.key(&view)?;
        // Hold the request and page slots that Data Studio row reads hold.
        let Ok(_request) = server.dataset_requests.try_acquire() else {
            return Err(Problem::Busy);
        };
        let timing = ReadTiming::default();
        let admission = rows::PageAdmission::new(&timing);
        admission.acquire(server).await?;
        within_deadline(async {
            let receipt = self.prepared(server, &key).await?;
            if !matches!(receipt, Receipt::Sharded { .. }) {
                check_schema(&receipt)?;
            }
            let cancel = server.cancellation.child_token();
            let _guard = cancel.clone().drop_guard();
            let data = super::open(
                server,
                &self.repo,
                Some(Revision::Commit(self.commit)),
                &cancel,
            )
            .await?;
            let result = async {
                // `open` admitted the caller. Reads run as this repository.
                let internal = Principal::local().scoped_to_repository(Some(self.repo.id));
                let reader = sharded::Reader::new(
                    server,
                    &internal,
                    &self.repo,
                    &data,
                    &cancel,
                    &server.dataset_indexes.projections,
                    Some(&admission),
                );
                if let Receipt::Sharded { root, rows, .. } = &receipt {
                    return sharded::viewer(&reader, root, *rows, selection, window).await;
                }
                let schema = self
                    .schema(&key, &receipt, (&data, &reader), view.files)
                    .await?;
                let (rows, total) = index::window(
                    &reader,
                    &key,
                    &receipt,
                    selection,
                    window.offset,
                    window.length,
                )
                .await?;
                Ok(Page {
                    rows,
                    total,
                    schema,
                })
            }
            .await;
            data.operation.finish(Ok(())).await?;
            let page = result?;
            // A window the read budget cut short would silently skip rows.
            let expected = page
                .total
                .saturating_sub(window.offset)
                .min(window.length as u64);
            if page.rows.len() as u64 != expected && (!preview || page.rows.is_empty()) {
                return Err(Problem::Budget);
            }
            Ok(page)
        })
        .await
    }

    /// The receipt of a prepared Split, or why there is none.
    async fn prepared(&self, server: &Server, key: &index::Key) -> Result<Receipt, Problem> {
        match index::observe(server, &self.repo, key).await? {
            Some(Status::Complete(Receipt::Failed { message })) => {
                Err(Problem::Conversion(message))
            }
            Some(Status::Complete(receipt)) => Ok(receipt),
            Some(Status::Job(job)) => {
                Err(failure(job).map_or(Problem::ParquetPending, Problem::Conversion))
            }
            None => Err(Problem::ParquetPending),
        }
    }

    /// The Arrow schema of a Split's conversion, from one footer: the derived
    /// file's, or the first Data_File's for Parquet-native Splits.
    /// `check_schema` has verified the native shards agree on Viewer features.
    async fn schema(
        &self,
        key: &index::Key,
        receipt: &Receipt,
        (data, reader): (&Dataset, &sharded::Reader<'_>),
        files: &[String],
    ) -> Result<SchemaRef, Problem> {
        if let Receipt::Ready {
            parquet: Some(converted),
            ..
        } = receipt
        {
            return Ok(self.derived_footer(key, converted).await?.schema);
        }
        let first = files.first().ok_or(index::Error::Invalid)?;
        let mut source = sharded::Source::prepared(data, first).await?;
        let size = source.size;
        Ok(footer(size, &mut (&mut source, reader)).await?.schema)
    }

    async fn derived_footer(
        &self,
        key: &index::Key,
        converted: &Converted,
    ) -> Result<Footer, Problem> {
        let path = self.repo.layout.repo_path(&converted.artifact.path(key));
        footer(converted.artifact.bytes, &mut (&self.repo.store, &path)).await
    }

    fn split(&self, config: &str, split: &str) -> Result<SplitView<'_>, Problem> {
        self.manifest
            .splits()
            .find(|view| view.config == config && view.split == split)
            .ok_or_else(|| app::Error::NotFound.into())
    }

    /// The preparation key of a Split the worker can prepare, or why it cannot.
    fn key(&self, view: &SplitView<'_>) -> Result<index::Key, Problem> {
        view.options()?;
        if !view.viewer || view.lance.is_some() {
            return Err(Problem::Unsupported);
        }
        Ok(index::Key::new(&self.repo, self.commit, view))
    }

    async fn native(&self, server: &Server, files: &[String]) -> Result<Footer, Problem> {
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        // Blob metadata is not part of the layout, so reopen the pinned commit.
        let data = super::open(
            server,
            &self.repo,
            Some(Revision::Commit(self.commit)),
            &cancel,
        )
        .await?;
        let result = async {
            // `open` already admitted the caller. Reads run as this repository
            // with interactive bounds, so a missing LFS range proof fails
            // instead of downloading the whole object to establish one.
            let internal = Principal::local().scoped_to_repository(Some(self.repo.id));
            let timing = ReadTiming::default();
            let admission = rows::PageAdmission::new(&timing);
            let reader = sharded::Reader::new(
                server,
                &internal,
                &self.repo,
                &data,
                &cancel,
                &server.dataset_indexes.projections,
                Some(&admission),
            );
            let mut total = 0u64;
            let mut uncompressed = 0u64;
            let mut first: Option<SchemaRef> = None;
            for file in files {
                let mut source = sharded::Source::prepared(&data, file).await?;
                let size = source.size;
                let Footer {
                    rows: count,
                    schema,
                    uncompressed: bytes,
                } = footer(size, &mut (&mut source, &reader)).await?;
                first.get_or_insert(schema);
                total = total.checked_add(count).ok_or(index::Error::Invalid)?;
                uncompressed = uncompressed
                    .checked_add(bytes)
                    .ok_or(index::Error::Invalid)?;
            }
            let schema = first.ok_or(index::Error::Invalid)?;
            Ok(Footer {
                rows: total,
                schema,
                uncompressed,
            })
        }
        .await;
        data.operation.finish(Ok(())).await?;
        result
    }
}

// Viewer encodes all rows against a single schema. Data Studio can still
// query heterogeneous shards by name, and the Hub can serve the raw files.
fn check_schema(receipt: &Receipt) -> Result<(), Problem> {
    let native = match receipt {
        Receipt::Ready {
            parquet: Some(_), ..
        } => return Ok(()),
        Receipt::Ready { native, .. } | Receipt::Columnar { native, .. } => native,
        Receipt::Sharded { .. } | Receipt::Search { .. } | Receipt::Failed { .. } => {
            return Err(Problem::Capability);
        }
    };
    let first = native.first().ok_or(index::Error::Invalid)?;
    let schema = first.viewer_schema.ok_or(Problem::Unsupported)?;
    if native.iter().any(|file| file.viewer_schema != Some(schema)) {
        return Err(Problem::Conversion(
            "Parquet files in this split have different schemas".into(),
        ));
    }
    Ok(())
}

fn observed(status: Option<Status>) -> SplitState {
    match status {
        Some(Status::Complete(Receipt::Failed { message })) => SplitState::Failed(message),
        Some(Status::Complete(receipt)) => {
            let page = matches!(receipt, Receipt::Sharded { .. }) || check_schema(&receipt).is_ok();
            // Larger splits reject counting scans before evaluating a predicate.
            let countable = page
                && !matches!(&receipt, Receipt::Sharded { rows, .. } if *rows > sharded::VIEWER_SCAN_ROWS)
                && !matches!(&receipt, Receipt::Columnar { native, .. } if native.len() > index::SCAN_FILES);
            SplitState::Ready(Capabilities {
                page,
                search: countable,
                filter: countable,
                statistics: true,
            })
        }
        Some(Status::Job(job)) => failure(job).map_or(SplitState::Pending, SplitState::Failed),
        None => SplitState::Pending,
    }
}

impl Filter {
    fn selection(&self) -> Result<Selection, Problem> {
        let condition = self.predicate.as_ref().map(condition).transpose()?;
        let order = self
            .order
            .iter()
            .map(|sort| match &sort.expr {
                Expr::Column(column) => Ok(Sort {
                    column: column.name.clone(),
                    descending: !sort.asc,
                    nulls_first: sort.nulls_first,
                }),
                _ => Err(Problem::Capability),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if condition.is_none() && order.is_empty() {
            return Ok(Selection::Rows);
        }
        Ok(Selection::Where { condition, order })
    }
}

/// Lowers the expressions the Viewer's `where` allowlist produces. Every
/// leaf compares one column with literals.
fn condition(expr: &Expr) -> Result<Condition, Problem> {
    let not = |inner| Condition::Not(Box::new(inner));
    let negate = |negated: bool, inner| if negated { not(inner) } else { inner };
    Ok(match expr {
        Expr::BinaryExpr(BinaryExpr {
            left,
            op: op @ (SqlOperator::And | SqlOperator::Or),
            right,
        }) => {
            let (left, right) = (Box::new(condition(left)?), Box::new(condition(right)?));
            if *op == SqlOperator::And {
                Condition::And(left, right)
            } else {
                Condition::Or(left, right)
            }
        }
        Expr::BinaryExpr(BinaryExpr { left, op, right }) => {
            let (column, op, value) = match (left.as_ref(), right.as_ref()) {
                (column, Expr::Literal(value, _)) => (column, *op, value),
                (Expr::Literal(value, _), column) => {
                    (column, op.swap().ok_or(Problem::Capability)?, value)
                }
                _ => return Err(Problem::Capability),
            };
            let op = match op {
                SqlOperator::Eq => Operator::Eq,
                SqlOperator::NotEq => Operator::Ne,
                SqlOperator::Lt => Operator::Lt,
                SqlOperator::LtEq => Operator::Le,
                SqlOperator::Gt => Operator::Gt,
                SqlOperator::GtEq => Operator::Ge,
                _ => return Err(Problem::Capability),
            };
            Condition::Compare {
                column: name(column)?,
                op,
                value: literal(value)?,
            }
        }
        Expr::Not(inner) => not(condition(inner)?),
        Expr::IsNull(column) => Condition::IsNull(name(column)?),
        Expr::IsNotNull(column) => not(Condition::IsNull(name(column)?)),
        Expr::InList(InList {
            expr,
            list,
            negated,
        }) if !list.is_empty() => {
            let values = list
                .iter()
                .map(|item| match item {
                    Expr::Literal(value, _) => literal(value),
                    _ => Err(Problem::Capability),
                })
                .collect::<Result<_, _>>()?;
            negate(
                *negated,
                Condition::In {
                    column: name(expr)?,
                    values,
                },
            )
        }
        Expr::Like(Like {
            negated,
            expr,
            pattern,
            escape_char: None,
            case_insensitive,
        }) => {
            let Expr::Literal(
                ScalarValue::Utf8(Some(pattern))
                | ScalarValue::LargeUtf8(Some(pattern))
                | ScalarValue::Utf8View(Some(pattern)),
                _,
            ) = pattern.as_ref()
            else {
                return Err(Problem::Capability);
            };
            negate(
                *negated,
                Condition::Like {
                    column: name(expr)?,
                    pattern: pattern.clone(),
                    case_insensitive: *case_insensitive,
                },
            )
        }
        _ => return Err(Problem::Capability),
    })
}

fn name(expr: &Expr) -> Result<String, Problem> {
    match expr {
        Expr::Column(column) => Ok(column.name.clone()),
        _ => Err(Problem::Capability),
    }
}

/// A non-null literal as the JSON scalar the index compares, keeping
/// integers exact. A null literal never satisfies a SQL comparison.
fn literal(value: &ScalarValue) -> Result<Value, Problem> {
    let float = |v: f64| serde_json::Number::from_f64(v).map(Value::Number);
    let value = match value {
        ScalarValue::Boolean(Some(v)) => Some(Value::Bool(*v)),
        ScalarValue::Int8(Some(v)) => Some((*v).into()),
        ScalarValue::Int16(Some(v)) => Some((*v).into()),
        ScalarValue::Int32(Some(v)) => Some((*v).into()),
        ScalarValue::Int64(Some(v)) => Some((*v).into()),
        ScalarValue::UInt8(Some(v)) => Some((*v).into()),
        ScalarValue::UInt16(Some(v)) => Some((*v).into()),
        ScalarValue::UInt32(Some(v)) => Some((*v).into()),
        ScalarValue::UInt64(Some(v)) => Some((*v).into()),
        ScalarValue::Float32(Some(v)) => float(f64::from(*v)),
        ScalarValue::Float64(Some(v)) => float(*v),
        ScalarValue::Utf8(Some(v))
        | ScalarValue::LargeUtf8(Some(v))
        | ScalarValue::Utf8View(Some(v)) => Some(Value::String(v.clone())),
        _ => None,
    };
    value.ok_or(Problem::Capability)
}

/// The message of a job that stopped without a Parquet conversion.
fn failure(job: DatasetJob) -> Option<String> {
    match job.state {
        DatasetJobState::Failed => Some(job.message.unwrap_or_default()),
        DatasetJobState::Cancelled => Some(CANCELLED.into()),
        _ => None,
    }
}

async fn within_deadline<T>(read: impl Future<Output = Result<T, Problem>>) -> Result<T, Problem> {
    tokio::time::timeout(DEADLINE, read)
        .await
        .map_err(|_| Problem::Timeout)?
}

/// Byte ranges of one Parquet file. A trait rather than an async closure:
/// rustc cannot prove futures that hold an async closure `Send` inside the
/// handler futures that await them.
trait Ranges {
    fn read(&mut self, range: Range<u64>) -> impl Future<Output = Result<Bytes, Problem>> + Send;
}

/// A derived artifact in the repository's storage.
impl Ranges for (&Store, &object_store::path::Path) {
    fn read(&mut self, range: Range<u64>) -> impl Future<Output = Result<Bytes, Problem>> + Send {
        let (store, path) = *self;
        async move {
            Ok(store
                .range_get(path, range)
                .await
                .map_err(index::Error::from)?)
        }
    }
}

/// A Data_File at the pinned commit.
impl Ranges for (&mut sharded::Source, &sharded::Reader<'_>) {
    fn read(&mut self, range: Range<u64>) -> impl Future<Output = Result<Bytes, Problem>> + Send {
        let (source, reader) = self;
        source.read(reader, range)
    }
}

/// Reads a Parquet footer, with one tail range when the footer fits in it.
async fn footer(size: u64, file: &mut impl Ranges) -> Result<Footer, Problem> {
    if size < 12 {
        return Err(index::Error::Input("Invalid Parquet file").into());
    }
    let tail = file
        .read(size.saturating_sub(FOOTER_TAIL).max(4)..size)
        .await?;
    let invalid = || index::Error::Input("Invalid or oversized Parquet footer");
    let end = tail.len().checked_sub(8).ok_or_else(invalid)?;
    let length = u64::from(u32::from_le_bytes(
        tail[end..end + 4].try_into().map_err(|_| invalid())?,
    ));
    if &tail[end + 4..] != b"PAR1" || length == 0 || length > MAX_FOOTER || length > size - 12 {
        return Err(invalid().into());
    }
    let metadata = match usize::try_from(length)
        .ok()
        .and_then(|n| end.checked_sub(n))
    {
        Some(start) => tail.slice(start..end),
        None => file.read(size - 8 - length..size - 8).await?,
    };
    let metadata = ParquetMetaDataReader::decode_metadata(&metadata).map_err(index::Error::from)?;
    let rows =
        u64::try_from(metadata.file_metadata().num_rows()).map_err(|_| index::Error::Invalid)?;
    let uncompressed = metadata
        .row_groups()
        .iter()
        .try_fold(0u64, |sum, group| {
            sum.checked_add(u64::try_from(group.total_byte_size()).ok()?)
        })
        .ok_or(index::Error::Invalid)?;
    let arrow = ArrowReaderMetadata::try_new(Arc::new(metadata), ArrowReaderOptions::new())
        .map_err(index::Error::from)?;
    // The Arrow reader exposes Parquet JSON as UTF-8, but the row index
    // retains objects and arrays. Restore the annotation for scalar filters.
    let mut annotated = None;
    for field in arrow.parquet_schema().root_schema().get_fields() {
        if matches!(
            field.get_basic_info().logical_type_ref(),
            Some(parquet::basic::LogicalType::Json)
        ) {
            let i = arrow
                .schema()
                .index_of(field.name())
                .map_err(index::Error::from)?;
            let schema = annotated
                .get_or_insert_with(|| arrow_schema::SchemaBuilder::from(arrow.schema().as_ref()));
            Arc::make_mut(schema.field_mut(i)).metadata_mut().insert(
                arrow_schema::extension::EXTENSION_TYPE_NAME_KEY.to_owned(),
                "arrow.json".to_owned(),
            );
        }
    }
    Ok(Footer {
        rows,
        schema: annotated.map_or_else(
            || Arc::clone(arrow.schema()),
            |builder| Arc::new(builder.finish()),
        ),
        uncompressed,
    })
}

/// The Hugging Face `Features.to_dict()` JSON of a conversion schema, in
/// column order: declared features from its `huggingface` metadata where they
/// still match, inferred ones otherwise. Each column value is a Viewer `type`.
pub(crate) fn features(schema: &Schema) -> Result<String, Problem> {
    let features = Features::from_arrow(schema).map_err(index::Error::from)?;
    Ok(features.to_json())
}

/// Opens the dataset at `revision`, or at the default branch head when omitted.
///
/// A missing repository and one the caller cannot read both return
/// `Problem::Access(app::Error::NotFound)`. Returns `Problem::Busy` when read
/// capacity is exhausted and `Problem::Timeout` after the dataset deadline.
pub(crate) async fn open(
    server: &Server,
    principal: &Principal,
    owner: &str,
    name: &str,
    revision: Option<&str>,
) -> Result<Snapshot, Problem> {
    // Admit before any lookup, so a busy reply says nothing about the address.
    let Ok(_admission) = read_admission::acquire_metadata(server) else {
        return Err(Problem::Busy);
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    tokio::time::timeout(DEADLINE, async {
        let repo = readable(server, principal, owner, name).await?;
        let revision = revision.map(Revision::parse).transpose()?;
        // Hub reads revalidate, so a commit the Hub just published is visible
        // here and the pinned commit matches what Hub file reads serve.
        let opened = repo.revalidate(server, &cancel).await?;
        let revision = match revision {
            Some(Revision::Reference(name)) => {
                let alias = crate::huggingface::default_branch_alias(&repo, &opened.git, &name);
                Some(Revision::Reference(alias.unwrap_or(name)))
            }
            other => other,
        };
        let data = open_snapshot(opened, revision, &cancel).await?;
        data.operation.finish(Ok(())).await?;
        Ok(Snapshot {
            commit: data.snapshot.commit_oid(),
            manifest: data.manifest,
            repo,
        })
    })
    .await
    .map_err(|_| Problem::Timeout)?
}

/// Applies the Hub listener's admission: current grants plus public reads.
async fn readable(
    server: &Server,
    principal: &Principal,
    owner: &str,
    name: &str,
) -> Result<Arc<Repository>, Problem> {
    let repo = server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .ok_or(app::Error::NotFound)?;
    let mut reader = principal.clone();
    reader.allow_public_reads();
    app::membership(server, &reader, &repo).await?;
    Ok(repo)
}

#[cfg(test)]
#[path = "hub_tests.rs"]
mod tests;
