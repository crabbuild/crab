# Crab

Crab Server hosts Git repositories in your own object storage. Teams can
review changes, explore datasets and work with large files using Git and
Git LFS. The server manages sign-in, repository permissions and publication.

[Website](https://crab.build) · [Documentation](https://crab.build/docs) ·
[Source](https://github.com/crabbuild/crab)

## Choose a way to connect

```text
Managed team   Git, browser or API → Crab Server → object storage
Serverless     Git → git-remote-crab → object storage
```

Both paths support S3, Google Cloud Storage and Azure Blob. The
independent Crab CLI can access storage directly with provider credentials.

## Try Crab Server

From the root of a [Crab checkout](https://github.com/crabbuild/crab),
start the local demo with Docker Compose v2.

```sh
docker compose --file crates/crab-server/deploy/compose.yaml up --detach --build --wait
```

Open [crab/hello](http://127.0.0.1:8788/crab/hello) and select a file.
The demo trusts the local operator. Read the [deployment guide](https://github.com/crabbuild/crab/blob/main/crates/crab-server/deploy/README.md)
before giving other people access.

## Explore the project

| Goal | Start here |
| --- | --- |
| Host repositories for a team | [Crab Server](https://crab.build/docs/server) |
| Use a serverless Git remote | [CLI guides](https://crab.build/docs/cli) |
| Browse files and work over SSH | [Crab Desktop](https://github.com/crabbuild/crab/blob/main/packages/desktop/README.md) |
| Build a Rust integration | [Rust SDK](https://crab.build/docs/sdk) |
| Make a first change | [Contributor walkthrough](https://github.com/crabbuild/crab#development) |
