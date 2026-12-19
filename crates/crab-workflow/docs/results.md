# Experiment metadata and Results

[Back to crab-workflow](../README.md)

```text
Experiment ID → select stored metadata
Metadata ref  → expected canonical hash
                      ↓
           Check both before using the run
```

## Experiment metadata identity

Remote metadata has two identities: the experiment ID selects the object, and
its metadata ref records the canonical JSON hash. `read_experiment_metadata`
checks both before returning a value. Readers that already decoded metadata can
call `ExperimentMetadata::verify_identity` with the requested ID and ref hash.

An ID or hash mismatch returns `WorkflowError::CorruptObject`. Whitespace and
JSON object ordering do not change the canonical hash.

Use `ExperimentMetadata::from_json` to check the supported schema and requested
ID while preserving JSON decoding errors. Remote reads additionally call
`verify_identity` to check the ref hash. These checks do not make two storage
reads atomic.

`collect_local_workflow_live_set` fails if metadata enumeration, reading, or
validation fails. A caller must handle that error before making deletion
choices; an incomplete set is never returned as a successful result.

## Results schema generation

Retained chart normalization shares a 2,000-point display budget across selected
series. Sampling preserves extrema/endpoints, original row ordinals and absence
transitions; plots needing all rows for transformations/aggregation refuse
oversized samples. Different captured template bytes cannot silently share an
overlay.

The parser retains tagged CLI string-row serialization while keeping
nonserialized absence witnesses for numeric chart axes and missing-value gaps.
The shared template owner expands every selected y column into a distinct
run/metric series while preserving authored columns for calculations.

It fills
DVC scalar, object and array anchors with their JSON types, keeps files sharing
a DVC plot ID distinct, and uses numeric x/categorical y for horizontal bars.
Literal field punctuation is escaped; private encoding aliases protect literal
backslashes from Vega-Lite 5 flattening without replacing source columns.

Native, browser and offline cursor listeners consume the same runtime signal.

### Preserve chart semantics

Built-in confusion matrices count all observations in the shared owner before
rendering. They retain only distinct class-pair counts per run/metric between
source reads; the 2,000-cell limit applies to the expanded class grid rather than
input row count.

Numeric display identities avoid Vega's string-key collisions;
labels retain missing-versus-literal distinctions and numeric ordering. The
shared Chart.reduction contract distinguishes `counted` from `sampled` results.
Authored templates retain their transformations and still refuse oversized
inputs when sampling would change their statistics.

Tagged CLI JSON string rows
remain complete; Vega/HTML exports use the same exact-count owner.

Comparison reads cache each evidence body or its source-preserving read error.
Missing, denied or corrupt primary or cross-file coordinate bytes produce
classified chart availability and recovery guidance while verified curves and
captured scalar rows remain visible.

Each revision's inputs are verified before
its observations enter an overlay; incompatible declarations or verified
template contents still refuse the chart.
A partial chart can have a specification; an entirely unavailable chart has none.

Provider diagnostics stay out of renderer data. Cancellation and read-admission
rejection still stop the whole operation, including a budget exhausted while
reading plot bytes.
Saving or publishing a report continues to verify its required evidence
closure; a partial view does not make unavailable bytes publishable.

### Record inputs and attempts

Reproduction retains input directory identities as closed trees, including empty
directories. The worktree owner replaces captured roots before restoring files,
so children deleted by a copied or checkpoint overlay cannot return from the
base commit. Capture bounds directories to 1,024 identities independently of the
existing file and byte budgets; incomplete trees make reproduction unavailable.

Results input witnesses come from resolved dependency hashes journaled before
execution or cache replay. The additive `stage_inputs` table leaves existing
schema-1 journal columns and readers intact; admission writes the stage hash and
input rows in one transaction.

Input locations preserve repository/wdir and
explicit producer keys. URL and absolute locations are omitted, with their
content digests retained; external digests are deduplicated. Results reads cap
the total input/output witness count and input location length before allocating
unbounded data.

Stage summaries select the final attempt. Failed attempts discard stale lockfile
outputs; cache replay has no observed execution duration unless the journal
records one. Input witnesses carry a nullable location and content hash. Output
witnesses retain required path, hash and size for artifact promotion. Neither
admission nor Results changes cache publication or experiment cache ownership.

### Export and migrate the schema

The opt-in `schema` feature derives JSON Schema for the Results DTOs and plot
configuration. The CLI enables it for its structured Results payload schema;
SDK and workflow defaults remain unchanged. Regenerate with the existing
`crates/crab-cli/tests/generate_schemas.rs` test and check with `schema_drift`. Client
TypeScript declarations remain generated by the Results owner tests.

Explicit Results migration converts verified experiment v1 metadata through
`ResultSnapshot::try_from(&metadata)`. `ResultOrigin::ExperimentMetadata` retains
recorded values without inventing execution or workspace evidence. The CLI owns
bounded legacy-file admission; ordinary readers accept only canonical Results.
`LocalResults::install_if_absent` uses the existing immutable writer to preserve
current captures. Invalid existing roots are errors, not a repair fallback.
