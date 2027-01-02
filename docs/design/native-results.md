# Native Results

Use Crab Desktop to compare captured experiments or open an immutable HTML
export in a browser. Desktop works without a server or external tracker.
The Git web UI has no Results tab.

![The queue reports current status. Comparisons use run evidence pinned by its snapshot digest.](../../diagram/crab-workflow/results.svg)

[crab-workflow](../../crates/crab-workflow/docs/results.md) owns the
schema, validation, scalar identities, comparisons, plots and storage.
The CLI, desktop and optional repository server apply their own execution
and authorization rules.

## Identity and lifetime

Every new experiment captures a schema-1 result snapshot. Scalar fields retain
their file and escaped JSON pointer, with missing/invalid/unavailable values
distinct from zero and null. A snapshot records observed values, source metadata
digest, input witnesses, resolved parameters, stage outcomes and content-addressed
evidence. Current labels and queue status are live projections.

Scalar capture marks integers outside JavaScript's exact range as unsupported;
the original metric/parameter bytes remain retained. Snapshot and inline-chart
validation reject unsafe wire integers, including output sizes and stage durations,
so consumers never silently round an admitted value. The CLI's structured
`workflow.results` schema derives from its typed payload and workflow-owned DTOs.

Objects live under `workflow/results/objects/<blake3>`, run snapshots under
`workflow/results/runs/<experiment-id>/<blake3>.json`. A discovery pointer under
`refs/crab/results/<experiment-id>` selects the sealed snapshot. These are object
store control records, not advertised Git refs. Readers pin the digest for the
whole operation, and never substitute a current workspace file for missing
historical evidence.

Reports freeze a comparison, selected values, plot configuration, frozen chart specifications, renderer identity, and required
rendering evidence. Their manifest digest identifies
`workflow/results/reports/<blake3>.json`; an independent immutable root lives
under `refs/crab/results-reports/<blake3>`. They survive source experiment rename,
reset, removal and force publication. Render-required bodies are independent of
the mutable experiment namespace. External model/checkpoint links do not promise
reproduction or retention without the necessary retained evidence.

Publication uploads verified bodies before publishing a root under existing
writer admission. Pull verifies bodies and manifests before atomically installing
the local discovery pointer/report. Interrupted transfers leave reusable
immutable bodies, never an acknowledged incomplete result. No general Results
GC or automatic retention duration is introduced. Active maintenance exclusion
and explicit removal behavior require regression proof before release.

Results CLI transfers currently use direct repository storage. The shared CLI
repository-store constructor classifies installed managed authorities before
selecting direct credentials; unsupported managed operations and malformed
profiles fail explicitly. This also covers workflow/artifact/status/cache and
experiment writes.

Bucket-level construction and the existing managed-read
resolver retain their separate contracts. Managed Results reads through granted
SDK stores require real service qualification; direct-storage proof does not
establish that capability.

## Capture and reproduction

Input capture happens after checkout, parameter composition, copied-path overlays
and checkpoint application, before commands execute. Observed metrics/plots and
bounded logs are captured before temporary worktree cleanup for immediate and
queued experiments, including failed runs. Failed evidence does not manufacture
an applicable success workspace.

Manual `exp save` creates a `saved` result from its owned workspace snapshot.
Declared metrics, parameters, plots and outputs are observations at
save time. Those parameter values are not proven execution inputs. Saved results
contain no stage attempts, borrowed logs, checkpoints or reproduction specification.
Apply and branch creation use the saved workspace; artifact promotion still
requires successful execution evidence.

For manual saves, declared templates resolve through the authoring repository's
render resources, including `.crab/plots`; other observations still read the
owned saved copy. Only referenced regular template files are retained, under
immutable content names. Within private `.crab` state, only the `plots` subtree
is eligible; Git-private paths are excluded. Canonical resource paths prevent
traversal from bypassing this boundary.

The Apply tree still excludes private
state. Execution and reproduction continue resolving templates in their isolated
recorded tree, without consulting the current authoring workspace.
Resolved custom templates that exceed capture budgets or cannot be read keep an
explicit unavailable identity; a same-name built-in cannot replace their semantics.

Captured scalar values remain available when the chart cannot be rendered.
The shared capture owner's `capture_issues` name the declared template and failed
constraint, then direct the user to correct it before saving a new observation
with `crab exp save` or running another experiment.

Desktop RunDetails render that same message. The selectable unavailable-template attachment retains
the complete original technical diagnostic in `reason`. Shared `NotCaptured`
chart guidance also requires a new save/run: refreshing cannot repair evidence
never retained in an immutable snapshot.

Selected-result workspace actions prepare an owned copy before touching the
destination. They verify retained final observations and admitted output witnesses
against the selected digest, using the executor's file/directory hash semantics.
For manual saves, parameter and workflow observations also describe the restored
bytes.

Preview, Apply and branch creation share this guard. Destination preflight
rejects directory symlinks before deletions or writes; file restoration streams
through atomic sidecars. Checkpoint restoration retains its separate verified
payload owner and does not depend on a terminal workspace snapshot.

Desktop JSON command failures consume the CLI's structured error envelope and
preserve its code, details and source chain. Process failures before envelope
emission retain process diagnostics. Cache inspection keeps its separate partial
report policy. A refused Apply/Resume preview states that workspace files were
not changed, keeps diagnostics expandable, and explains how to try the action
again after recovery. **Refresh view** only refreshes Results reads.

Per-attempt input identities use the executor's admitted hashes, recorded
atomically with its resolved stage hash before execution or cache replay. They
include directory and produced data rather than rehashing mutable files after
execution. External locations are omitted from publishable input witnesses;
their content digests remain usable for comparison.

Outputs keep their path,
hash and byte size for promotion verification. Stage summaries use the final
attempt, discard stale outputs after failure, and leave duration unavailable
when the current attempt has no observed execution timing.

Reproduction restores the source commit and retained input overlays through the
existing worktree owner. Planner-owned output classification distinguishes source
inputs from data regenerated by selected upstream stages, including directory
outputs and working directories. Unselected, frozen, conditional or persistent
producers leave their existing dependency bytes in the required input closure.

Explicit copied-path overlays and restored checkpoint outputs/metrics are also
initial inputs, even when selected stages own their output paths. The runner
passes those materialized paths to capture; later reproductions retain the same
initial bytes rather than substituting the base commit's files. Repeated paths
share the existing capture budgets.

This uses the existing input attachments.
`ReproductionSpec.directories` retains the traversed closed trees, including
empty directories. Capture bounds these to 1,024 sorted unique identities.
Restoration validates paths and file ancestry, replaces captured roots in its
owned temporary checkout, then recreates directories and verifies/writes files.
Base-checkout file modes are collected before replacement.

Directory children absent from the captured tree cannot reappear from the source commit, and replay
descendants retain the same directory closure.
Declared runtime identity must match; unretained inherited
environments, shell runtime dependencies, external input bytes or local execution
configuration make exact reproduction explicitly unavailable.

Credentials and entire inherited environments/local configuration are not result payloads.
Ordinary execution/resume behavior remains unchanged. Resume states the actual
checkpoint and base commit; current HEAD with old parameters is not historical
reproduction. Artifact promotion remains the existing immutable-version CAS
operation, distinct from creating a Git branch from an experiment.

Reproduced runs retain the immediate source run ID and immutable result digest
in `reproduction.source_result`. Captured run identities expose this relation;
reports freeze it independently of later source names or metadata. Original runs
have no source-result relation. A comment-only or empty local-settings document
does not change execution and permits reproduction; nonempty private settings
remain excluded from evidence and make exact reproduction unavailable.

## Explicit metadata migration

`crab results migrate <id>...` or `crab results migrate --all` explicitly converts
supported v1 experiment metadata into canonical metadata-only Results. The
existing `ExperimentMetadata::from_json` owner verifies schema and requested ID;
its v1 contract remains unchanged from `origin/main` and is present in tagged
`v2.0.0-alpha.1`.

No release tag owns the new Results module. Its snapshot/catalog
DTOs, SDK reexports, generated client declarations and structured CLI schema
require `ResultOrigin`; retired Results shapes have no default origin, fallback
decoder or on-demand projection.

The pure workflow-owned conversion preserves recorded metrics, reported terminal
status (`success`, `failed`, `saved`), base commit, name, timestamps and canonical
source-metadata digest. `ResultOrigin::ExperimentMetadata` forbids parameters,
stages, attachments, plots and reproduction.

Current files, current parameters,
metadata parameter overrides and saved CLI arguments cannot supply those missing
facts. Reported success does not prove execution completion; imported `saved`
metadata does not establish a captured workspace. Original metric/plot/artifact
bytes, resolved inputs, logs and replay commands are not manufactured.

Scalar deltas remain recorded observations. Dataset/split/evaluator claims still
require a retained input witness; fabricated matching hashes are rejected before
comparison. Imported candidates or baselines never acquire improvement coloring.
Scalar-field-count overflow refuses migration rather than truncating observations,
because imports have no retained original metric files for omitted fields.

The CLI preflights all selected sources before installing roots: regular files,
8 MiB documents, at most 10,000 IDs and a 256 MiB source-plus-sealed batch.
`LocalResults::install_if_absent` preserves and verifies an existing canonical
capture, is idempotent for an existing valid selection and refuses corrupt roots
or bodies.

Installation uses the existing immutable writer and tempfile 3.27's
`persist_noclobber`: a concurrent root is never overwritten. This is create-only
publication, not a claim of universal filesystem atomicity or a transactional
multi-root batch; interrupted installations can be retried.

Both catalogs mark reported status as imported. Shared action policy and CLI
digest guards deny Apply, branch, Resume, Reproduce and artifact promotion from
metadata-only Results. The tagged experiment commands' existing no-digest owned
workspace path remains separate and unchanged. Publishing recorded observations
and inspecting immutable reports do not add execution evidence.

Shared visible guidance leads with the absent capture and the need to run or save a new
experiment in working/immutable and local/remote contexts; contextual report
and local-worktree restrictions follow. Desktop button tooltips give that same
per-action reason priority. Cold report retrieval retains imported origin and
scalars independently of the source metadata and entire prior local Results cache.

## Comparisons and clients

The native Results tab uses the full Data Workflows canvas; the workflow-file
list returns in Editor, Status and Queue. Metrics and plots precede the selected
run's evidence inspector, with synchronized curves first. Wide layouts pair
charts; narrower layouts stack them. Comparison notes open from metric info controls.

Action eligibility, complete identities and range guidance use inline disclosures;
imported provenance remains visible. Status icons supplement text, and compact
zoom controls retain explicit accessible names. Column selection uses the shared
portalled popover, so it remains usable inside the scrolling workspace.

Read lifetimes use native repository/session IDs. Display metadata and capability
refreshes preserve the comparison's controls and keyboard focus; an actual scope
change still cancels and revalidates reads. Capabilities remain live.
Queue fetches apply only their latest request's rows/loading, so an older mount
reply cannot hide a newly enqueued experiment. Effect cleanup invalidates prior
queue reads.

Default SVG guide paint inherits the current viewer foreground, independently
of result reads. Light/dark transitions repaint titles, ticks, axes and legend
labels without rebuilding focused controls or changing saved ranges. Authored
guide configuration overrides these weak defaults; ordinary theme changes keep
authored data-series colors. The same renderer source supplies desktop and bundled offline
views.

Absolute delta is candidate minus baseline. Relative delta divides by the
baseline's absolute value and is unavailable for zero. Improvement coloring
requires declared minimize/maximize direction and equal dataset/split/evaluator
identity. Unknown provenance stays unknown; a numerical difference does not
establish significance.

Column selections distinguish automatic discovery (`null`) from an explicitly
empty selection (`[]`) in both queries and comparison specifications. Picker
changes update the query and comparison together; hiding the final metric does
not restore the default metric set. Saved reports freeze this selection and the
dataset/split/evaluator identities, which remain inspectable as read-only fields.

### Rebuild a verified catalog

Queries rebuild a verified catalog from canonical objects, then filter and sort
before bounded pagination with stable ID tie-breaking. Scans stop explicitly at
10,000 roots or 256 MiB of manifests; remote reads have 16-way concurrency and
remain subject to the SDK/HTTP admission budget. No competing index authority is
introduced.

Cursors bind catalog generation and query. Initial limits are 200 rows/page,
32 selected scalar columns and 20 comparison runs/series. Curve overlays share
a 2,000-point display budget across all selected runs and y fields, with at most
2,000 points per series and a 2 MiB normalized response.

A full 20×2,000-point SVG
probe took 2.3s to initialize and 790ms to zoom; sharing the display budget keeps
adding runs from multiplying rendering and nearest-point hit-region cost.
Sampling preserves endpoints, extrema, original row ordinals and both sides of
missing intervals.

Missing/null values remain gaps; literal category text stays
text. `ChartReduction` distinguishes `sampled` from `counted`; desktop and
offline views use that shared contract for their notices. Sampled curves disclose
displayed versus retained point counts and keep source bytes. Summary metrics
always use captured values, not plotted samples.

Comparison reads cache verified plot bodies or their original shared read errors
for the operation. Each revision's primary data, optional cross-file `x_path`
coordinates and retained template verify before its observations enter the
chart. Missing, corrupt or denied evidence skips that revision with classified
recovery guidance.

Captured scalar rows, verified surviving curves and their
coordinate domain remain visible. Local and remote regressions cover missing
and corrupt primary/coordinate bodies; source-classified failures preserve their
original errors without exposing provider diagnostics in renderer data or adding
a public error enum/DTO shape.

A partially available chart can retain a specification; an entirely unavailable
chart has none. Missing, uncaptured, corrupt or denied retained templates skip
their revision before template identity or matrix-counting policy is selected.
Only admitted revisions choose the template and contribute observations; an
unavailable revision never borrows a verified revision's template.

Non-template declaration incompatibility, differing admitted template identities or bytes,
parse failures and unsafe statistical sampling still refuse the affected chart
visibly. Classified partial-template availability is covered; this does not
relax authored transform semantics or the existing comparison limits.

Both React clients clear the visible chart container on a specification change
and render into a host owned by that generation. A late renderer can finish only
in its detached host, so unavailable evidence cannot leave old SVG curves visible.

### Release chart resources

Vega finalization cancels timers, listeners and tooltips but does not remove SVG;
the clients own that DOM lifecycle. Immutable offline exports have no equivalent
comparison-update path. The existing empty chart-host tab stop is a nonmaterial
source-only blemish, not an approved interaction change or a new system rule.

Authored plot evaluation can fail on first render or after a template control is
used. Vega logs these failures even when `runAsync` resolves, so the shared
renderer observes its error logger without throwing from event dispatch.

It finalizes the failed view, disconnects its resize observer and clears partial
paint before rejecting the initial render or notifying the existing caller.
Desktop, immutable HTML and workspace metrics HTML show a plot-local
alert. Runtime failures direct the user to inspect the template and source data;
existing syntax diagnostics retain their dependency wording.

Failed views lose their bindings and chart export actions; React range controls
also disappear. Immutable HTML removes the failed view from linked cursor/range
dispatch. Healthy sibling charts, their controls, captured scalars, immutable
report identity and retained CSV/template evidence remain available. Reopening a
report renders its frozen specification again; a rendering failure never rewrites
the recorded observations or evidence.

Cancellation and typed read-admission rejection still stop the whole operation.
The reader uses `crab_storage::read_rejection`, including through I/O wrappers,
before considering a read failure partial chart availability. An exhausted plot
read budget must never become a successful comparison with an unavailable chart.
Report save/publication continues to verify its required evidence closure;
viewing partial data does not make unavailable bytes publishable.

Plots that require all rows for authored transformations or aggregation refuse
oversized input visibly instead of applying statistics to a sample. Bounded
transformed/compound plots retain their authored semantics and controls.

An overlay also refuses different retained template bytes under the same path.
The shared parser keeps tagged `v2.0.0-alpha.1` CLI JSON string rows unchanged;
nonserialized absence/ordinal witnesses drive chart normalization and travel
with cross-file x coordinates.

Retained templates emit a distinct series for every selected y field of every
run. Long rows keep the selected source columns under their authored keys, so
calculations can still compare columns. Template metadata uses unoccupied names
rather than replacing source columns.

Chart identity includes both the optional
plot ID and source path; a shared plot ID cannot collapse distinct source files.
DVC anchors insert typed JSON for data, encodings, grouping, tooltips, interaction
and dimensions. Unknown/unclosed anchors fail visibly; anchor-looking captured
values stay literal data.

### Field names and escaping

Literal dots, brackets and backslashes in field names remain source keys.
Encoding accessors escape punctuation and use private coordinate aliases where
Vega-Lite requires them. Ordinary axes and tooltips retain authored labels;
aggregate/bin/time-unit definitions retain statistical titles such as
`Mean of loss`. Horizontal bar templates keep numeric x and categorical y,
with offsets separating selected runs and fields within each category.

Built-in smoothed/minimal curves distinguish selected revisions. Built-in
`confusion` and `confusion_normalized` matrices count every retained observation
before browser rendering. The shared owner consumes each run's parsed rows into
weighted class-pair counts; every selected y field of every run remains a
separate series.

Raw matrices display those exact counts. Normalized matrices
divide each count by the sum across x for that y class within its own series,
with zero for an empty total. Aggregation and zero-cell imputation preserve the
series identity; statistics never pool runs or selected y fields.

Matrix keys use numeric class codes backed by typed normalized identities.
Numerically equal classes, including negative zero, group together and sort
numerically. Missing/null observations display as `(missing)` and remain distinct
from the literal string `"null"`; delimiter-bearing strings cannot collide as
class-pair keys.

Literal class/run labels, including `datum.value` and
`datum.label`, live in parameter values rather than expression text. Tooltips
name `X (<label>)` and `Y (<label>)` separately from `count` and `normalized`,
including when a source dimension itself uses one of those statistic names.

The 2,000-cell bound applies to the expanded x-class × y-class × series grid,
including every selected y field and run, before Vega imputation. It does not
bound retained input observations.

Counted notices report all observations and
the observed class-pair count; imputed zero cells can make the rendered grid
larger than that pair count. Combinations within the observed class domains with
no rows receive zero-count cells. An oversized grid refuses visibly and keeps
retained source evidence; it is never sampled into different statistics.

Built-in facets use equal width/height. Only owned built-in matrix names select
this counting path: a retained authored override, even one named `confusion`,
keeps its own specification and the existing refusal when oversized transforms
cannot safely be sampled.

Exported chart viewports are named and keyboard focusable. Vega owns the inner
host's ARIA attributes; the surrounding viewport owns scrolling. Export controls
and headings stay outside the pan area, so inspecting an authored compound or
faceted layout does not move its controls out of view.

### Coordinate chart interactions

Simple retained line charts expose a coordinate identity over the authored x
definition and complete observed/authored domain. Compatible charts share cursor
and numeric range controls. The shared renderer derives one scalar cursor from
the owned single-field selection tuple; desktop and offline consumers
use it without depending on Vega-Lite's rewritten selection-object keys.
For simple encodings without authored configuration, the hidden hit layer groups
retained coordinates by x and uses a constant y; series retain all sampled marks
while zoom rebuilds one hit region per x. Authored channels and configuration
keep complete sample metadata and two-dimensional hit regions for tooltips.
ComparisonSpec.axes stores up to 32 finite ranges,
validated against chart domains when saving.

Runtime zoom uses Vega's domainRaw;
clearing it restores authored zero/nice/bindings. Reports freeze ranges into their
chart parameters. Report inspection keeps overrides only in memory; Reset
restores frozen ranges. Transformed, compound and categorical custom axes do not
acquire unproven numeric zoom semantics. Authored selections retain their unit
view and interaction signals without injected layers. Other template parameters
survive; conflicts with owned interaction names fail visibly.

Report transport/export retains metric/plot/image/template/workflow bodies and
optional logs. Inputs, model outputs and checkpoints remain immutable links with
explicit preview/download guidance, even if their bytes exist in a local cache.
Publishing a report still refuses content excluded by output push/remote policy.
HTTP publication uses the same retained-body policy; missing linked model/input
payloads do not prevent publication.

Working UI selections are validated repository-scoped SessionManager preferences.
Saved comparisons are reports recoverable from object storage. Session identities,
credentials and result payload caches are not preference state. Remote read-only
sessions can inspect evidence without a local YAML; writes require existing
writable-workspace capabilities. Actual bare remote sessions can open published
reports in this workspace; Publish report stays disabled without that capability.

Desktop Results lives inside Data Workflows, beside Editor, Status, and Queue.
Its tab remains reachable when workflow YAML is absent or invalid; Results has
no separate sidebar or activity-bar entry.

Retrieved reports lead with their title, run count and comparison when the local
catalog is empty. Comparison tables retain the run column during keyboard or
horizontal scrolling. Execution availability is explained in visible text.
Curve legends use concise, collision-checked run labels; full identities remain
available in run evidence.

Unit/layer charts fit the available panel width with
legends below. Authored facet and concatenated layouts keep their own geometry.
Categorical curve overlays use distinct dash patterns as well as color. Forced
colors use live system colors for chart labels and axes; dashed series and their
legend symbols remain distinguishable in monochrome.

Desktop and CLI HTML use bundled compatible Vega assets. Rendering uses the
expression interpreter and a restricted resource loader instead of weakening
host CSP or fetching datasets/scripts from a CDN. Dependencies, asset generation
and installed-CLI offline behavior must be verified before acceptance.

Offline table and attachment labels include the full run ID alongside optional
names. UUIDv7 time prefixes cannot identify neighboring runs, and duplicate names
must not make Download or Preview ownership ambiguous.
Report identities and frozen manifest text wrap within narrow viewports; tables
and authored compound/faceted charts retain their own internal scrolling.

### Desktop error handling

The desktop workspace lets operation-error text shrink and wrap long words while
**Refresh view** keeps its control width. Evidence-preview failures retain the
selected report and its frozen comparison; working-comparison plot notices remain
separate from the operation-error banner. Refresh view refreshes Results reads.
After transport recovers, reopening a retained attachment retries its actual
evidence read without replacing captured values.

The repository server's shared admission owner retains its 30-second response
budget, permits, cancellation and timeout response shape. The installed HTTP
dependency's safe-method contract selects “The read request timed out. Retry the
read.” for safe requests; mutations keep the existing possible-completed-write
warning.

Results has no separate timeout policy. Current-grant revalidation after
an evidence read can instead report temporarily unavailable repository permissions
with HTTP 503. Neither response discards the frozen report, scalar observations,
verified curves or previously retrieved evidence.

## Reproducing a comparison

The [Results lab](../../packages/web/public/examples/ml-results-lab/README.md)
runs classification and forecasting experiments with separate training,
validation, and test splits. It records dataset and evaluator hashes so you
can check whether the runs used comparable inputs. Use the
[Results guide](https://crab.build/docs/cli/workflow/results) to compare runs,
save a report, and export it for offline viewing.

The parser preserves auxiliary columns so a chart can use them without
creating a separate series for each column. JSON and YAML preserve typed
values. CSV and TSV normalize numbers and empty cells. Compound charts
define their own interactions. Saving and reopening a report must preserve
fractional values exactly for verification.

## Verification

The [qualification runner](../../scripts/qualify_results.py) exercises the
packaged client against an isolated S3-compatible fixture. The
[evidence verifier](../../scripts/verify_results_evidence.py) checks the
recorded results. Record the build, operating system, and provider for each run.
Pass the native executable to `--application` with its packaged resources in
place. The application digest covers the shell and all files under `dist` and
`dist-services`. The verifier checks the bundled CLI and agent separately.

- Compare the [packaged application](../../packages/desktop/tests/e2e/workflow-results.spec.ts)
  with CLI output for the same experiment IDs. Verify file bytes after
  apply, reproduction, and checkpoint resume.
- Restart the application and retrieve a published report in a fresh profile.
  Verify the baseline, selected columns, values, and attachments without
  relying on the original working tree.
- Check that a denied or expired session cannot read a report or its
  attachments. Keep unavailable data distinct from zero and missing values.
- Open exported HTML without network access and check the charts, images,
  and selected data. Verify keyboard navigation and focus after closing menus.

A historical packaged run timed out after 360 seconds during the restart
scenario. Later runs passed, but the cause was unresolved. Record launch,
window creation, application exit, and child termination separately when
investigating a recurrence.
