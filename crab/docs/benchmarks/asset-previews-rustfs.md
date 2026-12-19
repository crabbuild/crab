# Crab Server asset previews on RustFS

```text
Generated asset
  ├─ Git LFS repository ────┐
  └─ Crab/Xet repository ──┴─→ server → browser preview
```

## Test setup

On 2026-12-18, Chrome 159 drove the repository file view on an Apple M2 Max
with 32 GB of memory. The server used a private disk-backed RustFS bucket on
loopback. Git LFS pushed generated assets to one repository.

A second repository
used native Crab pointers, chunks and shards. The tests used local trust,
generated assets and public test fixtures. No production repository or
cloud credentials were needed.

The final UI was a Vite production build served by a same-origin loopback proxy
with the server's content security policy. It forwarded the API to a debug
build of Crab Server at `a423da13de3`. No browser requests were mocked.
The server binary embedded an earlier iteration of the UI. A separate smoke
test opened a native GLB and EXR directly through that binary.

An initial native read during the first concurrent LFS upload failed while
the server was initializing its garbage collection fence. The server logged
`GC fence initialization is incomplete`. The same read succeeded on retry
after initialization. Keep that first-write race separate from steady-state
latency. The preview changes do not change server coordination.

## How to repeat

Install UI dependencies, build the UI before building Crab Server and install
Google Chrome. Use a local test server with a readable repository and assets
already pushed through Git LFS or native Crab. See the
[server setup](../../../crates/crab-server/README.md). From the repository
root, pass file page URLs from the same local origin.

```sh
node crab/scripts/e2e/verify_asset_previews.mjs \
  "$origin/team/files/blob/main/assets/fabrication.stl" \
  "$origin/team/files/blob/main/assets/linked.gltf" \
  "$origin/team/native/blob/main/assets/big.glb"
```

The script opens each pointer, checks for zero content requests, clicks
**Preview** and waits for controls, a decoded texture or finite media duration
plus two animation frames. It checks commit pinning, camera movement, PNG
export or playback and seeking, and page width at 390 CSS pixels.

It emits one
JSON line per file. Pass `--scan` before the URLs to exercise **Scan shape**
on eligible models. This can read gigabytes. Each scan must add one request.

Reported bytes are response body lengths from stored-content or blob requests.
Media playback can cancel open-ended requests, so media lengths are omitted.
To measure origin traffic separately, count completed operations and response
bytes on the server's S3 endpoint during each click-to-ready interval.

Count payload keys under `lfs/objects/` or `xorbs/` separately from receipts,
repository metadata, coordination and background operations. A browser Range
request can cause a complete storage block to be read and verified.

## Native GLB comparison

The same 288 MiB GLB contained 25,165,824 float positions in one primitive
with a small JSON manifest. Both runs below used the same earlier local
server build and object data. Each measurement is a single observation.

| Initial preview | Browser bytes | Storage block GETs | Storage block bytes | Time to controls |
| --- | ---: | ---: | ---: | ---: |
| Separate header, manifest and four bands | 4,195,296 | 6 | 341,575,000 | 13.07 s |
| Contiguous native sample | 4,194,304 | 1 | 67,163,601 | 2.43 s |

The contiguous sample shows the beginning of the first primitive. On a model
ordered by position this can show only part of the shape. The viewer labels
that limitation and offers a separate scan with the transfer size. A scan
streams records in a worker and retains at most 300,000 sampled points. The
[preview limits](../../../crates/crab-server/docs/repository-apis.md#asset-previews)
describe supported layouts, browser budgets and origin verification costs.

## Results against the checkout

The following observations use the final bundle and checkout build. For each
row the browser opened a new page in a shared browser context. The click
timer excludes navigation, pointer metadata and scrolling.

The first STL
also paid for loading the 3D viewer. Timing varies with cache state, disk
contention and hardware. These loopback observations cannot predict WAN
latency, production throughput or physical phone performance.

| Asset | Stored size | Browser bytes | Payload GETs | Payload HEADs | Origin payload bytes | Ready |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| LFS binary STL | 1.17 GiB | 6,553,684 | 4 | 4 | 6,553,684 | 1.72 s |
| LFS GLB | 288 MiB | 4,194,292 | 4 | 4 | 4,194,292 | 0.78 s |
| Native GLB | 288 MiB | 4,194,304 | 1 | 0 | 67,163,601 | 2.47 s |
| LFS GLB with a 2 MiB manifest | 290 MiB | 6,292,448 | 6 | 6 | 6,292,448 | 1.72 s |
| LFS OBJ | 44 MiB | 12,582,912 | 1 | 1 | 12,582,912 | 0.68 s |
| LFS ASCII STL | 21 MiB | 12,582,912 | 2 | 2 | 12,582,912 | 0.84 s |
| LFS glTF and linked buffer | 1.44 MiB | 1,513,050 | 2 | 0 | 1,513,050 | 0.65 s |
| LFS RGBA8 KTX2 | 85 MiB | 16,778,064 | 2 | 2 | 16,778,064 | 1.48 s |

No payload keys were listed, written or deleted by these previews. Including
all keys, the LFS STL interval saw 25 GETs, 4 HEADs, 8 LISTs and 12 PUTs.
The native GLB interval saw 13 GETs, 1 HEAD, 3 LISTs and 8 PUTs. Neither
window saw a DELETE. These totals include server background activity.
No derived previews were persisted.

The binary STL had 25,165,824 triangles. The initial 131,072 triangles in
four bands looked like disconnected rings. The same limitation applied to
the sampled GLB. Use **Scan shape** for an overview of ordered geometry.

Chrome rendered all 16 LFS cases and six native cases without page errors or
horizontal page overflow at 390 CSS pixels. The native subset covered small
and large GLB, OBJ, EXR, MP4 and WAV. The LFS cases also included linked
glTF, binary and ASCII STL, HDR, TIFF, Basis and RGBA8 KTX2, MOV and FLAC.

Exposure or channel changes affected canvas pixels and PNG downloads were
nonempty. A 2560 × 1440 PackBits TIFF with 4:2:0 YCbCr exposed a decoder
failure in the first run. The viewer now expands the shared chroma samples
before converting the strips to RGB.

A separate native interaction check sent an orbit key event on each of 60
animation callbacks for both GLBs and the OBJ. The median and 95th percentile
callback intervals rounded to 17 ms on each model. Orbit and a subsequent
1.1 seconds idle added no content requests. Callback intervals measure browser
scheduling and do not measure display or GPU latency.

MP4 and MOV used 95 seconds of H.264/AAC. WAV and FLAC used 320 seconds of
stereo audio. Playback, pause and seeking to the end succeeded. LFS media
metadata appeared in 0.38–0.58 seconds. Native MP4 took 3.58 seconds to show
metadata and 1.85 seconds to seek.

Two storage block GETs had already returned
90,663,944 bytes when metadata appeared for the 90,664,795-byte video.
Browser metadata preload does not bound storage traffic. A native seek can
also fetch a previously verified block again.

The STL scan preserved the original view when canceled. A completed scan took
2.83 seconds and one 1,258,291,200-byte range. The GLB and OBJ scans took
1.82 and 0.83 seconds. Each used one additional request. An invalid GLB
showed an explicit header error with the original download still available.

Switching KTX2 from mip 1 to mip 2 read an 848-byte header and the 4 MiB mip.
After a video frame step, a commit-pinned issue draft link reopened at
4.533 seconds. No issue was submitted.

## Scene, layer and engine inspection

A follow-up run exercised 13 Git LFS fixtures via the same server and a
rebuilt production UI. The browser opened the previews, exercised filters
or layer visibility, checked commit pinning and verified the page width at
390 CSS pixels.

Local controls fetched no additional content. The script
expects layered art with at least one switchable layer. It includes the
explicit **Inspect layers** action in its Photoshop measurements.

| Asset | File bytes | Browser and origin payload bytes | Payload GETs | Payload HEADs |
| --- | ---: | ---: | ---: | ---: |
| USDZ with a large texture | 50,387,944 | 65,536 | 1 | 1 |
| PSB with three layers | 4,844,122 | 2,484,824 | 2 | 2 |
| Unreal Engine Blueprint | 138,117 | 138,117 | 2 | 2 |

- Blender 4.3 generated a compressed project and a binary FBX with a parented
  mesh, a material and an action. The browser showed the assembly path,
  material and animation in both files.
- OpenUSD generated ASCII and binary layers and two USDZ packages. The
  browser displayed a mesh, its material binding and two time samples. The
  large package skipped the texture and read only the root layer prefix.
- Two PSB files, one PSD and a synthetic PDF-compatible AI fixture with PDF
  optional content groups passed pixel comparisons before hiding a layer,
  after hiding it and after reset. The AI test does not cover Illustrator's
  private editing data or a native Illustrator save.
- Unreal fixtures came from UAssetAPI revision `8a9f3d7`. The UE 5.7
  Blueprint exposed an embedded thumbnail and imports. The unversioned
  Entry map showed name-table candidates. A text prefab from the Rivet
  Unity demo at `78336a1` exposed its object name, components and GUIDs.

These additional cases used LFS. Native storage qualification covered the
six cases above. No third-party project files are included in the repository.

## Engineering and CAD previews

The CAD run used the rebuilt debug Crab Server with its own **embedded**
production UI and normal content security policy. Its index matched the UI
build byte for byte. Chrome opened private repository file pages on
loopback. A counting proxy between Crab Server and RustFS recorded storage
requests. The Git LFS repository contained both sets of fixtures and an
invalid STEP file.

| Asset | Bytes | First interaction | Surfaces ready | Triangles | XYZ extents |
| --- | ---: | ---: | ---: | ---: | --- |
| STEP bearing | 127,747 | 892 ms | 927 ms | 2,552 | 80 × 80 × 48 mm |
| IGES bearing | 152,523 | 844 ms | 877 ms | 1,904 | 80 × 80 × 48 mm |
| IFC building | 26,511 | 844 ms | 876 ms | 756 | 20 × 16 × 10.5 m |
| STEP array | 29,974,511 | 855 ms | 5,303 ms | 551,232 | 1,644 × 1,092 × 48 mm |
| IGES array | 32,943,510 | 868 ms | 7,316 ms | 377,568 | 1,644 × 1,092 × 48 mm |
| IFC tower | 8,639,176 | 1,372 ms | 1,405 ms | 233,712 | 108 × 80 × 126 m |

Times are individual observations from clicking **Preview** through two
animation frames after the corresponding controls appeared. First interaction
means the Fit control was available. For the two arrays this was an
interactive sample of raw points without assembly placement. Surfaces ready
means sectioning was available. These measurements include browser automation
overhead. They do not predict WAN latency, peak memory or mobile GPU throughput.

- Open Cascade via cadquery-ocp-novtk 8.0.1.1.0 wrote a drilled base, two
  annular shells and twelve rollers, then 18 × 12 copies on a 92 mm pitch.
  The STEP array retained 3,240 parts. This IGES export imported as a single
  surface model. Both matched the design extents. Picking the inner ring
  showed 31.961 × 31.9805 × 40 mm for a nominal 32 mm outside diameter,
  illustrating the approximation from triangulation.
- The generated IFC4 files used millimetres, product placements, columns
  and slabs. IfcOpenShell 0.9.0.post1 read the files back. The tower had
  36 storeys and 19,476 products. The viewer isolated a column measuring
  0.55 × 0.55 × 3.2 m.
- Opening a pointer caused zero browser payload requests. Each completed
  preview used one commit-pinned full GET, one matching LFS payload GET
  and zero payload HEADs, LISTs, writes or deletes. The table's bytes apply
  to both the browser and storage payload. Other Git, authorization and
  background coordination traffic is excluded. Sectioning, rotation,
  isolation, measurement and fullscreen required no more content reads.
  Canceling after the STEP point view retained the points. Retry made one
  new GET. An invalid STP displayed a format error. The 390 CSS pixel
  viewport had no horizontal overflow.

Pass the CAD blob URLs to the same verification script above to check
commit pinning, request counts, sectioning, part isolation when available,
orbit and mobile width. The small planar IGES and two-product IFC regression
fixtures are in `packages/ui/tests/fixtures/`. The large generated files
are excluded from the checkout.

## Tab restoration and bounded CAD reads

The follow-up used a fresh loopback RustFS bucket. A production UI proxy
forwarded API requests to Crab Server and preserved the server CSP. The
native fixture used Crab CLI to generate pointers, shards and xorbs.

The test server used a storage prefix, so the fixture's shared shards and
xorbs were copied under that prefix before catalog adoption. These setup
writes are excluded from preview costs.

Chrome switched to Issues and returned to the same file tab. The cut at
51% matched the original canvas image after restoration for both arrays
and the tower. Keyboard orbit still changed the image. On the IGES plane,
Enter, Shift + Right, a tab switch and Enter completed a 5.3246 mm
measurement.

In a 320 CSS pixel touch viewport the smallest section or
ruler control measured 44 pixels. For a 3,072 × 2,048 TGA, selecting red,
flipping horizontally and rotating clockwise produced a 2,048 × 3,072
PNG after returning. The first two vertical pixels were opaque gray 170
and 85, including the mask from the originally transparent pixel.

| LFS asset | Payload bytes | Preview | Renderer RSS before / peak |
| --- | ---: | --- | ---: |
| STEP array | 29,974,511 | Surfaces | 192 / 669 MiB |
| IGES array, one body | 32,943,510 | Surfaces | 194 / 814 MiB |
| IFC tower | 8,639,176 | Surfaces | 191 / 357 MiB |
| STEP plant, 60,655,904 bytes | 4,194,304 | First source points | 192 / 200 MiB |
| IGES plant, 66,113,658 bytes | 4,194,304 | Last source points | 193 / 233 MiB |
| IFC district, 115,879,507 bytes | 4,194,304 | First source points | 191 / 222 MiB |

Each surface used one full payload GET. Each oversized file required an
explicit second action and used one HEAD and one 206 GET at RustFS. No
other LFS payload operations occurred. Samples use the pinned file directly
and retain zero additional bytes in object storage. They can miss entire
parts.

Renderer measurements sampled the largest RSS among the initial
Chrome renderer PIDs every 175 ms from before Preview through interaction.
They include the page, exclude the GPU process and may miss short peaks.
In particular, the geometry caps apply to the assembled mesh. A single
body can consume significant memory inside the tessellator before that
check. Keep the conversion limits.

In a separate run the proxy added 100 ms latency and paced stored payloads
at 25 Mbit/s. The STEP array exposed interactive points in 2.37 s and
surfaces in 15.25 s from the same request. The larger STEP plant gave a
point preview in 2.68 s. This simulates a slow payload link only. No
physical phone or public WAN was used.

Native pointers used one 4 MiB browser range each for the STEP plant,
IGES plant, IFC district and 108 MiB GLB. Counting only shards and xorbs,
each used one HEAD and three GETs, including a 12-byte range, with no
LIST, PUT or DELETE.

Origin totals were 17,063,396, 13,902,023, 32,885,650
and 67,472,723 bytes respectively. Verification and compression make these
totals dependent on the storage layout. Tab restoration used no further
content requests. A precomputed mesh could preserve placement and reduce
client conversion time, but would require generation, retention and
authorization for each derivative. This preview generates none.
