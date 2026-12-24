# Workflow checkpoint contract

| Output setting | What survives |
| --- | --- |
| `persist: true` | The working output survives pre-execution cleanup. |
| `checkpoint: true` | An acknowledged snapshot retains its parent, sequence, metrics and resume state. |

Only cached local file and directory outputs can be checkpoints. The
field participates in the `crab.stage.v3` stage hash. Run the stage with
`crab exp run`. Both `crab data run` and `crab repro` return
`workflow_checkpoint_requires_exp_run`.

## Acknowledge a checkpoint

```mermaid
sequenceDiagram
    participant T as Stage
    participant S as Supervisor
    T->>S: Publish checkpoint request atomically
    S->>S: Validate and record the checkpoint
    S-->>T: Authenticated acknowledgement
```

The stage-facing control entry point is the hidden `crab data workflow checkpoint`
command. An experiment supervisor supplies a private control directory, run
and stage identities, and a one-shot token through inherited environment
variables.

The command writes an atomically renamed, canonical JSON request
and waits for a keyed-Blake3 authenticated acknowledgement. Identity and
tokens are not accepted as command arguments, are excluded from hashes and
logs, and control files are removed after acknowledgement or timeout.

The versioned CheckpointRecord contains the experiment and stage, sequence,
parent, stage hash, output identities, metrics, terminal flag, and resumable
flag. A lineage can be selected by checkpoint ID or sequence; an ambiguous
selector is an error. Parent links and monotonic sequence numbers are checked
before an acknowledgement is accepted. GC protects every record reachable
from a retained experiment reference.

## Resume from a retained point

`crab exp run --resume <experiment>` creates a new experiment worktree but
first copies and validates the source checkpoint objects and lineage. The
latest resumable point is then applied to the new worktree. New records append
to that forked lineage, retaining the source lineage identity so parent links
and immutable objects remain continuous across the resume boundary.

Reset stages its decision and updated lineages in a private sibling tree before
publishing them together. Metadata file replacement rejects directory targets on
every platform, leaving the original checkpoint state intact when staging fails.

The current implementation includes the validated field, hash participation,
record contract, lineage checks, authenticated stage control boundary, local
supervision, selectors, reset/resume handling, and checkpoint object
validation during push/pull. A release claim still requires retained
clean-clone E2E evidence for remote publication, `exp show/apply/reset`,
resume, metrics, and GC reachability; without that evidence the operations
remain implementation-level rather than release-qualified.
