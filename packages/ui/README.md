# Crab repository UI

Crab Server embeds this React app. Use it to browse code, review pull
requests, plan work and query datasets at a specific commit.

## Development

Start [Crab Server locally](../../server/deploy/README.md#start-locally-with-docker-compose)
on port 8788. Run these commands from `packages/ui/` with Node.js 22.12 or newer.

```sh
npm ci
npm run dev
```

Open the URL Vite prints. With the Compose demo, visit `/crab/hello`.

![Vite proxies API and sign-in requests during development. For deployment, the Rust build embeds the files in dist.](../../diagram/crab-server/ui-build.svg)

**Try a first edit.** Open a plain Git file in the demo. Change
`Download raw file` in [FileView](src/features/repository/files/index.tsx)
and hover over the download button in the Vite tab. Its tooltip should change.
The embedded page on port 8788 needs a rebuild and restart.

To trace the request behind the toolbar, [follow one preview](docs/previews.md#follow-one-preview).

### Sign in locally

Vite preserves the browser's Host and Origin. For
[local SSO](../../server/deploy/oidc/README.md), use matching URLs.

| Setting | Value |
| --- | --- |
| Dev command | `npm run dev -- --port 5175 --strictPort` |
| Server `auth.public_url` | `http://127.0.0.1:5175/` |
| Identity provider callback | `http://127.0.0.1:5175/auth/callback` |

## Checks

For a first check, run the [API tests](src/lib/api.test.ts) from `packages/ui/`.
They cover how paths become request URLs, including non-UTF-8 filenames.

```sh
npm test -- src/lib/api.test.ts
```

Stop any dev server on port 5175 before running Playwright. Playwright starts Vite
and mocks HTTP per scenario for interaction and accessibility checks.

```sh
npm run typecheck
npm test
npm run test:browser
npm run build
```

Rebuild the UI **before** [building Crab Server](../../server/README.md#from-source).
The Rust build embeds `dist/`.

- [Check repository navigation](docs/browsing.md#check-repository-navigation)
- [Check Iceberg Tables](docs/browsing.md#check-iceberg-tables)
- [Compare generated types with Rust](#server-owned-contracts)

## Ownership

| Change | Start in | Guide |
| --- | --- | --- |
| Sessions, routing and HTTP | [app](src/app/), [lib](src/lib/) | [Drafts and recovery](docs/recovery.md) |
| Tabs, files, diffs and SQL | [repository](src/features/repository/) | [Browsing](docs/browsing.md) |
| Models, media and binary files | [files](src/features/repository/files/) | [Asset previews](docs/previews.md) |
| Issues and pull requests | [discussion](src/components/discussion/), [features](src/features/) | [Discussions](docs/collaboration.md) |
| Private agent conversations | [Agents](src/features/agents/) | [Ask](../../crates/crab-server/docs/repository-apis.md#run-a-private-ask-conversation) · [Develop from an answer](../../crates/crab-server/docs/repository-apis.md#develop-from-an-ask-answer) · [Review and preview](docs/previews.md#preview-agent-changes) |
| Teams and planning | [organizations](src/features/organizations/), [projects](src/features/projects/) | [Access and projects](docs/projects.md) |
| Controls, layout and themes | [components](src/components/), [styles](src/styles/) | [Design system](#design-system) |

## Server-owned contracts

Import shared wire types from [`@/lib/contracts`](src/lib/contracts.ts).
Keep transport and other browse records in [`api.ts`](src/lib/api.ts).
Keep presentation state with the feature.

After building the UI, check freshness from the **repository root**.

```sh
cargo test -p crab-server --locked --lib \
  api::contracts::browser_contracts_match_server
```

To regenerate the declarations after a Rust contract change, run

```sh
cargo test -p crab-server --locked --lib \
  api::contracts::export_browser_contracts -- --ignored
```

The [Rust generator](../../server/src/api/contracts.rs) maps JSON
numbers to `number` and UUIDs to `string`. The server still checks input,
permissions, versions and retries. See [enterprise coverage](../../docs/architecture/enterprise-server-ui.md).

## Design system

Use [shared controls](src/components/ui/) and the semantic tokens in
[globals.css](src/styles/globals.css). Check keyboard focus, both themes,
phone widths, long content and loading, empty, error and recovery states.

See [controls and layout](docs/design.md) for spacing, type, color and focus rules.
