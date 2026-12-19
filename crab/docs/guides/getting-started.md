# Getting Started with Crab

For team hosting, start with [Crab Server](../../../crates/crab-server/README.md).
This walkthrough uses the independent CLI and your own storage bucket.
Replace the bucket and repository names with your own.

```text
New project          → initialize → set up tracking → preview → ship
Existing crab:// URL → clone → inspect pointers → hydrate files
Existing crab.toml   → initialize local drivers → check configuration
```

Provider adapters and release qualification are separate. RustFS is currently
development-qualified; Amazon S3, GCS, and Azure remain unqualified until an
exact-release real-service report passes the retained contract matrix. See
[Provider Qualification](provider-qualification.md) before a release
deployment.

## Prerequisites

1. Install the Crab binary:
   ```bash
   curl -fsSL https://crab.build/install.sh | bash
   ```

2. (Recommended) Run global setup once:
   ```bash
   crab install --global
   ```
   This registers the git drivers machine-wide so any repo with `crab.toml`
   works automatically on clone.

3. Cloud credentials configured for your backend:
   - S3: `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`, web identity,
     ECS task credentials, or EC2 instance credentials
   - GCS: `gcloud auth application-default login` or `GOOGLE_APPLICATION_CREDENTIALS`
   - Azure: workload/managed identity, `AZURE_STORAGE_CONNECTION_STRING`,
     account key, or SAS token

## New Repository (Owner)

Choose your backend and initialize the Crab remote. The URL always uses
`crab://`; `--storage-provider` tells Crab which object-store client to use.

```bash
cd my-project
crab init --storage-provider s3 crab://my-bucket/my-repo
```

For GCS or Azure:

```bash
crab init --storage-provider gcs crab://my-gcs-bucket/my-repo
crab init --storage-provider azure crab://my-container/my-repo
```

Then let Crab detect large files and write tracking rules:

```bash
crab setup
git status
```

Check that `crab.toml` records the remote and provider, and that
`.gitattributes` tracks the patterns you intended. Initialization sets
up Git if needed, installs the filter and diff drivers, checks credentials
and configures the remote.

Preview the initial commit with `crab ship --dry-run -m "initial commit"`.
Review the file list before publishing.

```bash
crab ship -m "initial commit"
```

Run `git log -1 --oneline` to check the commit and `git remote -v` to
confirm the destination. Git stores pointers to the large files, and
collaborators inherit the settings committed in `crab.toml`.

## Existing Repository (Collaborator)

For a direct URL, run this from the parent directory of the new checkout.

```sh
crab clone --lazy crab://my-bucket/my-repo
cd my-repo
crab storage status
```

For a project hosted elsewhere with a committed `crab.toml`, use the
following setup instead.

```bash
git clone git@github.com:team/project.git
cd project
crab init
```

Running `crab init` with no URL reads the configuration from `crab.toml` and
sets up everything locally:
- Installs the filter and diff drivers
- Syncs `.gitattributes` with tracked patterns
- Configures the Crab Git remote
- Reads the storage provider from `crab.toml`
- Checks for credentials

If you ran `crab install --global` earlier, even the `crab init` step is
optional — the global git drivers auto-configure from `crab.toml`.

## Daily Workflow

After making your changes in the project directory, inspect what will
be staged, committed and pushed. Without a path filter, `ship` defaults
to the whole worktree.

### Preview before shipping

```sh
git status --short
crab ship --dry-run -m "update model weights"
```

Only proceed when every listed change belongs in the commit.

```sh
crab ship -m "update model weights"
git log -1 --oneline
```

## Hydration

After a lazy clone, select the files your task needs. Check the result
in the working tree.

```sh
crab hydrate "*.safetensors"
crab storage status
```

Use `crab hydrate --all` to materialize every tracked pointer.
Ordinary reads of a pointer file return its contents. For on-demand
file reads, use a [virtual filesystem mount](mount.md).

## What's Next

- [Project Configuration](project-config.md) — customize `crab.toml`
- [Mirror Mode](mirror-mode.md) — use GitHub for code review + Crab for large files
- [Adopting Existing Repos](adopting-existing-repos.md) — migrate repos with large files already committed
- [`crab ship`](ship.md) — detailed ship command reference
- [`crab storage status`](status.md) — check repo health
- [`crab doctor`](doctor.md) — diagnose configuration issues
