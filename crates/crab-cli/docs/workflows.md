# Serverless Git workflows

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Clone and hydrate

### Lazy clone

Hydration replaces a pointer in your working tree with verified file bytes.
On a direct storage remote, cloning downloads Git history while large files
can stay as pointers.

```text
              crab hydrate
    pointer ───────────────→ full file
       ↑                         │
       └──── crab dehydrate ─────┘
             clean files only
```

From the parent directory, replace the example remote and choose patterns
that match your files.

~~~bash
crab clone crab://my-bucket/my-project
cd my-project

# Inspect pointer/hydration state.
crab storage status

# Materialize only what this workspace needs.
crab hydrate '*.safetensors'
crab hydrate 'datasets/validation/**'
~~~

Hydrate everything when the job needs a complete working tree:

~~~bash
crab hydrate --all
~~~

Hydration can also use a newline-delimited manifest, a manifest stored in a
Git ref, or a named profile in `crab.toml`:

~~~bash
crab hydrate --manifest .crab/manifests/ci.txt
git ls-files '*.rs' | crab hydrate --manifest -
crab hydrate --profile=ci
~~~

### Reclaim disk space

`crab dehydrate` replaces clean, verified full files with their pointer
blobs. It never replaces a dirty file with a stale pointer:

~~~bash
crab dehydrate '*.safetensors'
crab dehydrate --all

# Explicitly include protected profile files when reclaiming all space.
crab dehydrate --all --ignore-profiles
~~~

### Fill the cache without changing the checkout

Use `crab fetch` to cache matching content for later hydration.

~~~bash
crab fetch --include '*.safetensors'
crab storage cache stats
~~~

Only run `crab storage cache clean` when you want to remove cached data.

Lazy checkout is a Crab pointer-materialization feature, not Git partial
clone. The wrapper does not request `--filter=blob:none`; ordinary Git may use
the proof-gated protocol-v2 profile described in Current limitations.

## Daily workflow

| Task | Command |
| --- | --- |
| Check hydration and tracking state | `crab storage status` |
| Explain one file's state | `crab why path/to/file` |
| List tracked files and hashes | `crab ls-files` |
| Add files through the parallel Crab path | `crab add <patterns>` |
| Commit and push in one step | `crab ship -m "message"` |
| Push an existing commit | `crab push` |
| Pull from the fetch remote and apply its checkout policy | `crab pull` |
| Fetch hosted refs or prewarm direct storage | `crab fetch` |
| Cache selected content at HEAD without checkout changes | `crab fetch --include '*.bin'` |
| Materialize content | `crab hydrate <patterns>` |
| Free local disk | `crab dehydrate --all` |
| Compare files at two Git refs | `crab diff REF1 REF2` |
| Acquire advisory file locks | `crab lock path/to/file` |
| Diagnose local setup | `crab doctor` |

Crab also supports standard Git remotes alongside a Crab remote. For a
GitHub/GitLab code-review workflow, use [mirror mode](../../../crab/docs/guides/mirror-mode.md)
so code and pointer blobs go to the normal Git remote while large-file content
is uploaded to Crab storage first.

## Migrating an existing repository

There are two migration strategies:

### Adopt the current working tree

`crab adopt` converts selected files in the current tree into pointers and
stages their original content. This is the safer default because it does not
rewrite existing commits:

~~~bash
crab init --storage-provider s3 crab://my-bucket/my-project
crab adopt --dry-run
crab adopt --pattern '*.bin' --pattern '*.safetensors'
git diff --cached
crab ship -m "Adopt large files into Crab"
~~~

### Rewrite history

`crab migrate import` can convert large files in history, while
`crab migrate export` can convert pointers back to full blobs. History
rewriting changes every affected commit and requires coordination, a backup,
and a force push. Use `--dry-run` first and read
[the migration guide](../../../crab/docs/guides/migrate.md) before proceeding.

## Project configuration

`crab.toml` is the repository-committed project configuration. It tells
collaborators which Crab remote and storage provider to use and can declare
tracking and hydration policy:

~~~toml
[remote]
url = "crab://my-bucket/my-project"

[auth]
storage_provider = "s3"

[track]
patterns = ["*.safetensors", "*.bin", "datasets/**"]

[hydrate]
default = "lazy"
auto_patterns = ["README*", "*.toml", "src/**/*.rs"]
~~~

The local `.crab/local.toml` stores machine-specific settings such as an AWS
profile selector, cache paths, and operational tuning. It should not be
committed. Staging, caches, journals, and locks live elsewhere under `.crab/`;
staging may contain unpublished data and is not a disposable cache.

Useful configuration commands:

~~~bash
crab config get auth.storage_provider
crab config set auth.storage_provider gcs
crab config set auth.aws_profile ml-team
crab config set checkout.lazy true
crab config set hydrate.include '*.safetensors'
~~~

For teams that want named hydration sets, add them to `crab.toml`:

~~~toml
version = 1

[prefetch.profiles.always]
paths = ["README.md", "*.toml", "src/**/*.rs"]

[prefetch.profiles.ci]
paths = ["tests/fixtures/**", "scripts/**"]
~~~

See [Project Configuration](../../../crab/docs/guides/project-config.md) for the full
schema and precedence rules.

## Advanced capabilities

The core Git/file workflow is the recommended starting point. The same CLI
also includes:

- **Selective download:** `crab download` (also available as `crab get`)
  retrieves selected paths without cloning a full working tree.
- **Object-store maintenance:** `crab gc`, `crab fsck`, `crab compact`,
  `crab repack`, `crab prune`, `crab optimize`, `crab tier`, and
  `crab metadb` inspect and maintain remote data, indexes, caches, and
  lifecycle policies. Use destructive maintenance commands only with an
  explicitly scoped repository and a reviewed dry run where available.
- **Workflow execution:** `crab data run`, `crab repro`, `crab stage`,
  `crab exp`, `crab queue`, `crab params`, `crab metrics`, and
  `crab plots` provide content-addressed stages, experiments, metrics,
  parameters, plots, and queues. Fresh configurations enable the workflow
  layer; set `[workflow] enabled = false` for an explicit opt-out.
- **Git LFS interoperability:** `crab lfs` provides compatibility and
  conversion commands for repositories that already use Git LFS.
- **Virtual filesystems:** `crab mount` and `crab unmount` expose a
  repository through on-demand reads, using the available NFS or FUSE backend.
  Mount support is platform-dependent and requires its operating-system
  prerequisites.
- **Recovery and release metadata:** `crab recover`, `crab data release`, and
  `crab audit` support verified repair plans, dataset release manifests, and
  local audit records.

Detailed command documentation is available in the
[CLI reference](https://crab.build/docs/cli/reference) and in
`crab/docs/guides/`.

## Automation and structured output

Human-readable output is the default. Automation can opt into:

~~~bash
crab storage status --json
crab hydrate --jsonl
crab push --json
crab doctor --json
~~~

`--json` emits one result envelope. `--jsonl` emits newline-delimited
progress events followed by a terminal result event. Successful envelopes
contain `schema`, `version`, `timestamp`, and `data`; failures contain
an `error` object with a stable `CRAB-E####` code, category, retryability,
and source chain.

Useful diagnostics for CI and bug reports:

~~~bash
crab env --json
crab doctor --json
crab errors
crab logs list
~~~

Do not include credential values or token-cache contents in bug reports.

## Reliability and storage safety

Crab's storage pipeline is designed around a few important boundaries:

- **Content verification:** file and chunk identities are hash-checked during
  staging, upload, cache reads, and reconstruction.
- **Immutable before mutable:** xorbs, shards, indexes, and Git packs are
  prepared before the manifest/ref commit is attempted.
- **Compare-and-swap refs:** concurrent writers are serialized through
  conditional updates rather than last-writer-wins mutation.
- **Local staging lifecycle:** staged chunks bridge `git add` and push;
  successful pushes retire staging entries and warm the local xorb cache.
- **Explicit maintenance:** `fsck`, `doctor`, `stat`, `du`, and
  `crab errors <code>` expose health and failure information instead of
  hiding it behind generic messages.

Garbage collection and cleanup can remove unreferenced remote data. Always
verify the repository scope and retention window before running them, especially
when a bucket contains more than one logical repository.

## Current limitations

The following behaviors are intentional and should be considered when
designing integrations:

- The current development-line helper implements proof-gated Git wire
  protocol v2 fetch, including `blob:none` partial clone, when the remote has
  current locator and visibility coverage. RustFS qualification is green;
  provider and released-artifact qualification remain before this becomes a
  released support claim. Git owns promisor configuration and pack sidecars;
  missing proof fails closed rather than silently fetching a full filtered
  clone.
- Stateful `connect` and receive-pack takeover are unsupported. The helper's
  terminal `stateless-connect git-upload-pack` profile is the local fetch path.
- Depth-based shallow operations are supported, but date-based and
  ref-exclusion shallow selectors are rejected explicitly.
- The `crab clone` wrapper's lazy checkout fetches Git history and packs; it
  only defers Crab-managed file payloads. Direct Git `--filter=blob:none` is
  the separate Git partial-clone path.
- FUSE and NFS mounting depend on the target operating system and build
  features. The regular CLI and direct object-storage workflow do not require a
  mount.
- Advanced replication, cache-service, and lifecycle commands
  require additional service or cloud infrastructure beyond a direct bucket.

The [Git integration architecture guide](../../../crab/docs/architecture/git-integration.md)
contains the detailed capability matrix and evidence boundaries.
