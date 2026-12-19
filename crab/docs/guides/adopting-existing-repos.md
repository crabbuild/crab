# Adopting Existing Repositories

If your repository already has large files committed directly in git, `crab adopt`
converts them to Crab pointer blobs without requiring a full history rewrite.

## The Problem

Suppose earlier commits contain 5 GB of models. Adopting the current
files lets new versions use Crab storage. Old commits still contain the
original Git blobs, so a full clone can still download that history.

## The Solution: `crab adopt`

```text
Before     commit A (full file) → commit B (full file)
After      A → B → new commit (pointer)
                                 └─ file data staged for push
```

Use [history migration](migrate.md) only if you need to replace earlier
blobs and can coordinate a rewrite with collaborators.

## Migration Flow

### Step 1: Preview (dry-run)

```bash
crab adopt --dry-run
```

Output:
```text
Would convert 12 files (4.7 GB total):

PATH                              SIZE      EXT
models/bert-large.safetensors     1.3 GB    .safetensors
models/gpt2-medium.bin            1.1 GB    .bin
datasets/train.parquet            890 MB    .parquet
datasets/eval.parquet             650 MB    .parquet
assets/texture-pack.zip           420 MB    .zip
...

Would convert 12 files (4.7 GB total)
```

This shows exactly what would be converted without modifying anything.

### Step 2: Adopt

```bash
crab adopt
```

This:
1. Scans the working tree for files matching tracked patterns
2. Chunks each file using CDC (content-defined chunking)
3. Stages chunks to the local staging area
4. Replaces file content with pointer blobs (~128 bytes each)
5. Updates `.gitattributes` with new tracking patterns
6. Stages all changes for commit (but does NOT commit)

### Step 3: Review and Ship

```bash
# Review what changed
git diff --cached

# Commit and push
crab ship -m "adopt large files into crab"
```

## Pattern Resolution

`crab adopt` determines which files to convert using this priority:

1. **Explicit `--pattern` flags**: `crab adopt --pattern "*.bin" --pattern "datasets/**"`
2. **`crab.toml` `[track]` section**: if no flags provided, reads patterns from config
3. **Auto-detection**: if no config either, scans for files >1 MiB and well-known binary extensions

## HEAD-Only Mode (Default)

The default mode only affects the current working tree and the next commit.
Historical commits retain the original large blobs.

**Pros:**
- Safe — no history rewriting, no force-push
- Fast — only processes current files
- Non-disruptive — collaborators don't need to re-clone
- Reversible — `git checkout -- .` undoes it before committing

**Cons:**
- `.git` directory retains historical large blobs (still bloated)
- `git clone` still downloads historical blobs (slow first clone)
- Only new commits benefit from Crab's deduplication

**When to use:** Most cases. Especially when the repo is shared and you can't
force-push, or when historical bloat is acceptable.

## History-Rewrite Mode

For repos where you need to eliminate historical bloat entirely:

```bash
crab adopt --rewrite-history --force
```

**Requirements:**
- `--force` flag is mandatory (safety gate)
- Working tree must be clean (no uncommitted changes)
- The repository needs a writable `.crab/staging` directory; no external
  history-rewrite tool is required

**What it does:**
1. Streams all refs through Git's built-in fast-export/fast-import engine
2. Replaces only matching paths with verified pointer blobs (shared Git blobs
   referenced by an unselected path are rewritten inline only for the selected
   path)
3. Stages every converted version as deduplicated xorbs/shards
4. Produces a new history where selected large files were never committed inline

**After rewriting:**
```bash
git push --force-with-lease origin main
```

**Pros:**
- Eliminates historical bloat completely
- Future clones are fast (only pointer blobs in history)
- Full deduplication across all historical versions

**Cons:**
- Rewrites shared history — all collaborators must re-clone or `git fetch --all && git reset --hard origin/main`
- Requires a force push to the remote
- Cannot be undone once pushed

**When to use:** Only for repos where you control all collaborators and can
coordinate a re-clone, or for repos that haven't been shared yet.

## Examples

### Adopt with explicit patterns

```bash
crab adopt --pattern "*.safetensors" --pattern "*.bin"
```

### Adopt using `crab.toml` patterns

```bash
# crab.toml has [track] patterns = ["*.bin", "datasets/**"]
crab adopt
```

### Adopt with auto-detection

```bash
# No patterns specified, no crab.toml — scans for large files
crab adopt
```

### Dry-run with JSON output

```bash
crab adopt --dry-run --json
```

### Parallel processing

```bash
crab adopt -j 16  # use 16 threads for chunking
```

## Complete Migration Workflow

For a team migrating an existing repo to Crab:

```bash
# 1. Ensure the repository has a writable Crab staging directory
crab init crab://my-bucket/my-repo

# 2. Preview what would be adopted
crab adopt --dry-run

# 3. Adopt large files (HEAD-only, safe)
crab adopt

# 4. Review staged changes
git diff --cached --stat

# 5. Ship the conversion
crab ship -m "migrate large files to crab"

# 6. Tell collaborators to re-init
# They run: crab init (reads crab.toml, sets up filter)
```

## Related

- [Project Configuration](project-config.md) — `[track]` patterns used by adopt
- [Getting Started](getting-started.md) — basic setup flow
- [`crab init`](init.md) — initialize before adopting
- [`crab ship`](ship.md) — commit after adopting
