# Crab repository UI

React application embedded by `crab-server`. GitHub repository layouts and
interactions are the reference; Geist colors and typography define the theme.

Repository tabs remember the last browsing URL in each section while you
stay in the same repository and sign-in. Switch from a file to a filtered
issue list and back to resume at the same line. Choose the active tab again
to return to its starting page. Datasets and Tables start at the last Git
revision you browsed, then keep their own selections. Settings always opens
at its entry page. Creation forms do not replace a saved location.

Open a file, issue, pull request, dataset split, dataset file or Iceberg table
to add a tab under the repository links. Select the current section again
to browse for another item. A file's code, blame and edit views share a tab.
A pull request keeps its selected subpage. Changing a split or table opens
another tab while changing a panel or snapshot updates the current one.

Use the magnifier beside the tab count or **Alt+Shift+O** to search open tabs.
Combine words from a path, revision, item type, number, issue or pull title,
split or table name. Use ↑ and ↓ to choose a match, Enter to open it and
Escape to cancel. Search uses information already loaded for those tabs.

Right-click a tab, long-press it or press **Shift+F10** on its link. The
**…** menu acts on the selected tab. Pin tabs to group them on the left.
Drag a tab to the blue insertion line to reorder it within its group. Use
**Move tab left** or **Move tab right** for the same operation from the menu.
**Close other tabs** and the left and right close commands spare pins.
**Close all tabs** includes pins. **Close unpinned tabs** keeps just the pins.

Close an unpinned tab with ×, middle-click or Delete on its link. Closing
the active item selects the next tab to the right, then the left if needed.
Back can reopen a closed URL. Editing a multiline field triggers a confirmation
on tab close, even after undo.

Refreshing or returning to a repository in the same browser tab restores
open tabs, pins and their order for the current sign-in. Each file, issue,
pull request, dataset and table tab remembers its own page position.
Dataset grids also remember the row and column offsets, and wide table
schemas and snapshot statistics remember their horizontal offsets. Restoring
a tab does not rerun SQL or start a snapshot download.

Files also remember their horizontal source offset. A file you
were reading in Code reopens in Code, even if it normally opens in Preview.
Following a new line link takes you to that line. Closing the tab discards
its saved position.

The file tree remembers expanded folders separately for each commit.
Refreshing the same file restores the tree's scroll position, even if you scrolled
away from its row. Opening a different file reveals it in the tree.
The URL selects the active view. Background tabs load when opened, so issue
and pull titles become searchable again after visiting them.

This layout uses session storage. If storage is unavailable, the strip
still works in memory. Save work before
reloading or leaving. The layout does not save unsent comments, SQL text or
editor contents. Each editor's draft recovery rules still apply.

With focus on a repository link, use Left and Right to move between links,
Home or End to jump to an edge, and Enter to open the destination. On phones
the icons sit above the labels and **Pull requests** reads **Pulls**.

Files on the same commit share a file tree. Switching file tabs highlights
only the active file and scrolls just enough to reveal it. Other folders
keep their expansion state. Selecting a file in the tree opens its tab
or returns to the existing one. A different commit
has its own tree, so changing revisions cannot mix directory listings.

On phones, file pages show the selected branch and a parent-folder link above
the source. Open **Repository files** to browse the scrollable tree or search
by path. Subfolder listings start with **..** to go up one level.
Issues and Pull Requests group saved navigation behind a disclosure. Repository
Settings uses a section picker, and narrow Project tables show each item's
labeled fields in a stacked row. Wider layouts keep the resizable file tree,
discussion and Settings sidebars, and multi-column Project tables.

Use **Manage filters** in Notifications to name a view and save its repository,
organization, reason, notification type, and original author. Saved filters
follow your account across sessions and use current repository access.

Opening **New issue** from a milestone preselects that milestone. The selection
survives the template chooser and page reloads, stays editable in the creation
sidebar, and is submitted with the issue in one creation request. Assigning it
requires triage access. Unavailable milestone reads show an error instead of
silently creating an unassigned issue.

The new-issue sidebar also selects an issue type and repository projects.
Issue types come from the repository's organization; project membership requires
Write access. After the issue is created, its type and projects are saved through
their existing settings commands before opening the issue. If a setting fails,
the page identifies the created issue and retries only the remaining settings;
Project response recovery uses the saved Project submission.

The header's **Create new → New issue** modal shares the account- and
repository-bound recovery record with the full form. Drafts, selections and
uncertain submissions survive reloads in the same tab; export stays available
when access or storage fails. **Create more** starts a fresh draft only after
creation is confirmed and remaining type/project selections finish or are
explicitly discarded. Reopening a confirmed result requires review before
retrying its remaining settings and never creates another issue automatically.

Issue and pull-request creation drafts are saved in session storage for the
current account and repository UUID. The saved record includes template answers,
metadata, issue type/project selections, and the PR's original comparison.
Unsubmitted PR drafts require explicit review before adopting changed commits;
fork drafts reopen their original fork context. Captured issue templates and
milestones restore before current initialization reads, while POST retains
server authorization. A
submission checkpoints its exact prepared wire body and request ID before HTTP;
reloading after a missing reply keeps those fields locked for manual recovery.
An interrupted preparation without saved wire bytes restores an editable draft;
no HTTP could have begun. Prepared commands stay locked until recovery, and
only a canonical rejection allows explicit input review and a new submission.
Storage failure prevents sending a new write and keeps the current input
copyable/exportable. Unknown formats remain intact for export and explicit discard.

**Saved discussion drafts and submissions** remains available above repository
content after navigation or access loss. It exports local records and retries
uncertain submissions with their original repository identity. No automatic
replay occurs. Created issues retain their identity and unfinished settings;
a reload asks the user to finish those settings, checking current type and
project membership first. A transferred issue retains incomplete selections for
export or explicit discard; recovery never applies them to a moved target.
Closing the browser tab ends these saved drafts.

Repository creation and Git import/fork also require a recovery checkpoint before
sending. Unknown outcomes retain the original request ID and fields. Import
checkpoints exclude source tokens; recovery may require re-entering a token.
An unavailable status does not authorize starting a different import.

Legacy digest-only imports expose a typed blocked recovery reason and keep the
original request export and status link. They require offline operator inspection;
a Git-format upgrade cannot recreate a missing original ref map. Only an
authoritative `abandoned` job permits **Review a new import**. That explicit action
preserves one abandoned nonsecret submission in the existing recovery envelope,
then opens an editable fresh form. Non-legacy queued, running, interrupted, or
failed imports can be cancelled interactively to abandon the job, clean up server
artifacts, and unlock the form. Submit allocates a distinct UUID. A timeout,
denial or unknown status never replaces the original intent.

The format-2 local envelope has one current slot and one abandoned slot, bounded
together at 288 KiB. The exact format-1 request value from existing preview user
data is decoded read-only and wrapped only by an explicit save/archive action;
its body/account/organization/source UUID stay unchanged. Unknown or malformed
raw data remains exportable and blocks writes. Exact acknowledgements clear only
the matching current UUID, preserving the abandoned original and any newer
request. A second archive requires explicit export or discard of the existing
LOCAL copy; neither action deletes its server job, root or payloads. Source tokens
are never persisted/exported and must be re-entered. Organization links use the
existing import-status deep link; personal archived links expose authenticated
JSON status evidence, not a separate UI job page.

**Saved team drafts** and **Saved project drafts** remain available above route
content when organization, repository, or project reads are denied. They export
each original record independently, including unreadable formats, and discard
only the exact displayed bytes. Saved revisions stay unchanged. Repository
resume links resolve the original UUID from the current catalog; a replacement
with the same name cannot receive the draft. Local drafts grant no access.

Fork branch copy/update checkpoints the exact destination UUID, upstream UUID,
branch, tips, and request ID before HTTP. Both copy and update generate one
UUID per new intent; manual recovery reuses it. A deliberate later update after
a branch reset receives a fresh UUID even when the captured tips match. **Saved fork submission** offers
manual retry/export after reload, changed refs, or access loss. The server requires
the captured upstream UUID, so fork-network reparenting cannot retarget a retry.
A denial retains uncertain intent; it does not prove an earlier write failed.
No credentials are saved. Storage failure prevents a new request, while failed
acknowledgement cleanup keeps recovery available. The Copy dialog links explicitly
to root recovery. Unreadable fork records can be exported and deliberately
discarded only if their raw bytes still match; an earlier command may already
have committed. Valid uncertain commands retain their original retry identity.
These records last only in the
current tab; closing it ends local recovery.

Repository headers group Watch, Star, and Fork actions across repository pages,
including local mode. Stars persist per account in the Repository Cell; counts
and the current choice survive reloads. Starring does not subscribe to activity.
Watch retains its notification topics and release preference, and Fork opens the
existing owner/destination workflow in a dialog.

Uploaded scan reports live under **Settings → Security** at
`/<owner>/<repo>/settings/security`. Repository readers retain access to the
reports; administration controls remain restricted. Crab displays uploaded SARIF
reports from CI or external scanners and does not run scans automatically.

Discussion comments keep their actions in the header’s ellipsis menu: Copy link,
Copy Markdown, Edit, and moderator-only Hide/Unhide. The same menu serves issue
and pull request comments, submitted reviews, inline review comments and replies.
Hidden bodies require Show comment before copying Markdown or editing. Editors retain their existing version-conflict review. Keyboard users can
dismiss menus with Escape and return from moderation dialogs to the menu or
the hidden-comment disclosure.

Team identity-group settings require an explicit choice between syncing existing
organization members and managed enrollment. Unsubmitted consent drafts use the
same account-, organization-, and team-bound draft owner, independently of team
name edits. A submitted change freezes its request ID, version, consent or unlink
generation and exact wire bytes. Reloads and access changes retain manual retry
and export; no automatic replay or cancellation is offered. Only the exact
permanent `applied` or `no_effect` response settles an identity submission.

Group settings keep the native applied binding, revision and time visible when
issuer diagnostics are unavailable. Desired revisions, pending work and bounded
failure details are owner-scoped; unavailable diagnostics never imply that work
is complete. **Retry saved projection** checkpoints only the original group,
generation and projection revision in the same Team recovery owner. Pending or
lost replies retain that exact target for manual recovery after reload or access
loss. A superseded result settles only this reconciliation attempt, without
adopting a newer target or changing consent.

The People menu exposes native membership sources. Owners can explicitly retain
a member manually through the existing versioned member update; provider group
removal then leaves that independent manual source intact. Source pages report
pending/errors rather than infer success from provider configuration.

Release creation keeps an account- and repository-UUID-bound draft in this tab,
including the selected ref and captured target commit. A moved ref requires an
explicit target choice; reloading never silently adopts its new commit. Before
**Save draft** or **Publish release**, the original request ID and exact wire
bytes are checkpointed. **Saved release work** remains above repository routes
for manual retry, export and explicit discard after access loss. A missing reply
or conflict does not prove rejection; retry retains the original command and
cannot create a new request automatically. Confirmed replies clear only their
matching draft and submission, preserving newer local edits. Closing the tab
ends local recovery; server receipts do not rediscover a discarded local UUID.
Release edits save a separate account/repository/release-number draft with its
original version. Reload restores editable text only at that same version;
changed versions keep the original proposal for comparison and export. Before
PATCH, the same release journal captures the exact CAS body. A directly received
matching success clears only its original local records. A missing reply,
conflict or denial retains the proposal: **Compare current release** performs a
read, never replays PATCH and never treats matching values as historical proof.
Export or keep the original before explicitly discarding local recovery and
reviewing a new edit. Discard cannot cancel a late PATCH. Autosave claims the
exact original local bytes; another editor's newer draft is retained. A failed
save keeps the latest proposal in memory above route gates for export after
access loss. That unsaved copy is lost on reload or tab close. Durable records
last in this tab only; asset uploads use their distinct receipt/reselection
controls below.

Personal-token and S3-key issuance share an account-bound recovery owner, with one unresolved slot per family in
this tab. Each new request saves its exact public input, request UUID and original
browser sign-in before HTTP; storage failure prevents issuance. The root
**Saved credential request** controls remain available outside profile settings,
including unreadable-record export and explicit local discard. Recovery never
replays issuance or retrieves a secret. A new sign-in of the same account can
inspect or cancel/revoke the original request with its saved body. An absent
status does not fence a delayed POST; cancellation does. Lost replies and even
successful secret decoding retain the checkpoint until explicit Done/discard,
so navigation or sign-in changes cannot silently lose the credential identity.
Secrets remain only in the current form's memory and disappear on view/sign-in
changes. Missing inventory is reported as uninitialized, never as a verified
empty credential list. Local discard does not revoke a credential.

Credential inventories also expose indexed unfinished issuance separately from
active credentials, even when this tab has lost its local request checkpoint.
These rows show requested facts and the exact credential ID, never a secret.
**Cancel or revoke** uses that ID directly and reports **Cancelled or revoked**:
activation can race the displayed pending snapshot. No creation request or lost
request body is reconstructed. With the S3 listener disabled, new key issuance
stays disabled while inventory inspection, cancellation and revocation remain available.

Request lifetimes track the current browser sign-in separately from saved draft
ownership. A response from an earlier account, sign-in, target or disposed editor
cannot refresh the new session, navigate the current page or display a credential.
Saved drafts and uncertain commands remain bound to the original account; a new
sign-in does not rename or automatically replay them. Ignoring an old response
does not cancel a server-side effect or prove that its command was rejected.

## Design system

`src/styles/globals.css` owns the theme for both product CSS and Tailwind/shadcn
components. Use semantic roles rather than palette colors in feature code.

- Spacing: a shared `--spacing` unit of `0.25rem`. Product CSS uses Tailwind's
  `--spacing(n)` function; components use the matching `gap-*`, `p-*`, and `m-*`
  utilities. Half steps serve compact controls. Keep optical offsets and external
  renderer measurements explicit rather than treating them as page spacing.
- Type: Geist Sans for the interface and Geist Mono for source and identifiers.
  The scale is 12px caption (`text-xs`), 13px secondary label (`--text-caption`),
  14px body (`text-sm`), 16px label (`text-base`), 18px subheading (`text-lg`),
  20px section (`text-xl`), 24px page (`text-2xl`), and 32px large heading
  (`text-3xl`) at the browser's default root size. Tokens use rems so user font
  preferences scale both CSS and utility-based views.
  Custom size utilities use an explicit length hint, such as
  `text-[length:var(--text-caption)]/5`, so `cn` preserves foreground colors.
- Layout: `--page-gutter` and `--page-block` align repository, discussion, account,
  and Projects content. Issues, pull requests, labels, and milestone lists,
  details, and forms share a centered 1136px content limit. Gutters become more
  compact below 900px. Detail sidebars space explicit metadata groups; nested
  branch and dependency content owns its internal spacing without extra dividers.
  Full-width source,
  table, and roadmap workspaces retain their own scrolling boundaries.
- Surfaces: `background` for content, `muted` for subtle separation, `secondary`
  for selection, and `popover` for overlays. Status colors retain their meaning
  in both themes. `border` separates surfaces; `input` defines visible control
  boundaries with at least 3:1 contrast; `input-hover` strengthens hover edges.
  `ring` supplies neutral keyboard focus with a 2px ring at 25% opacity and a
  solid control edge. Primitive controls own their focus treatment; native form
  controls share the same tokens, while plain links use a visible outline.
  Keep focus and selection neutral; blue remains the information/link color.
  `destructive` and `destructive-foreground` pair for solid action buttons.
  `destructive-muted`, `destructive-muted-foreground`, and `destructive-border`
  pair for warnings, errors, and badges. Use these surface roles for callouts
  instead of drawing saturated action-colored borders.
- Corners: 4px small, 6px medium, 8px default, and 12px raised surfaces. Use radius
  tokens and `rounded-*` utilities; controls use the medium radius, panels use
  the default, and pills use `radius-full`.

The theme follows [Geist's semantic color roles](https://vercel.com/geist/colors)
through [shadcn CSS variables](https://ui.shadcn.com/docs/theming). Light surfaces
stay white with subtle neutral separation; dark cards and popovers are raised
above the canvas. `color-scheme` keeps native controls and scrollbars in theme.

Review changes in both themes, at desktop and mobile widths, with keyboard focus,
long content, empty/loading/error states, and native write recovery intact.

## Development

Use Node.js 22.12 or newer. From this directory:

```sh
npm ci
npm run dev
npm run typecheck
npm run test
npm run test:browser
npm run build
```

Vite proxies `/api` and `/auth` to the local server on port 8788, preserving
the browser's Host and Origin. For authenticated development, configure Crab's
`auth.public_url` as `http://127.0.0.1:5175/` and start Vite with
`npm run dev -- --port 5175 --strictPort`. The exact IdP callback is
`http://127.0.0.1:5175/auth/callback`. See the
[local SSO fixture](../../crates/crab-server/deploy/oidc/README.md) for sample users
and signed group claims. Browser tests use port
5175, mock transport per scenario, and check both interactions and accessibility.
Build the UI before building `crab-server`; its build script embeds `dist/`.

### Check Iceberg Tables

Run `npm run test:browser -- iceberg-tables.e2e.ts`. The suite checks the
[Tables browser](../../crates/crab-server/docs/browser.md#iceberg-sql-workbench)
with mocked HTTP, Arrow results and local DuckDB. For live verification,
build the UI, then run `cargo build -p crab-server --locked --bins` from
the repository root for the SQL worker. Follow the disposable server and
PyIceberg steps in
`crates/crab-server/tests/demo_iceberg.py`. Open `team/private`, choose the
`iceberg-demo` branch and inspect `demo.events`. Compare the server sample
and local rows with PyIceberg before and after selecting the first snapshot.
Verify the historical view retains the full commit and snapshot ID on reload.

### Check repository navigation

Run `npm run test:browser -- --grep "repository tabs|open items|tab pinning|tab actions|tab menu|tab dragging|file tree"` for the focused checks.
For a live pass, use the [local server setup](../../crates/crab-server/docs/development.md)
and enable the [S3 listener](../../crates/crab-server/docs/s3.md#enable-the-s3-listener)
for Iceberg. In one repository, open a file at a line, a filtered issue list,
a pull request's **Files changed** view, a dataset split, and a table. Open
two of each. Enter distinct issue drafts and SQL queries. Revisit each tab at
phone width and check that the drafts and file explorer state stay separate. Check the URL and visible content together, then
select the active tab and use Back. Once loading settles, check the network
panel. Moving focus, pinning, reordering and filtering tabs should start no
repository requests. Drag tabs in both groups and refresh on an issue.
Verify the order, pins and active URL, and check that background files and
datasets stay unloaded. Close other tabs and verify that pins survive.

## Server-owned contracts

`src/lib/contracts.ts` is generated from the Rust types actually serialized or
accepted by the server. Sessions, public profiles, repository access lists,
organization membership/invitations, and team commands share these declarations.
Import wire records directly from `@/lib/contracts`; keep browser state and
presentation helpers with their feature. `lib/api.ts` owns transport and the
remaining browse records, not a second copy of the common identity/access types.

File inspection uses the generated `FilePreview` contract from `/file-preview`.
Its states distinguish inline text, size omission, binary content and unsupported
text encoding. Files over the 1 MiB inline limit show a neutral size notice;
metadata inspection does not reconstruct the file to determine its encoding.
The Git reader still fetches encoded pack entries for CRC verification; metadata
inspection does not imply a prefix-only storage read.
Symbols, copying and editing require actual inline text. Explicit preview tools
and downloads retain their own reads and limits. The tagged `/file` endpoint and
Diff's embedded-content shape remain separate contracts; the UI never retries
the old endpoint after a preview request fails.

`FilePreview.stored_size` describes the reconstructed Crab file or the stored
Git LFS object. The toolbar offers its download and the raw pointer at the
displayed commit. The browser streams downloads using the signed-in repository
session. Selecting **Preview** loads a recognized format from the same commit.
Parquet, models, textures, media, Photoshop documents and the generic file
inspector can use HTTP ranges. Whole-file previews enforce the format's size
limit before requesting the payload.

**GLB, glTF, OBJ and STL** open in a WebGL 2 viewer. Drag to orbit, shift-drag
to pan and scroll to zoom. Focus the model to orbit with arrow keys, zoom
with + or − and fit with Home. Use the front, top and right cameras to check
alignment. Toggle the grid, inspect the wireframe or play a glTF animation.
A banner identifies partial geometry. For more coverage, **Scan shape**
streams the displayed byte count once and samples up to 300,000 points.
Cancel to keep the initial preview. For glTF the scan covers positions in
the first primitive in local coordinates. OBJ and STL show geometry only.
glTF links resolve within the repository at the displayed commit.

**STEP/STP, IGES/IGS and IFC** share the 3D camera controls. Choose a
section axis and move the slider to expose the interior. Select the same
axis to restore the full surface. Click a part or search the parts menu by
name, number or IFC type and entity ID to isolate it. **Show all** restores
the assembly. Files imported as one body have no parts menu.

**Measure** shows the approximate straight-line distance between two surface
picks. Use Shift + arrow keys to move the crosshair, Enter or Space to mark
a point and Escape to exit. Arrow keys alone still orbit the camera.
Pick a third point to start again. XYZ gives the uncut selection's
axis-aligned dimensions in millimetres for STEP and IGES or metres for IFC.
Both readouts use triangles, so verify tolerances in the authoring tool.

The worker reads the complete file once, up to 40 MiB for STEP and IGES and
96 MiB for IFC. From 4 MiB, the viewer can show source points from the same
read while converting the surfaces. **Cancel** stops work and retains an
available sample. **Retry** starts a new read.

Above those limits, **Preview points** reads only the first 4 MiB of STEP
or IFC, or the last 4 MiB of IGES. It can show up to 120,000 source points.
The sampled region can miss geometry or contain no usable coordinates.
Points can overlap because placements are omitted. Sectioning, dimensions
and measurement require converted surfaces.

Switching repository tabs keeps completed models, camera and section
settings, and texture edits. Returning to a completed preview uses the
decoded data. Leaving during loading or conversion can interrupt that work
and require a new read on return.

Conversion uses [Margo](https://www.npmjs.com/package/@margoengine/brep)
and [web-ifc](https://github.com/ThatOpen/engine_web-ifc) locally. The
production build includes their notices under `assets/cad/`.

**WAV, FLAC, MP4 and MOV** use the browser's available codecs. Click a short
clip's waveform to seek. Long or streamed audio shows the live signal during
playback. Select the video's frame rate for fixed-interval steps. **Copy
timestamp** links to the displayed commit. **New issue at time** opens an
issue draft with the link. For stored files, select **Preview** to seek to
the linked moment.

For **EXR, HDR, TIFF, KTX2, DDS and TGA**, choose RGBA, RGB or a single
channel to inspect a mask. Fit shows the entire preview. 1:1, 2× and 4× use
the decoded pixels. Rotate, flip and **Export PNG** act on the displayed
channel at the decoded resolution. Zoom only changes the view. Reset restores
the initial view. Changes stay local and closing the preview discards them.

Use exposure controls on EXR and Radiance HDR. TIFF shows the first image.
Choose a mip level on DDS and KTX2. Changing levels reloads the preview and
resets the edits. The texture worker also decodes 2D DXT1/3/5 and grayscale
or true-color TGA.
For DDS over 4 MiB it requests the 128-byte header and one mip level.
The Photoshop inspector reads up to 1 MiB for PSD/PSB metadata and an embedded
JPEG thumbnail. Choose **Inspect layers** on eligible documents to composite
saved raster layers, change visibility and reset. For Illustrator, save a
PDF-compatible AI with optional layers to use visibility controls. Only the
composite is available if those layers were flattened. Changes stay in the
browser and can differ from the authoring application.

**FBX, USD, USDA, USDC, USDZ and Blender** open a searchable inventory of
hierarchy paths, meshes, materials and animations. **UAsset, UMap and Unity
Prefab** expose package or component details and dependencies, including
embedded Unreal thumbnails when available. The inspector never opens linked
projects. Use **Filter entries** and the section buttons to narrow the list.

Unknown binary files, including stored assets, use at most
64 KiB for signature, text and hex inspection. These budgets measure the
browser transfer. See the [server preview limits](../../crates/crab-server/docs/repository-apis.md#asset-previews)
for storage verification costs and supported variants.

Directory pages show logical sizes, LFS/Crab storage badges, and per-file
download links pinned to the returned page commit. These links and the file
toolbar opt into `download=true` for stored content. Configured browser CDN
delivery returns a signed redirect; previews retain their same-origin content
URL. Filename, size and badges require no payload hydration. Download controls
remain visible on mobile while commit columns yield their space.

Build the UI once, then use this checkout's external Cargo directory to check or
regenerate the contract:

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-WORKTREE" npm run contracts:check
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-WORKTREE" npm run contracts:generate
```

Replace `crab-WORKTREE` with the directory assigned to this checkout. Generation
is explicit; checking never rewrites the file. The server's normal library tests
and architecture CI also check freshness. `ts-rs` is a development dependency;
the production server has no generator or Node dependency. Serde JSON numbers
map to TypeScript `number`, and UUIDs to `string`. The generator owns formatting
of each declaration. TypeScript does not replace the server's input validation,
authorization, version, or replay checks.

The [enterprise coverage guide](../../crab/docs/architecture/enterprise-server-ui.md)
records implemented infrastructure, authority boundaries, and remaining delivery
gates. A common role type does not make organization/team membership a repository
grant, and this consolidation does not establish full GitHub Enterprise parity.

## Ownership

- `src/components/ui/`: owned shadcn/Radix primitives, explicit variants and
  accessible control behavior. Generate additions with the shadcn CLI using
  `components.json`, then review the generated source. Use the owned shadcn
  components for application controls. Use `FieldSelect` for form and filter
  dropdowns, including choices that clear a selection.
- `src/components/discussion/`: shared Markdown rendering, composer, search,
  metadata, mutations, conflict review, and permalink focus. Its `conversation/`
  owns one chronological reader, typed comment/review/activity cards, bounded
  windows, and the shared composer. `bulk/` owns page/range selection, versioned
  bulk state/metadata actions and uncertain-intent recovery for both list kinds.
  Lists, preparation and writes bind the stable repository UUID; queued selections
  cannot follow a reused owner/name route.
  Metadata deltas retain unrelated values; milestone search covers the native
  catalog. Bulk controls require current Triage capability. Markdown tests stay
  beside the renderer.
- `src/features/issues/`: issue models, routing, list, creation, detail and
  comments. `state.tsx` owns close-reason selection, reason changes and reopen
  actions beside the comment button. Failures preserve drafts and reject
  stale writes. Close/reopen can submit the current draft in the same native
  transaction; close-reason edits leave it unsubmitted. Not-planned closures
  have distinct header/list presentation and typed conversation events.
  `pins/` owns cards above the search list, sidebar pin/unpin, keyboard/drag ordering
  and recovery. Only current Write capability enables changes; confirmed failures
  require reload and uncertain responses retain their original submission.
  `src/features/pull-requests/` separates lists, creation, detail,
  conversation, commits, reviews, checks, and merge/recovery.
  `reviews/threads.tsx` keeps one inline draft per selected range: every open
  editor stays anchored to its lines, switching selection cannot discard typed
  feedback, and only Cancel or a successful post removes a draft.
  `pull-requests/rollups/`
  owns list check/review summaries in both workspaces; it uses native counts and
  captured source commit identity, with no per-row fetches or merge eligibility claims. PR detail retains
  draft/write state across tab switches and refreshes. Hidden panels pause
  conversation reads and close portaled menus; cached editors and pending writes
  stay mounted until their discussion unmounts.
- `src/features/repository/`: browsing, refs, tree, file rendering, commit details,
  and diffs. Preview engines, workers, and their tests stay under `files/`.
  `diff/workspace.tsx` owns one display bar for the whole comparison: a single
  path filter that also narrows the file tree, one Split/Unified choice applied
  to every file, hide-whitespace, hide-viewed, and a DiffsHub-style theme
  popover (appearance plus light and dark code-theme lists, shared with the
  global appearance controls). Split is disabled below 900px
  and the stacked layout scrolls the page to a selected file, so the diff cannot
  open off-screen behind the tree. `diff/tree.tsx` keeps **Changed files**, the
  file count, and Expand/Collapse icon actions in one compact header.
  `diff/file.tsx` keeps one filename header per
  file (the renderer's header is disabled), opens Markdown changes as rendered
  previews by default in commit and comparison diffs (PR reviews start on raw
  lines so comments stay addressable) with a Preview/Raw diff toggle, anchors inline review
  editors to selected lines, and reports API-omitted text separately from binary
  content with a link to the blob at that revision. Jumping to a review thread
  forces the raw diff so annotations stay addressable.
  `files/symbols/` owns parsing and the Symbols panel. `files/workspace.tsx`
  places that panel beside the source, aligned with the Code/Blame toolbar
  below the shared navigation and commit row. Its header stays aligned while
  scrolling. The shadcn Resizable divider supports pointer and
  keyboard resizing; narrow layouts stack the pane below source. File navigation
  and Code/Blame form one continuous sticky header with the explorer open or
  closed; the controls follow the navigation row's measured height. Scrolled
  navigation keeps the branch and path available and exposes **Top**.
  The file workspace and its portaled menus share Primer's light/dark palette,
  6px corners, thin borders, neutral hover fills, and blue keyboard focus.
  Explorer and Symbols panes start at 320px, with 16px viewer gutters. Search
  fields and tree/symbol rows use 32px sizing; file actions use 28px controls.
  The toolbar and content body own separate borders so scrolled side edges
  cannot bleed through the rounded toolbar corners. Joined actions keep a
  stable outline on hover. Explorer search shares the Symbols input component.
  The Symbols column retains its width when the viewer grows.
  Its outlined panel fits short outlines and scrolls longer lists internally.
  The viewer owns its right border; the transparent resize gutter avoids a
  stray stroke beside the commit row. Its resize control stays at the viewport
  midpoint across short/long files and scrolling. A compact sticky target
  preserves short card heights; mouse/touch hit areas expand to 24px/44px.
  Pointer capture, arrow-key resizing and double-click reset stay library-owned.
  Tree and Symbols dividers share a 3×24px grip, thin blue interaction feedback,
  and the viewport midpoint while scrolling, including when the footer appears.
  They share resize/reset instructions. Grab areas around the grip cover 24px for
  mice and 44px for touch without covering the tree's scrollbar;
  the tree preserves the pointer's grab offset while dragging. Symbols alignment
  uses layout offsets so a fractional transform does not shift its painted grip.
  The explorer uses Pierre Trees' colored `complete` icon set, matching the diff
  tree's file-type coverage while retaining the folder disclosure and folder mark.
  Both sticky sidebars stay inside the visible file workspace when the footer
  appears, keeping their headers and search controls reachable. Columns too
  narrow for the split place Symbols below the viewer.
  Tablet layouts retain separate tree, divider, and source columns;
  mobile layouts stack the tree above the file. Symbol and line-hash navigation
  scroll the document vertically without changing horizontal source scrolling.
  The symbol outline uses compact kind/name/line rows. Symbol details put
  **All symbols** beside Close, with inset hover targets, grouped definitions
  and references, and the current occurrence marked in the list.
  Details show full source-line previews in the selected code theme, with every
  matching identifier highlighted. Multiple uses on a line share a preview;
  reference counts include every occurrence. Parsing includes identifier uses
  outside calls and excludes comment/string text. Results match names within
  the current file; they do not resolve scopes, overloads, or other files.
  Breadcrumbs scroll horizontally while Copy path stays visible.
  File creation shares the repository tree workspace, with an inline filename
  and branch header. `files/code-editor.tsx` owns line numbers, undo history,
  indentation and wrapping controls, and draft preview for both Create and Edit.
  Source views, diffs, symbol previews, Markdown fences and the Create/Edit
  editor use [Highlights](https://diffs.com/docs#highlights). The editor uses
  incremental UTF-16 edits and viewport decorations while CodeMirror retains
  undo, indentation, selection and keyboard behavior. Filename and appearance
  changes replace only highlighting, preserving the draft and its history.
  Appearance includes the native Pierre palette and the existing palette choices.
  The shared highlighter initializes with Highlights, including preloads; do not
  initialize a second backend in the same browser thread. Highlights requires
  WebAssembly; the server CSP already permits `wasm-unsafe-eval`.
  The changed-file [Trees](https://trees.software/docs) model receives prepared
  paths, supports nested-path search and expand/collapse actions, and retains Git
  status colors and inline-thread counts. **Find in file tree** narrows navigation;
  **Filter by path** limits both the tree and diffs. Repository-wide **Go to file**
  still uses server search so unexpanded directories remain discoverable.
  Markdown previews resolve relative links against the draft's directory.
  Markdown files open in the Preview tab by default. Diff, discussion, issue/PR
  body, and editor previews share 1rem Markdown body padding; the full file
  preview keeps its wider page gutter.
  `files/commit.tsx` shares commit fields across the creation review dialog and
  existing edit/upload/delete panels; cancelling review preserves the draft.
- `src/features/settings/`, `releases/`, and `imports/`: feature screens with
  local forms and helpers. Labels and milestones own their selection controls.
- `src/app/`: bootstrap, session, error boundary, and appearance controls. The
  application applies the persisted light/dark/system choice before paint.
- `src/lib/`: shared HTTP transport, wire records, repository routes, formatting,
  code themes, and class merging. Feature consumers use the native HTTP APIs.
- `src/components/navigation/`, `request/`, and `layout/`: links, request/timing
  presentation, and pane resizing shared across features.
- `src/styles/globals.css`: canonical Geist semantic tokens, bundled fonts,
  Tailwind utilities and product layouts. Change semantic roles rather than
  introducing another theme or compatibility token names.
- `tests/browser/`: integration scenarios with shared fixtures under an explicit
  test owner. Assertions cover real rendered controls, keyboard continuation,
  stale responses, conflicts, permissions, timing widgets and merge recovery.

The remaining ownership and native model/query work is tracked in
`crab/docs/architecture/github-ui-parity.md` at the repository root. Advanced
filters need authoritative server predicates and counts; filtering one loaded
page cannot implement repository search.

Issue/PR search shares the native query grammar. Its combobox fetches authorized
repository suggestions and validation; it does not duplicate parsing in the
browser. The native response supplies UTF-16 replacement offsets. Keep input
focus while selecting suggestions and retain the settled request when focus
moves, so timing details cannot shift a clicked control.
Both lists group reaction sorting under **Sort → Reactions**. Arrow Right/Left
enters/leaves the submenu; Escape dismisses the menu. Sorting retains the query
and direction and discards the previous page cursor.
Issue navigation separates personal filters from Views, Projects, Milestones
and Labels. Save view stores the current query, sort and direction in the
account’s private server-backed collection for this repository. Views supports
create, edit, open and delete across sessions; conflicting edits retain the
draft until the user discards it and reloads. Mentioned opens repository-scoped
issue mention notifications; Recent activity sorts open issues by latest update.

State navigation and filter menus use joined buttons, with horizontal scrolling
for filters on narrow screens. Personal navigation uses a pencil for authored
work and a person for assignments. Shared Markdown editors retain their header
and minimum body height across Write/Preview, including the wrapped mobile toolbar.
Type `/` on a new line for alerts, fenced code, details, tables, task lists,
dividers, and emoji. In a repository, `@` searches collaborators, including
SSO group members with a current verified session, and `#` searches issues and
pull requests by number or title. Arrow keys move through suggestions,
Enter or Tab inserts one, and Escape dismisses the menu. Choosing a collaborator
or work item inserts a Markdown link that stays clickable in Preview and after
submission. Pasting an HTTP or HTTPS URL over selected text turns that text into
a link.
Use `/saved-replies` to insert an account snippet from **Account settings →
Saved replies**. A `%cursor%` marker places the caret within the inserted text.
Type `owner/repo#` to search a different repository. Pick the issue or pull
request to save a stable link. When posting plain cross-repository shorthand,
Crab binds it to a stable link if the author can see exactly one matching item.
Plain shorthand displayed in older text resolves under the reader’s access.
Issue, pull request, comment, and review composers support selecting, pasting
or dropping files. Upload entries can be retried or removed while editing.
Type `@org/team` to suggest a team from the repository's configured aliases.
Repository administrators can set these up with an organization owner under
**Settings → Team mentions**. The bell highlights unread mentions and opens
the account's private inbox. Group-backed repositories appear when the current
SSO session grants access. Open a discussion from its notification or mark the
notification read.

The Issues and Pull Requests search boxes highlight qualifiers, values, and
Boolean operators as you type. Press `/` to focus search or use **Add filter**
to browse available qualifiers without replacing the current query. Choose a
qualifier to see matching values from the server. Use the arrow keys to move
through suggestions and Enter or Tab to insert the highlighted choice. The
toolbar places **Open**, **Closed**, filters, and sort on one row. On narrow
lists, open **More filters** for the additional pickers. Screens at least 768px
wide show the list density switcher. Both lists use your saved density at any
screen width.

Use the primitive APIs directly: buttons contain icons with `data-icon`, inputs
with addons use `InputGroup`, menus compose their groups/items, and forms use
`Field`/`FieldGroup`. Use `Select` for styled option menus rather than browser
dropdowns. Workbench controls use these shared components, including search,
chart axes, schema actions, presets, and collapsible run history. Its CodeMirror
SQL editor is a custom `input-group-control` inside `InputGroup`, which owns the
single border and focus ring while CodeMirror retains completion and shortcuts.
The SQL heading owns the compact engine/format/encoding metadata; the repository
breadcrumb already identifies the file. Explain results use a dedicated plan
view: DuckDB diagrams preserve their exact monospaced whitespace and scroll
inside the pane, while SQLite retains its native step columns. Completed
results own their presentation mode, including after failed or cancelled runs.
Schema and result controls share a grid header track; column filtering sits
below that track so their separator lines stay aligned as controls wrap.
CSV/TSV previews up to the existing 50 MB in-memory budget decode Unicode BOMs,
otherwise prefer valid UTF-8 and interpret unmarked non-UTF-8 exports as
Windows-1252. The chosen encoding is visible in the workbench. Only the
in-browser query copy is normalized; Raw downloads retain the stored bytes.
Larger CSV/TSV files keep HTTP streaming and require UTF-8. JSON and Parquet
retain their existing streaming paths; Arrow and SQLite keep their isolated
in-memory paths.
The shared Button defaults to `type="button"`; mutations
must opt into `type="submit"`. Keep native permission, version and replay checks
in the server even when the UI disables an action.

The header's avatar menu opens profile settings and the personal repository
catalog. It also offers sign-out for SSO sessions. Git access has a separate
header control.

Organization pages live in `src/features/organizations/`. Browser links use
`/-/organizations/{name-slug}--{uuid}` and the same address with `/invitation`
for an offer. The first owner
is explicitly bootstrapped through the server's private management CLI; opening a
page never creates authority. People, pending invitations, recipient decisions
and profile settings use native organization APIs with version checks. Public
username search selects stable accounts. **Your organizations** in the account
menu includes live memberships and pending invitations, even for organizations
with no repositories. Invitation recipients can open their offers from
**Notifications → Organization invitations** or a shared link. Configured
email delivery uses the recipient's verified address and opt-in.

Organization owners can invite a member directly from **People** and review
pending or past invitations under **People → Invitations**. **Outside
collaborators** lists people outside the organization with direct repository
grants. Expand a person to see their roles and open the repository
access editor, or invite a collaborator with a public profile. Select people
and choose **Remove from all repositories** to review and revoke their direct
grants across the organization. A submitted removal can be recovered after
reload. From **Members**, select people and use the selection
menu to remove them from the organization or convert them to outside
collaborators. Removal revokes direct grants. Conversion keeps direct and
team-derived repository grants while ending organization and team membership.
**Settings** has
dedicated pages for the organization profile, member privileges, and repository
governance. The **Repositories** list links people with repository Admin access
directly to that repository's settings.

Visible teams can choose a **Parent team** when created. In **Team → Settings**,
review and confirm any change to that parent. The **Child teams** tab shows the
next level of the hierarchy. **Members** identifies people who belong through a
child team, and **Repositories** marks inherited grants.

When you maintain only one team in a proposed move, send a request from **Team →
Settings** or **Team → Child teams**. Use **Teams → Team requests** to review
incoming requests or withdraw one you sent. Inherited access updates when an
authorized reviewer approves the move.
**Notifications → Team requests** lists incoming requests from all your
organizations and links directly to each review.

When inviting a former member within 90 days of removal or conversion, choose
**Restore previous access** to bring back their former role and eligible team
and direct repository grants upon acceptance, or **Start fresh** to choose a
role for their new membership and discard archived grants.
From an organization repository, the organization name in the header links
back to the repository list when the current viewer can open the organization.
Repository administrators can check whether they can delete a repository in
**Settings → General → Danger Zone**. Organization owners can restore eligible
repositories from **Settings → Deleted repositories** for 90 days.
Organization owners can allow private forks in **Settings → Member privileges**.
Repository admins can then control new forks from **Settings → General → Forking**.
Readers can choose **Personal** from **Fork repository** while both policies
allow it. Organization owners can also fork into the organization. Personal
private forks use the source's access and rules. Member removal retires their
personal private forks, and an accepted restoration invitation can bring back
eligible forks.
Owners can change repository visibility from **Settings → General → Danger Zone**.
The standalone **Create a new repository** page at `/-/repositories/new` (also
at `/-/new`) shows the visibility choices for its selected owner. Under
**Settings → Member privileges**, organization owners can limit what visibility
members can choose when they create repositories. The standalone **Import a
repository** page at `/-/repositories/import` (also at `/-/import`) saves
destination visibility and repository property choices with the job. Another
organization owner can view those choices and resume from a shared import link.
The page uses the same frozen submission checkpoint and manual recovery as the
other import controls. A lost reply retains the original request UUID; changing
the organization or job URL never retargets that saved submission. Unverified
organization ownership blocks new imports instead of choosing a personal owner.
Signed-out visitors can find public repositories through **Browse public
repositories** and open their code, issues, and pull requests. Public
organization repositories also show their effective values in **Properties**.

The **Personal** catalog at
`/-/repositories/personal` lists repositories in the signed-in account's
namespace. Creating or importing from that view uses the same server-resolved
namespace. A user profile's **Repositories** tab at
`/-/users/{actor}/repositories` lists repositories in that user's namespace
that the viewer can read. The home catalog's **All accessible** view includes
personal, organization, and operator-managed repositories the account can read.
Its owner picker chooses Personal or an eligible organization for new
repositories and imports.

Open an organization's **Teams** tab to manage team members and settings.
A team's **Repositories** tab lists readable repositories with a grant for that
team, including forks that inherit the grant. Organization owners can open
**Manage team access** from an organization or team repository row to grant,
change, or revoke a role in that repository. Team and individual edits use the
same catalog revision. Reload team access after a conflict to see current grants
before editing again. Organization owners can grant access directly from a
team's **Repositories** tab and configure repository permissions under
**Settings → Member privileges**. The People tab filters active members
by name, role, and visible team. Owners can also search invitation history.

The pull request **Reviewers** picker searches people and visible teams with
repository access. Team rows show pending requests or link to the submitted
review. The notification inbox receives team review requests through the same
route as individual requests.
Enable code owner approvals under **Settings → Branches**. The PR merge panel
shows pending owner approvals and links to the base commit's CODEOWNERS file.
The Files changed tab shows which ownership rules apply.
The Reviewers sidebar identifies requests sent automatically when opening a
ready PR or marking a draft ready. Matching owners receive inbox notifications.
The file toolbar’s **Code owners** control shows current eligible owners and a
link to the matching rule in the CODEOWNERS file at the displayed commit.

The shared composer retains one original comment/state intent through uncertain
responses, metadata refresh and PR tabs. Retry original action recovers that
submission; newer text remains unsent. State replies need an explicit confirmed-
rejection marker before the controller releases an intent. A bare late permission
or routing error on a retry can follow a successful earlier commit. New comments
are checked against UTF-8 body and encoded request limits before submission.
Drafts remain available after archive, and
hidden responses cannot move the visible conversation.

Repository catalog entries carry their stable `id`. Repository mutations pass the
repository to `useMutation`; account/organization mutations pass `null`. Raw file,
branch, upload, settings and release writers send `X-Crab-Repository-Id` themselves.
The repository subtree is keyed by UUID so a reused owner/name cannot inherit an
old draft/controller. Preserve a queued action's UUID rather than replacing it
when the server reports `repository_changed`; an earlier attempt may have committed.

### Repository projects

The repository **Projects** tab provides template-based creation, saved table,
board and dated roadmap views, title/status/priority/state filters, typed custom fields,
project settings/README, archiving and reusable repository templates. Board cards
can move by dragging or through their accessible item editor. Every displayed
page has exact native counts and bounded pagination. Planning status is separate
from issue close state and PR merging.

`src/features/projects/` owns the workspace, templates, fields/views editors,
discussion membership controls, and sub-issue controls. Its command provider lives
above route loading: lost responses retain the original account/repository/UUID
and payload until native retry/cancellation resolves them. Forms retain their
original draft version. `components/ui/table.tsx` is the owned shadcn table.

Issue and PR metadata link directly to project memberships. Issue conversations
support creating/linking/reparenting sub-issues and show current completion
progress. Projects show current issue/PR titles/states, parent/progress, and linked
work. Draft conversion creates an issue and replaces its project draft in one
native transaction. Read users cannot manage projects; existing Write grants and
repository archival apply everywhere. Prepare existing Cells using the private
`cells prepare-projects` command documented in `crates/crab-server/CELLAR.md`.

Browser coverage is `tests/browser/projects.e2e.ts`; native coverage lives beside
`cells/repository/projects/` and `api/projects/`.

### Shared organization projects

The organization **Projects** workspace at `/-/organizations/{uuid}/projects`
coordinates work across repositories. Projects have a brief, delivery status,
health, lead, start/target dates, linked repositories, drafts, typed planning
fields, and saved table/board/roadmap views. Repository, planning-status and priority
filters query the native project collection; rows include current source titles,
states, assignees, parents, progress and linked work. Planning status remains
separate from closing an issue or merging a PR.

`src/features/projects/workspace/` owns the organization library, workspace and
source-aware item/repository editors. Shared selectors, views, settings and the
account-bound submission controller stay in `src/features/projects/`. Metadata
refresh keeps open editors mounted and waits for the confirmed project version
before enabling another write. A stale pagination cursor offers a first-page
reset that keeps the current filters. Item filters stay available during loading
and after a read error. In both project scopes, **Settings → Views** saves a
default priority for a view. The priority filter in the workspace can override
that default, and **Reset filters** clears the current work filters. Reopening
the saved view restores its defaults.
Project and organization planning dropdowns use the owned shadcn Select.
Project, custom-field and milestone dates use the shared DatePicker, composed
from the owned Calendar, Popover and Select. Dates remain nullable `YYYY-MM-DD`
civil dates; selecting or clearing a date never converts it through UTC. Start
and target controls constrain each other, and the native API validates ranges.

Current organization members can create Projects. Organization owners set the
default access in **Settings** → **Project policy**. Project administrators can
inherit that default or set a base role and individual, team, or outside
collaborator grants in **Manage access**. Outside collaborators must retain
direct access to an organization repository. Their library shows only Projects
explicitly shared with them. The creator in their original membership
incarnation and organization owners retain administrative access. Source
repository permissions still apply. Inaccessible work and history are redacted.
Repository UUIDs prevent name reuse from redirecting project references. Source
permissions are refreshed after enrichment, and native organization authority
is checked again before returning a composed response.

A team's **Projects** tab uses that same library and only shows readable
Projects with an explicit grant for the team. **Link a project** uses the
current Project revision and the standard submission journal to grant team
Read access. Organization owners and team maintainers with Project Admin
access can use the picker.

Organization-owned repositories show a **Linked projects** collection in
**Projects**. It lists shared Projects the viewer can read. Project editors
can search for and link an active Project from the same organization.
Project administrators can choose a **Default repository** under
**Repositories** → **Manage**. New issue drafts preselect it when writable,
and the editor offers any writable linked repository as an explicit choice.

When a linked issue moves, its row opens the current issue while planning edits
retain the stored project item and its history. A reader needs access to the
repositories along the transfer path to see the work. Filter by repository
includes published destinations and counts relocated work there.
Adding the moved issue again keeps its existing Project placement and shows an
already-linked message.

Shared projects link existing work, create issues in writable organization
repositories, and support draft notes. Open a saved draft note and choose
**Convert to issue** to publish it in a linked repository while keeping its
planning fields and item identity. Title/state saved filters and custom
project templates remain repository-scoped. Linking does
not migrate repository projects. Workflow
automation and cross-organization/personal project discovery are
separate features. Preparation and API contracts are in
`crates/crab-server/CELLAR.md`; browser proof is
`tests/browser/project-workspaces.e2e.ts`.

Issue Views reuse the Issues search, filter menus, sort, and pagination to preview
matching issues before saving. Apply a search with Enter or Search, then choose
Save view to name it. The saved-view selector opens private account views in place;
changes stay unsaved until explicitly saved. Cancel keeps the applied filters.
Notification navigation groups inbox states and management links in a sidebar on
desktop, with wrapping navigation on smaller screens. Active filter chips sit
with Repository and Reason controls; clearing one preserves the other filters,
and Clear filters preserves the selected inbox state.

Saved issue views offer 16 Lucide icons when naming or updating a view. The icon
is stored with the private account view and appears in the saved-view selector.
Existing saved views display the bookmark icon. The Saved view label, selector,
and Only you badge align in one row on desktop; mobile groups the label and
privacy badge above a full-width selector.

Markdown previews, discussions, and repository Markdown share Streamdown 2.8.1
with Highlights tokens and the selected code palette. The renderer follows
GitHub's Markdown presentation: one code-block surface with a language header
and copy control, cell-bordered tables without the wrapper card, GitHub-sized
inline code and headings, task-list checkboxes, and alert bars. The
`@streamdown/mermaid` plugin renders Mermaid fences with the active light or
dark palette; the plugin and the Mermaid runtime load only for documents that
contain a diagram. Streamdown's plugin name
and dark-token CSS variables retain its required `shiki` spelling; no Shiki
backend is initialized. Static mode renders
saved source literally, including unfinished syntax. Streamdown typography
owns lists, heading levels, tables, footnotes, and code layout. The renderer sanitizes HTML,
keeps the supported collapsible-details and alert forms, preserves scoped issue
references and repository-relative paths, and displays external images as links.
The merge queue shares the centered 1136px content limit used by Issues.

Release binary uploads share the existing per-account, per-tab release journal.
An ordered manifest freezes each UUID, expected version, name, effective type,
size and SHA256 before HTTP; Files and bytes remain in memory only. Reload never
replays uploads automatically. Reselect the original files and explicitly retry;
a mismatch sends nothing and a newer release version never replaces a saved
positive predicate. Current writer detail exposes complete unfinished ID/name/
version summaries after native preparation, so losing the tab checkpoint does
not hide all occupied slots. Explicit cancellation/removal uses those exact IDs
and freshly reviewed negative versions, including requests whose POST has not
arrived. Discarding browser storage does not cancel server work.

Issue/PR creation pages and the issue creation modal save attachment manifests
with their exact pending Markdown placeholders in the existing creation record.
A Ready response may replace only that still-present placeholder owned by the
exact current immutable manifest. Resetting a creation draft retires its old
in-memory transfers even when text is copied into the same mounted editor. An
ephemeral creation owner also binds initial hashing: typing and upload ACKs keep
it; only a successful durable reset rotates it. That owner is never serialized.
New creation commands wait for owned uploads before freezing an attempt; existing
uncertain commands remain immutable. Restored drafts
require the original file before manual retry; expired/collected native UUIDs do
not resurrect. Comment/edit/review drafts still have their existing in-memory
lifetime; this addition does not claim reload recovery for those editors.

Branch protection edits retain their original repository UUID, rule set and
version in same-tab storage. A saved proposal can be exported after repository
access changes. Before sending a replacement, the editor checkpoints the exact
rules and expected version. An uncertain response keeps that proposal locked.
Refreshing displays current rules and their version while the original stays
available for export or explicit local discard. Repository team access saves the
original organization and catalog revision with the proposed grants. Reloading
current grants leaves a pending proposal intact for comparison. A user must
explicitly discard it before opening a new edit against the current revision.
Direct member and OIDC group grants share an account- and repository-bound
proposal with the original catalog revision. The editor keeps a saved proposal
locked after a conflict or missing confirmation and displays current membership
on request. The same account can export the proposal after losing access.

Both upload owners use a bundled same-origin module worker and native WebCrypto
SHA256, serially. A worker keeps hashing off the UI thread; digest is not streaming
and may hold multiple full buffers for a 512 MiB release asset. Owner cancellation
terminates its worker and late results cannot publish a stale owner. No binary,
CSRF, credentials or grant URLs enter the new manifests or their exports. The
512 MiB peak-memory/cancellation and production-CSP gates require the actual paired
candidate; a mocked UI run alone is not that qualification. Closing the tab ends
local recovery; fresh tabs/browser sessions do not inherit these journals.
