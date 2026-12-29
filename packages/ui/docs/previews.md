# Preview files at a commit

Choose **Preview** to open a recognized format at the displayed commit.
Use the toolbar to download the stored file or its raw pointer.

![The file page requests file-preview through the API client. Inline text enables Code, and supported assets can load separately.](../../../diagram/crab-server/file-preview.svg)

## Follow one preview

1. Open a texture on `main`. [FileView](../src/features/repository/files/index.tsx)
   requests `file-preview` with the revision and hex-encoded path.
2. In the response, find `commit` and `preview.state`. The commit pins later
   reads even if someone pushes to `main`.
3. Change mip levels. Check that the content requests keep the same commit.
   Otherwise the header and pixels could come from different versions.

Compare [server response tests](../../../server/src/api/tests/preview.rs)
with the [format viewers](../src/features/repository/files/previews/).

## Inline text and downloads

Only inline text enables symbols, copy and edit. Binary content, unsupported
encoding and size omission have separate states. Above 1 MiB, the UI shows
a size notice.

- Metadata inspection skips reconstruction for encoding detection. Git
  still reads encoded pack entries for CRC verification.
- A preview error never triggers a retry through `/file`. Diff content
  also has its own contract.
- `stored_size` describes the reconstructed Crab file or stored LFS object.
  The browser streams downloads with the repository session.

Directory rows show logical sizes and storage badges without hydrating files.
On phones, download links stay visible as commit columns disappear.

```text
Displayed commit
  ├─ Preview  → same-origin URL → range or size-checked full read
  └─ Download → download=true   → signed redirect if CDN delivery is on
```

Parquet, models, textures, media, Photoshop and binary inspection can use ranges.
Limits below measure browser transfers. See [server verification costs](../../../server/docs/repository-apis.md#asset-previews).

## Models and cameras

GLB, glTF, OBJ and STL open in WebGL 2. Try the grid, wireframe, front,
top or right camera, or play a glTF animation. Focus the viewer for keyboard controls.

| Action | Pointer | Keyboard |
| --- | --- | --- |
| Orbit | Drag | Arrow keys |
| Pan | Shift-drag | |
| Zoom | Scroll | + or − |
| Fit | | Home |

A banner identifies partial geometry. For more coverage, **Scan shape**
streams the displayed byte count once and samples up to 300,000 points.
Cancel to keep the initial preview. For glTF the scan covers positions in
the first primitive in local coordinates. OBJ and STL show geometry only.
glTF links resolve within the repository at the displayed commit.

## CAD assemblies

STEP/STP, IGES/IGS and IFC share the 3D camera controls.

| Tool | How to use it |
| --- | --- |
| Section | Choose an axis and move the slider. Select the axis again to restore the surface. |
| Parts | Click a part or search by name, number, IFC type or entity ID. **Show all** restores the assembly. Single-body imports omit the menu. |
| **Measure** | Pick two surface points for straight-line distance. Pick a third to start over. |
| XYZ | Read the axis-aligned dimensions of the uncut selection. |

Move the crosshair with Shift+Arrow. Press Enter or Space to mark a point,
or Escape to exit. Arrow keys alone orbit the camera.

Distances and dimensions use triangles. Verify tolerances in the authoring tool.

### Conversion limits

| Format | Full conversion | **Preview points** above limit | XYZ units |
| --- | --- | --- | --- |
| STEP, STP | 40 MiB | First 4 MiB | mm |
| IGES, IGS | 40 MiB | Last 4 MiB | mm |
| IFC | 96 MiB | First 4 MiB | m |

The worker reads the file once. From 4 MiB it can show points during conversion.
**Cancel** retains an available sample. **Retry** starts another read.

Point previews show up to 120,000 source points without placements. Samples
can overlap, miss geometry or contain no usable coordinates. Sectioning,
dimensions and measurement require converted surfaces.

Conversion uses [Margo](https://www.npmjs.com/package/@margoengine/brep)
and [web-ifc](https://github.com/ThatOpen/engine_web-ifc) locally. The
production build includes their notices under `assets/cad/`.

## Audio and video

WAV, FLAC, MP4 and MOV use available browser codecs.

- Click a short clip's waveform to seek. Long or streamed audio shows the live signal.
- Set the video frame rate for fixed-interval steps.
- **Copy timestamp** links to this commit. **New issue at time** adds that link
  to a draft. On a stored file, select **Preview** to seek to it.

## Textures and images

Choose RGBA, RGB or a single channel. Fit shows the whole preview.
1:1, 2× and 4× use decoded pixels. Rotate, flip and **Export PNG** apply to
the displayed channel at decoded resolution, independent of zoom.

| Format | Controls and limits |
| --- | --- |
| EXR and Radiance HDR | Adjust exposure. |
| TIFF | Inspect the first image. |
| DDS and KTX2 | Choose a mip level. Changing levels reloads the preview and resets edits. |
| DDS | Supports 2D DXT1/3/5. Above 4 MiB, read the 128-byte header and one mip level. |
| TGA | Supports grayscale and true color. |

Reset restores the initial view. Closing the preview discards local edits.

### Photoshop and Illustrator

- **PSD/PSB** reads up to 1 MiB for metadata and an embedded JPEG thumbnail.
  Choose **Inspect layers** on eligible files to composite saved raster layers,
  change visibility or reset.
- **AI** requires a PDF-compatible file with optional layers for visibility
  controls. Flattened files show only the composite.

Changes stay in the browser and may differ from the authoring application.

## Scene inventories and binary inspection

**FBX, USD, USDA, USDC, USDZ and Blender** open a searchable inventory of
hierarchy paths, meshes, materials and animations. **UAsset, UMap and Unity
Prefab** expose package or component details and dependencies, including
embedded Unreal thumbnails when available. The inspector never opens linked
projects. Use **Filter entries** and the section buttons to narrow the list.

Unknown binary files, including stored assets, use at most
64 KiB for signature, text and hex inspection.

## Switching tabs

Switching repository tabs keeps completed models, camera and section
settings, and texture edits. Returning to a completed preview uses the
decoded data. Leaving during loading or conversion can interrupt that work
and require a new read on return.

[Back to the UI README](../README.md)

## Preview Agent changes

1. In **Agents**, open a completed Develop session. The conversation and
   [review pane](../src/features/agents/review.tsx) scroll separately on
   wide screens. On smaller screens choose **Review changes**. Return to
   **Conversation** to keep typing the same draft.
2. Choose **Preview app**. For a saved HTML change, select the file, try
   its native controls, switch to phone width or reset the view.
3. With offline browser access, you can also preview changes to scripts
   or styles using an existing page. Choose **Other page in checkout**
   if the file selector appears. Enter a repository-relative HTML path
   such as `public/index.html`. Crab checks the page at the session's
   original commit and applies the reviewed changes.
4. Choose **Run in offline browser** to run JavaScript on a disposable
   guest. Click the image or move the marker with the arrow keys and press
   Enter. Shift moves one pixel at a time. Each click requests a fresh
   screenshot. **Close live preview** returns to the page selection.
5. Choose **Back to changes**. Check the exact contents, command exits and
   draft PR text before approving publication. Opening a preview clears
   the approval checkbox.

The [preview](../src/features/agents/preview.tsx) uses the saved HTML text
in an opaque sandbox. Inline CSS, disclosures, checkboxes and selectors
can respond to input. Scripts, external assets, navigation and submissions
are disabled. This view cannot build a React app or connect to a server.

The frame closes when the tab is hidden or after one minute at most.
Opening checks session access and revision. An open preview rechecks every
15 seconds, up to four session reads per minute including the initial check.
Changing the viewport or resetting the frame makes no model or Git request.

The [offline browser](../src/features/agents/live-preview.tsx) runs the chosen
page and its local assets without a build or a backend. It can read files in
the captured checkout. Use only the approved synthetic repository. Avoid
entering secrets. Only pixels cross back to the review pane. The preview
shares the pane's minute, allows 12 clicks and uses one of three starts per
session. If the server gives an earlier deadline, the screenshot disappears
at that deadline even while waiting for another frame.
A follow-up or publication closes the live view. After losing
access, leave the preview and check the session before trying again.

In a conversation, expand **Limits** for usage and provider details.
Collapse **Tool activity** to focus on the answer. The follow-up box stays
below the transcript. Send with Ctrl+Enter or Command+Enter.

Run the [browser scenarios](../tests/browser/agents.e2e.ts) from `packages/ui/`
with `npm run test:browser -- tests/browser/agents.e2e.ts`.
