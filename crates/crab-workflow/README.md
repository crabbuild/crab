# crab-workflow

Crab reads `crab.yaml`, connects each stage to the files it needs,
and decides which stages can run or reuse cached outputs.

## Follow a dataset through the graph

In this example, training and forecasting share an input. Evaluation also
needs the model. Follow the [graph builder](src/graph.rs) and the
[dependency tests](src/graph_tests.rs) to see how paths determine order.

![Training and forecasting both read the prepared dataset. Evaluation must wait for a trained model.](../../diagram/crab-workflow/stages.svg)

The parser rejects unknown keys and invalid stage names early. `Graph::build`
rejects duplicate outputs, undefined explicit stage outputs, and cycles before
anything executes. Lockfiles use schema version 1 and the `crab.stage.v1`
hash algorithm, save atomically, and preserve deterministic stage/input
resolution. Status helpers expose stable exit codes for scripts.

Feature gates keep optional integrations narrow: `watch` adds filesystem
watching, `gix-facade` adds the Git facade, `testing` exposes test helpers, and
`crash-injection` enables failure testing.

| Task | Guide |
| --- | --- |
| Check input digests, retries or scheduler ownership | [Stage execution](docs/execution.md) |
| Verify a run or update the Results schema | [Experiment metadata and Results](docs/results.md) |

## Usage

Parse a workflow and inspect its execution order:

```rust
use crab_workflow::{Graph, parse_yaml};

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let workflow = parse_yaml(
        r#"
stages:
  prepare:
    cmd: "python prepare.py"
    outs: ["data/prepared.txt"]
  train:
    cmd: "python train.py"
    deps: ["data/prepared.txt"]
    outs: ["model.bin"]
"#,
    )?;

    let graph = Graph::build(&workflow.stages)?;
    assert_eq!(graph.toposort().len(), 2);
    Ok(())
}
```

### Who runs the graph

Use `crab-workflow` for parsing, planning, hashing, and state contracts. The
product command owns user-facing repository discovery and chooses when to
invoke the executor, scheduler, or status renderer.

The SDK's optional `results` feature re-exports workflow result contracts and
readers. This library is part of the SDK's package closure; external consumers
verify those exports against the packaged crates without workspace paths.

### Read structured output

For `crab data run --json` and `--jsonl`, stdout contains only structured results
and events. Child stdout and stderr stream to the CLI's stderr; stage log files,
stderr failure tails, and declared stdout capture are preserved independently.
JSONL stage events flush immediately so consumers can show progress during a run.

### Resolve working directories

Stage `wdir` is relative to the repository root, including in recursively
loaded workflow files. Local path dependencies and declared outputs resolve
against that working directory; without `wdir`, recursive discovery resolves
paths against the YAML file's directory.

Graph ownership uses those same physical
paths, so producers in different working directories can use the same local
filename. Explicit `stage_out.out` identifies the repository-relative artifact
(including the producer's `wdir`); it is independent of the consumer's directory.

Within a nested file, discovery prefixes local `stage_out` names and adds the
YAML directory to outputs only when the producer has no explicit `wdir`.

### Restore a cache hit

Cached artifact paths are repository-relative and already include stage `wdir`.
The product materializer resolves them against the invocation repository, so
experiment worktrees do not publish cache hits into the caller’s directory.

## Boundaries

- [`crab-types`](../crab-types/README.md) owns shared stage hashes and
  cross-crate serialized contracts.
- [`crab-storage`](../crab-storage/README.md) owns remote object access; the
  workflow cache uses it but does not redefine storage semantics.
- [`crab-git`](../crab-git/README.md) supplies Git object/ref mechanics; this
  crate owns stage dependency semantics and execution state.
