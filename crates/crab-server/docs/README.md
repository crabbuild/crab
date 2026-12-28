# Crab Server reference

[Try Crab Playground](../deploy/README.md#try-a-published-image) with one Docker
command. For development, see the [local build](development.md) or
[container setup](container.md).

```text
Browser → HTTP API → repository access → files or collaboration
Git     → Git HTTP → ref checks        → fetch or push
S3      → S3 API   → bucket mapping    → repository operations
```

[Architecture and ownership](architecture.md) maps these paths to source
modules.

The server embeds Cellar 0.4.0. [CELLAR.md](../CELLAR.md) defines its native
storage and lifecycle boundary, retired operator controls, and verification
limitations. Only native Cellar application storage is supported.

## Find the contract you need

| Goal | Page |
| --- | --- |
| Build and initialize a local server | [Run the current development build](development.md) |
| Upgrade an existing Git root | [Offline Git root upgrade](development.md#upgrade-an-existing-git-root-offline) |
| Build and operate the container | [Run the container](container.md) |
| Publish, consume and restore organization packages | [Package registries](packages.md) |
| Read and write catalog repositories with S3 clients | [Serve S3 to accounts](s3.md#serve-s3-to-accounts) |
| Serve gateway buckets from the same process | [Host the S3 gateway](s3.md#host-the-s3-gateway) |
| Download and upload with Hugging Face Hub clients | [Hugging Face Hub clients](huggingface.md) |
| Understand the process, storage boundaries, and source layout | [Architecture and ownership](architecture.md) |
| See how Cellar models repositories, issues, and cross-Cell workflows | [Cellar entity architecture](cellar-architecture.md) |
| Understand browse indexing, navigation, and stars | [Repository browser behavior](browser.md) |
| Change the browse projection's Cell storage or build protocol | [Git browse projection, format 2](browse-projection.md) |
| Call repository browser APIs | [Repository browser and application APIs](repository-apis.md) |
| Configure browser sign-in (OIDC or GitHub OAuth) | [Team sign-in](sign-in.md) |
| Import a repository from Git | [Git imports](repository-apis.md#git-imports) |
| Prepare identity, credentials and audit data | [Account security audit preparation](sign-in.md#account-security-audit-preparation) |
| Recover file writes and release asset uploads | [File commands](repository-apis.md#browser-file-command-recovery), [release assets](repository-apis.md#recover-uploads-and-prepare-existing-release-asset-ledgers) |
| Fork a repository | [Public and private forks](repository-apis.md#public-and-private-forks) |
| Clone or fetch with native Git | [Git HTTP reads](git.md#git-http-reads) |
| Use a repository as a Go module | [Fetch Go modules](git.md#fetch-go-modules) |
| Transfer LFS objects | [Git LFS transfers](git.md#git-lfs-transfers) |
| Push branches and tags | [Native Git push](git.md#native-git-push) |
| Use issues, pulls, reviews, labels, or assignees | [Issues, pull requests and reviews](collaboration.md) |
| Plan work in repository or organization projects | [Projects](projects.md) |
| Serve large downloads or qualify CDN delivery | [Downloads and CDN delivery](downloads.md) |
| Report continuous integration (CI) results | [Commit statuses and required checks](checks.md) |
| Use the GitHub CLI or GitHub API clients | [GitHub API and the GitHub CLI](github-api.md) |
| Manage organizations, teams, and owners | [Organization authority foundation](organizations.md) |
| Configure and verify test billing | [Stripe test billing](billing.md) |
| Inspect limits and failure behavior | [Resource and lifecycle limits](limits.md) |
| Run verification or assess release readiness | [Verification and completion status](status.md) |
