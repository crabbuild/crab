# Crab website and documentation

This Next.js app serves [Crab Server](https://crab.build/server), the
[CLI](https://crab.build/cli), [product docs](https://docs.crab.build/docs),
the blog, learning guides and installers.

## Make a first documentation change

1. [Start the site locally](#start-the-site-locally) from `packages/web/`.
2. Edit the [server overview](content/docs/server/index.mdx) and open
   [the local page](http://localhost:3000/docs/server). Check the title,
   navigation and rendered diagram.
3. Run the [web checks](#recommended-validation-order) before opening a PR.

```text
content/docs/           Fumadocs             Next.js
  ├─ server/ ─┐
  ├─ cli/ ────┼─→ lib/source.ts ─┬─→ /docs/<product>/...
  └─ sdk/ ────┘                  ├─→ /api/search
                                 └─→ /sitemap.xml
```

Use [DocsPathDiagram](components/docs/docs-path-diagram.tsx) for a short
linear SVG, a `text` fence for a branching decision and Mermaid only for
`sequenceDiagram`. Keep labels short and check the narrow layout.

## Public routes

Cloudflare serves one static export for both hosts. The apex opens the
Crab Server homepage at `/`. The docs subdomain redirects its root to
`/docs`. Existing paths work on both hosts. Canonical links use `crab.build`.

| Route               | Purpose                                                                            |
| ------------------- | ---------------------------------------------------------------------------------- |
| `/`                 | Crab homepage and local Playground demo                                            |
| `/models`, `/datasets`, `/tables`, `/packages` | Interactive examples and client guides for Crab Server |
| `/playground`       | Local Docker demo, sample projects and the link to the full quickstart |
| `/server`           | Crab Server deployment and client overview                                                          |
| `/cli`              | Crab CLI installation, remote setup, hydration and mounts           |
| `/docs`             | Server, CLI and Rust SDK task finder                                                         |
| `/docs/server/...`  | Crab Server projects, collaboration, automation, data and operations                          |
| `/docs/sdk/...`     | Rust SDK documentation                                                            |
| `/docs/cli/...`     | Fumadocs-rendered CLI documentation                                                |
| `/blog`             | Featured article and archive from the blog MDX collection                         |
| `/blog/[slug]`      | Individual metadata-rich blog articles                                             |
| `/library`          | Crab Server labs, searchable guides and saved progress                    |
| `/library/[slug]`   | Individual interactive learning guides                                             |
| `/changelog`        | Published or repository-backed release entries                                     |
| `/pricing`          | Storage provider pricing calculator                                                |
| `/integrations`     | Cloud, CI/CD, machine learning, and version-control integrations                   |
| `/use-cases`        | Interactive team workflows and links to five walkthroughs |
| `/use-cases/<scenario>` | ML, research, creative, CI and platform examples with setup and verification steps |
| `/remote-services`  | Remote-helper and cloud object-storage architecture                                |
| `/auth`             | Crab Auth, credential choices and session checks                                      |
| `/cache`            | Crab Cache Service and repeat-read calculator                                              |
| `/about-us`         | Company information                                                                |
| `/privacy`          | Privacy policy                                                                     |
| `/terms-of-service` | Terms of service                                                                   |
| `/api/search`       | Fumadocs search endpoint for all three documentation collections                  |
| `/api/install`      | Returns the shell installer from `public/install.sh`                               |
| `/api/install-ps1`  | Returns the PowerShell installer from `public/install.ps1`                         |
| `/sitemap.xml`      | Generated sitemap for static pages, blog posts, library guides, and docs          |

Keep one literal path, destination and status per line in [public/_redirects](public/_redirects). Both Wrangler and the Next.js development server read those rules.

## Technology stack

- **Framework**: Next.js 16 with the App Router and React Server Components
- **Language**: TypeScript with strict compiler settings
- **UI**: React 19, Tailwind CSS v4, `tw-animate-css`, and shadcn/ui primitives
- **Documentation**: Fumadocs, `fumadocs-mdx`, MDX, Mermaid, and custom MDX components
- **Icons**: Lucide React and Hugeicons for the shadcn configuration
- **Testing**: Vitest with Fast-check available for property-based tests
- **Quality**: ESLint, Prettier, TypeScript, and a production link crawler
- **Hosting** uses Cloudflare Workers Static Assets with a search endpoint in [worker.ts](worker.ts).

The project uses the `@/*` TypeScript alias for local imports and the `collections/*` alias for generated Fumadocs collections. Prefer those aliases over long relative import paths.

## Prerequisites

Install the following before working in this directory:

- Node.js 22.19 or newer for the pinned Wrangler CLI
- npm for installing the locked dependencies
- Git, if you are cloning the repository or testing links to Git-backed content

The site does not currently require a `.env.local` file for normal local development. The link checker accepts the optional `CRAB_WEB_LINK_CHECK_PORT` variable when port `3210` is already in use.

## Start the site locally

Run these commands from the `packages/web/` directory:

```bash
npm ci
npm run dev
```

The development server uses Turbopack. Open [http://localhost:3000](http://localhost:3000) after the server starts.

To preview the production build locally, use Wrangler.

```bash
npm run build
npm run start
```

Open [the docs hub](http://127.0.0.1:8787/docs) and search for `Playground`. Choose the first result and copy the Docker Compose command. If port 8787 is busy, run `npm start -- --port 8790`. Rebuild after source changes.

## npm scripts

Run these commands from `packages/web/`:

| Command                  | Purpose                                                               |
| ------------------------ | --------------------------------------------------------------------- |
| `npm run dev`            | Start the Turbopack development server                                |
| `npm run build`          | Export static pages and bundle inputs for search     |
| `npm run start`          | Serve the last production build through local Wrangler                                       |
| `npm run typecheck`      | Run TypeScript without emitting files                                 |
| `npm run lint`           | Run ESLint with the Next.js Core Web Vitals and TypeScript presets    |
| `npm run test`           | Run the Vitest suite once                                             |
| `npm run check:links`    | Crawl the production server and check internal pages and fragments    |
| `npm run format`         | Format TypeScript and TSX files with Prettier and the Tailwind plugin |
| `npm run deploy:preview` | Upload a version for review without changing live traffic                                    |
| `npm run deploy`         | Publish the Cloudflare production version                                 |

The link checker starts a local Worker on `127.0.0.1:3210` by default. Build before running it, and set a different port when necessary:

```bash
npm run build
CRAB_WEB_LINK_CHECK_PORT=3211 npm run check:links
```

The current test setup uses Vitest. Browser end-to-end testing is not defined in `package.json`, so use the production build and link checker to validate route reachability in addition to unit tests.

## Recommended validation order

Run the narrow checks first, then the checks that exercise the built site:

```bash
npm run typecheck
npm run lint
npm run test
npm run build
npm run check:links
```

Run `npm run format` before handing off TypeScript or TSX changes. It does not format Markdown or MDX files, so review README and content changes separately.

## Repository layout

| Path                      | Responsibility                                                                                      |
| ------------------------- | --------------------------------------------------------------------------------------------------- |
| `app/`                    | App Router pages, layouts, API routes, diagrams, loading states, and the sitemap                    |
| `components/marketing/`   | Reusable marketing sections, product demonstrations, and visual storytelling components             |
| `components/docs/`        | Documentation layout, code blocks, callouts, sidebar icons, and copy controls                       |
| `components/navigation/`  | Header, footer, menus, skip links, and navigation behavior                                          |
| `components/ui/`          | shadcn/ui primitives and small reusable interface components                                        |
| `content/docs/server/`    | Crab Server documentation written in MDX                                                           |
| `content/docs/sdk/`       | Rust SDK documentation written in MDX                                                              |
| `content/docs/cli/`       | CLI documentation written in MDX, organized by category                                             |
| `content/blog/`           | Editorial posts written in MDX                                                                      |
| `content/library/`        | Ordered learning guides with required knowledge checks                                              |
| `lib/`                    | Fumadocs loaders, blog transforms, pricing data, integrations, changelog data, and shared utilities |
| `public/`                 | Static images, icons, and the shell and PowerShell installer scripts                                |
| `scripts/check-links.mjs` | Production-server crawler for internal links and URL fragments                                      |
| `source.config.ts`        | Fumadocs collections, frontmatter schemas, Mermaid support, and code highlighting                   |
| `next.config.mjs`         | MDX integration, static export, and local redirects                                        |
| `wrangler.jsonc`           | Static assets, route handling and the search Worker                                               |
| `.source/`                | Generated Fumadocs collection output; do not edit by hand                                           |
| `.next/`                  | Generated Next.js build output; do not edit by hand                                                 |

## How content becomes a page

The app combines five MDX collections with static data.

1. `source.config.ts` loads the `server`, `cli` and `sdk` directories under `content/docs/` as separate Fumadocs collections.
2. `lib/source.ts` creates each product loader and customizes the CLI sidebar.
3. Each route under `app/docs/` resolves its own documentation slugs and renders MDX through `mdx-components.tsx`.
4. `app/api/search/route.ts` indexes each product by name. `app/sitemap.ts` lists all three collections.
5. `content/blog/*.mdx` is loaded as the `blog` collection; `lib/blog-posts.ts` supplies post metadata and `app/blog/[slug]/page.tsx` renders each article.
6. `content/library/*.mdx` is loaded as the `library` collection and transformed by `lib/library-guides.ts` for learning paths, reading time, related guides, and required knowledge checks.
7. `lib/integrations.ts`, `lib/pricing-data.ts`, and `lib/changelog.ts` provide typed, build-time data for their corresponding product pages.

Fumadocs generates collection artifacts under `.source/`. After changing collections or adding or moving pages, run `npx fumadocs-mdx` and commit the generated files. CI runs `npm run typecheck` before the Next.js build, so it uses the checked-in collections.

## Author documentation

Add pages to the appropriate product directory under `content/docs/` and update its `meta.json`. Each document uses MDX and normally starts with `title` and `description` frontmatter:

```mdx
---
title: "Configure a Crab repository"
description: "Set the remote, tracking rules, and local options for a Crab repository."
meta:
  contentType: "How-to"
  goal: "Publish a file from a configured repository."
  audience: "Developers"
---

# Configure a Crab repository

Explain the task, required credentials, expected result, and failure behavior.
```

Follow these conventions:

- **Use the existing category**: Put the file in the directory that matches its task, such as `getting-started`, `daily-workflow`, `authentication`, `storage`, or `reference`
- **Register navigation order**: Add the filename to the nearest `meta.json`; the metadata tree controls the sidebar order and grouping
- **Use canonical links**: Link to `/docs/server`, `/docs/cli/...` or `/docs/sdk/...` paths rather than legacy command URLs, which exist only as redirects
- **Explain commands in context**: Introduce each code block, state prerequisites, and describe the expected result
- **Use shared MDX components**: `Callout`, `Steps`, `Step`, `Tabs`, `Tab`, `Accordion`, `Accordions`, `Card`, `Cards`, and `Mermaid` are available through `mdx-components.tsx`
- Reserve `mermaid` fences for sequence diagrams. Preview them in the local MDX renderer.
- **Escape prose syntax when needed**: Angle brackets and curly braces can be interpreted by MDX, so escape them when they are literal text

Run `npm run audit:docs-content -- --strict` to check CLI and Server articles. Use [GuideExample](components/docs/guide-example.tsx) for copyable commands, as in [Create a repository](content/docs/server/repositories/create.mdx). Keep short instructions in the text and compare options in a table. Use an interactive diagram when a choice changes the result, as in [merge history](app/diagrams/merge-history.tsx).

The Server and CLI sidebars follow `content/docs/server/meta.json` and `content/docs/cli/meta.json`. The Server tree expands `...collaboration` so Issues, Pull requests and Projects appear at the top level while existing URLs stay intact. Put the section overview first in its `meta.json` as `index` to make the sidebar label searchable. Map the top-level slug to an icon in `components/docs/docs-sidebar-icons.tsx`.

## Author blog posts

Editorial posts live in `content/blog/` as individual `.mdx` files. Adding a file automatically creates its blog preview, `/blog/<filename>` page, social images, BlogPosting and breadcrumb structured data, and sitemap entry. Reading time is calculated from the article body.

Use frontmatter like this:

```mdx
---
title: "A useful Crab article title"
description: "State what the reader will learn and why it matters."
date: "2026-08-18"
author: "Crab Team"
category: "tutorial"
tags: ["getting-started", "workflow"]
excerpt: "A short summary for cards and search results."
level: "beginner"
audience: "Developers evaluating Crab for a repository with large files."
---

Write the article body in MDX.
```

The index highlights the newest article. Up to three recent posts appear on the homepage.

- **Categories**: `product`, `tutorial`, `architecture`, `use-case`, `release`
- **Levels**: `beginner`, `intermediate`, `deep-dive`
- **Audience**: a short description of the intended reader
- **Tags**: one or more topic labels
- **Reading time**: calculated automatically; do not add it to frontmatter
- **Cover** (optional) sets a path to a landscape WebP under `public/` (about 1.9:1). Omit `cover` to use the shared wave background.
- **Feature layout**: set `presentation: "feature"` for articles that need the interactive large-file scale explorer below the header

## Author Library guides

Learning guides live in `content/library/`. `lib/library-guides.ts` maps their frontmatter into the Library UI. Each guide must include its learning-path metadata and a question that checks the reader's understanding of a system boundary or decision.

In addition to the shared title, description, date, author, category, tags, excerpt, and level fields, use:

```mdx
---
path: "first-workflow"
order: 1
concepts: ["installation", "push", "hydration"]
prerequisites: ["What is Crab"]
outcome: "Install Crab and complete a first push workflow."
diagramType: "Command flow"
knowledgeCheck:
  question: "Which result proves the push is usable from another machine?"
  options:
    - "The upload command exits successfully"
    - "A fresh clone reconstructs and verifies the file"
    - "The local cache contains the file"
  answer: 1
  explanation: "A fresh clone exercises the published ref, metadata, and durable object data together."
---
```

- Learning paths include `crab-server`, `start-here`, `first-workflow`, `ml-workflows`, `core-internals` and `advanced-operations`.
- Place `id="practice"` on the example or the paragraph that introduces it. The guide header links straight to this exercise. Import guide-specific components directly in the MDX file. To display a self-contained demo beside the title, export its element with `export const heroExample = <MyExample />`.

Both loaders discover `.mdx` files automatically. You do not need a separate registration file. Library guides need complete learning metadata and a valid `knowledgeCheck`.

## Update product data

Several pages use typed data modules instead of remote APIs:

- `lib/integrations.ts` defines integration names, descriptions, categories, icons, and destinations
- `lib/pricing-data.ts` contains the provider, region, storage-class, request, and egress values used by the calculator
- `lib/changelog.ts` contains release entries and source links; keep entries tied to published release notes, source tags, or repository changelog material
- `public/install.sh` and `public/install.ps1` are the installer sources returned by the public installer routes

When changing one of these surfaces, update its data and the page that consumes it. For installer changes, verify both the source file and the deployed response because the public URL is a documented installation path.

## UI and component conventions

Keep new UI code aligned with the existing structure:

- **Server-first rendering**: Use a server component unless the feature needs browser APIs, event handlers, local state, or animation lifecycle hooks
- **Client boundaries**: Add `"use client"` only at the smallest component that needs it
- **Styling**: Use Tailwind classes and `cn()` from `lib/utils.ts` for conditional class merging
- **Visual restraint**: Use theme-aware neutral hairline rules and quiet surfaces for containers. Avoid thick colored perimeters, offset block shadows, and full-width saturated bands; reserve brand and status colors for small semantic accents, focus, and active states. Every surface and state must remain legible in both light and dark themes
- **Marketing components**: Put reusable landing-page sections in `components/marketing/`
- **Documentation components**: Put docs-specific controls and presentation in `components/docs/`
- **Diagrams**: Add reusable SVG diagrams as React components under `app/diagrams/`
- **UI primitives**: Keep shadcn/ui primitives in `components/ui/`
- **Accessibility**: Preserve keyboard access, semantic headings, visible focus states, reduced-motion behavior, and useful labels when extending interactive components

To add a shadcn/ui primitive, use the project’s configured generator from `packages/web/`:

```bash
npx shadcn@latest add button
```

Import generated primitives through the configured alias:

```tsx
import { Button } from "@/components/ui/button"
```

Prefer an existing component or pattern before adding a new abstraction. Keep product-specific composition in the marketing or docs component directories instead of making `components/ui/` carry page policy.

## Installer routes and public assets

Cloudflare serves `public/install.sh` and `public/install.ps1` directly.
Next exports the same bytes at `/api/install` and `/api/install-ps1`.
[public/_headers](public/_headers) sets the plain text type, cache lifetime
and `nosniff` for those four paths and the pointer specification at `/spec/v1`.

The scripts download release artifacts from the Crab release repository and verify checksums before installation. Keep the scripts self-contained, review changes carefully, and never place credentials in them.

Check the local responses after a build with:

```bash
curl -fsSL http://127.0.0.1:8787/install.sh
curl -fsSL http://127.0.0.1:8787/install.ps1
```

## Deployment

Cloudflare serves the exported HTML, images, installers and navigation
payloads in `out/`. A page view needs no storage requests or search calls.
The Worker handles `/` to select the right landing page and `/api/search`
for queries. Other static files bypass it. Each search
request uses the Fumadocs index initialized on first use in that isolate.
The build moves the search data to `.next/search-index.json` before upload
so clients receive only matching results.

1. Run the [web checks](#recommended-validation-order) from `packages/web/`.
   The crawler checks sitemap entries, links, anchors, redirects, search,
   installer bytes, image types and the missing-page response.
2. Authenticate Wrangler for the account hosting both domains. Keep
   Cloudflare credentials outside the checkout. No credentials are needed
   to build or preview locally.
3. For an existing service, run `npm run deploy:preview`. Open the version
   URL and verify `/`, `/docs`, mobile navigation, search and `/install.sh`.
4. Use `npx wrangler versions deploy` to promote the verified version, or
   `npm run deploy` for a fresh production build. Confirm
   [the homepage](https://crab.build) and [Playground](https://docs.crab.build/docs/server/quickstart) load over HTTPS.
5. If a published change breaks a route, run `npx wrangler rollback`
   and check the affected route again.

## Troubleshooting

### The production server will not start

Run `npm run build` first. `npm run start` needs both `out/` and `.next/search-index.json`.

### A documentation page is missing from the sidebar

Check that the MDX file is under the right product in `content/docs/` and that its filename appears in the nearest `meta.json`. Check the generated URL against the folder structure and use `/docs` to find the canonical starting route for each product.

### MDX syntax fails during a build

Check frontmatter types, escape literal angle brackets or curly braces, and confirm that custom components are exported from `mdx-components.tsx`. Restart the development server after changing collection configuration so Fumadocs can regenerate its collection output.

### The link checker reports a failure

Build first, then run `npm run check:links`. The checker follows internal HTML links and validates fragments. Inspect the failing source route, confirm the target route returns HTML, and update stale anchors or redirects. If port `3210` is busy, set `CRAB_WEB_LINK_CHECK_PORT`.

### A new sidebar section has no icon

Add its slug to `components/docs/docs-sidebar-icons.tsx`. The loader attaches icons to top-level pages and folders when a mapping exists.

## Related resources

- [Crab repository overview](../../README.md)
- [Crab Server documentation](https://docs.crab.build/docs/server)
- [Crab CLI documentation](https://docs.crab.build/docs/cli/getting-started)
- [Crab website](https://crab.build)
- [Crab GitHub repository](https://github.com/crabbuild/crab)
- [Apache-2.0 license](../../LICENSE)
