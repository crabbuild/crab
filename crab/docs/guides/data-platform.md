# Pin inputs for a data pipeline

Record the exact commit before running a job. A branch such as `main` can
move between runs. Your table engine still owns transactions and query planning.

## Pinned Inputs and Lineage

From the Git worktree, replace `tables/events` with the dataset directory.
The example prints an inventory. Store it with the job record outside
the worktree.

```sh
rev=$(git rev-parse HEAD)
crab data list tables/events --recursive --rev "$rev" --json
```

Check `data.entries` for the expected files and sizes.

Keep the repository URL without credentials, commit ID, selected paths
and output revision with the job ID. Check out that commit in a clean
worktree before replaying the job.

```text
Commit + paths → inventory → materialize selected inputs → run job
                                                             ↓
                                       save inputs and output revision
```

## Catalog Export

Use the JSON inventory for [tracked data](../design/data-commands.md).
A table catalog also needs engine-specific information such as dataset
labels and schema. Record those separately with the run.

## Operations

- Inspect imported sources with `crab data status --json`. An unchecked
  source has no freshness guarantee.
- Use [prefetch profiles](prefetch.md) to limit which files a worker hydrates.
- Retain the inventory, workflow logs and output references together.
