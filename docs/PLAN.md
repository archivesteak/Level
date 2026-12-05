# Level: plan

Level is a map engine for apps, written in Rust. It does the job MapLibre Native does: vector-tile maps with styles,
labels, markers, a camera and gestures, on Android, iOS and desktop. It is **not** a drop-in replacement. Its API,
style format and internals are designed fresh, around what a modern app needs:

- **Native SDKs that feel native.** A Compose-first Kotlin SDK and a SwiftUI-first Swift SDK, each with that
  platform's own gesture physics. There is also a Rust API for desktop.
- **One GPU renderer everywhere.** wgpu drives Vulkan or GLES on Android, Metal on iOS, DX12, Vulkan or Metal on
  desktop, and later WebGPU on the web.
- **Built for 120 Hz.** All tile work runs off the render thread. Uploads have a per-frame budget. The engine draws
  nothing when idle.
- **A readable, typed style format.** JSON with comments and real expressions (`class in ['primary', 'secondary']`),
  not nested arrays. It supports themes that animate, transitions and feature state, and it has a JSON Schema, so
  editors can autocomplete and validate.
- **Small and safe.** About 5 MB per Android ABI. A Rust panic never crashes the host app.

**HazardGrid** (`../HazardGrid`) is the first app built on Level. Its Mono style, pins and theme live in HazardGrid.
Nothing app-specific goes into Level.

Status: plan, 2026-09-24. Every version below was checked on that date. Repo: `archivesteak/Level` (private).

---

## 1. What "done" means for 1.0

| Area | Bar |
|---|---|
| Rendering | Vector tiles (MVT) with background, fill, line, symbol (text + icons) and circle layers. Data-driven and zoom-driven styling, feature state, animated transitions and themes. Crisp at every zoom, rotation and screen density. |
| Smoothness | 120 fps while panning, pinching, rotating and flinging on a Pixel 9 and a ProMotion iPhone. 99th-percentile frame time ≤ 8.3 ms on the scripted fly-through, and under 1% of frames dropped. |
| Old devices | 60 fps on an API 24–28 Android phone with OpenGL ES 3.0 and no Vulkan. |
| Feel | Gestures match each platform's own maps: Android fling curve and touch slop; UIKit recognisers and scroll deceleration on iOS. Double-tap, two-finger tap, one-finger zoom, and rotation with snap-to-north. |
| Labels | Text follows roads. It never overlaps or flickers, fades in and out, stays upright, and avoids markers. Labels are localisable. |
| No blank map | While tiles load, the map shows the nearest loaded coarser or finer tiles. Nothing flashes to the background colour. |
| Data | Remote vector tiles (TileJSON or URL template) and GeoJSON sources that can be updated at runtime, with clustering. Rendered-feature queries and tap events. |
| Extras | A location puck with an accuracy circle and heading, snapshots (offscreen images), attribution, and accessibility hooks. |
| Start-up and idle | First frame from cached tiles ≤ 350 ms after the map view appears. 0 frames and 0 wakeups when nothing moves. |
| Size | `.so` ≤ 5 MB per Android ABI. |
| Robustness | Survives backgrounding, rotation, memory pressure, and bad or corrupt tiles. Falls back from Vulkan to GLES on bad drivers. A panic becomes an error state, never a crash. |

After 1.0 (§11): PMTiles, raster tiles, offline packs, pitch and 3D extrusions, terrain, globe, heatmaps, custom layers,
web, and Kotlin Multiplatform bindings.

---

## 2. Key decisions

These come from four research passes with prototypes and measurements on real OpenFreeMap tiles.

| Decision | Choice | Why |
|---|---|---|
| GPU API | **wgpu 30.0.1** | One renderer for every platform, with WebGPU as a later bonus. Measured at about 2.9 MB in an arm64 `.so`. |
| Android backend | **Vulkan** on API ≥ 29 with Vulkan 1.1 hardware, unless the device is on the denylist or has a crash canary. **GLES 3.0** otherwise. | Old Android Vulkan drivers are unreliable, and wgpu can't have both backends on one surface. |
| Antialiasing | **4× MSAA** in transient (on-chip) memory on Vulkan/Metal, **plus** analytic antialiasing in the shaders for lines, text and circles. GLES skips MSAA. | MSAA resolves on tile-based GPUs for almost nothing. On GLES it would cost two extra full-screen copies, and the analytic antialiasing keeps it looking nearly the same. |
| Tile decoding | **Our own zero-copy MVT decoder**, which reads only the layers and keys the style uses | Measured 0.31 ms per downtown tile, vs 10.8 ms for mvt-reader 2.5 and 4.5 ms for geozero 0.15. geozero also panicked on corrupt input. |
| Polygons | **earcut 0.4.11** | 0.78 ms per tile, vs 2.0 ms for earcutr and 4.1 ms for lyon. Robust on real data. |
| Lines | **Our own extrusion geometry**, with widths evaluated in the shader | Zooming never re-tessellates, and casings reuse the same buffer. lyon bakes widths into its geometry. |
| Tile clipping | **Stencil mask per tile** | Handles tile buffers, parent/child fallback, overzoom and rotation, with no CPU clipping. |
| Text shaping | **harfrust 0.13.3 + skrifa 0.46.2** | The official HarfBuzz port. It handles GPOS kerning, marks and ligatures; fontdue ignores GPOS kerning. |
| Glyphs | **SDF atlas**: ab_glyph_rasterizer 0.1.10, sdf_glyph_renderer 1.1.0, etagere 0.3.0 | Robust with overlapping contours. Halos come free. Sharp at any scale and rotation. |
| Placement | **Our own**: uniform collision grid, cross-tile label IDs, throttled placement, 200 ms fades | No maintained crate exists. The grid measured 0.2 ms per pass vs 1.3 ms for rstar. |
| Style | **Level Style**: JSONC plus a small expression language, themes as palette overrides, a JSON Schema generated from the Rust types | Readable, typed and editor-friendly. Theme switches animate colours without rebuilding geometry. |
| Bindings | **C ABI (cbindgen 0.29.4) + hand-written JNI (jni 0.22.4)** over one Rust API module. Kotlin and Swift SDKs sit on top. | JNI measured 9 ns per call and 0.37 µs per callback, vs 82 ns and 28–33 µs through UniFFI/JNA. UniFFI can't pass an Android `Surface`. The C ABI also leaves the door open to Flutter and React Native later. |
| Networking | **The host platform fetches**: OkHttp 5.5.0 on Android, URLSession on iOS; ureq on desktop. Level decides what, when and in which order. | Adds 0 KB on mobile, instead of 1.2–2.4 MB for Rust HTTP+TLS. Proxies, VPNs and HTTP/2/3 work natively. |
| Disk cache | **Plain files** in the OS cache folder, LRU by size | Adds 0 KB (redb would add 465 KB, SQLite 1.2 MB). Tile URLs are versioned, so no revalidation is needed. |
| Android host | **SurfaceView** (`AndroidExternalSurface`, zOrder Behind) for live maps; snapshots for maps inside scrolling content | Lowest latency, with its own compositor layer. Compose UI draws on top of it correctly. |
| iOS host | `UIView` backed by a `CAMetalLayer`; `CADisplayLink` at up to 120 Hz on the GPU thread | wgpu takes the layer directly. |
| Gestures | Android: our recogniser in Rust, using the device's `ViewConfiguration` values. iOS: UIKit recognisers. Both: camera maths and momentum in Rust. | Native thresholds on each platform and correct cooperation with system gestures, with one camera and physics core. |
| Threads | **One GPU thread** for all maps and snapshots, a **worker pool** for tile work, and an **IO thread** for fetch callbacks | wgpu's surface `configure` waits for the whole device to go idle, so all GPU work goes through one thread. |
| Colour | Blend in gamma space on a non-sRGB target view | Colours and text weight match design tools and the platform UI exactly. |
| Precision | Camera in f64. Each tile's matrix is computed relative to the camera in f64, then cast to f32. Vertices are i16. | f32 world coordinates shake by about 27 px at z20; Galileo shows this. |

**Not used:** MapLibre (not as a dependency or as a reference; algorithms come from first principles and published
papers), Galileo (last release 14 months ago, on wgpu 24, with a precision flaw its maintainer calls architectural),
lyon, UniFFI/JNA, reqwest/rustls on mobile, SQLite, tokio.

---

## 3. Repository layout

```
Level/
  Cargo.toml                 workspace: shared lints, release profiles
  crates/
    level-style/             Level Style: model, JSONC parser, expression language, compiler, JSON Schema
    level-core/              pure logic, no GPU/IO/threads: geo + camera, tile maths, MVT decoder,
                             fill/line/symbol/circle geometry, GeoJSON tiling + clustering, text shaping + layout,
                             collision + placement, gestures + physics, animation curves
    level-render/            wgpu renderer: pipelines, WGSL shaders, GPU buffers, atlases, offscreen snapshots
    level/                   runtime + public Rust API: Engine, Map, sources, GPU thread, workers, scheduler,
                             caches, events; optional `winit` feature for desktop apps
    level-ffi/               C ABI + JNI over the public API → cdylib (Android), staticlib (iOS), generated header
    level-viewer/            desktop dev app (winit + egui): style hot reload, debug overlays, benchmarks
  platform/
    android/                 Gradle build: :level (Kotlin SDK + Compose + OkHttp fetcher + cargo-ndk task), :demo app
    ios/                     Swift package "Level" (XCFramework + Swift SDK + SwiftUI), LevelDemo app
  styles/                    built-in styles for the OpenMapTiles schema: level-light.jsonc, level-dark.jsonc
                             + level-style.schema.json (generated)
  assets/fonts/              default label fonts: Noto Sans subsets (Latin, Latin Extended, Greek, Cyrillic)
  tests/render/              render tests: <case>/style.jsonc + camera + expected.png, run headless
  fixtures/                  test tiles (Portland z10–z14), GeoJSON, fonts
  scripts/                   build-ios.sh, fetch_fixtures.py, run_render_tests
  docs/                      PLAN.md (this file), STYLE.md (style spec, written in L2), ARCHITECTURE.md
  .github/workflows/         CI (§8)
```

Names:

| Where | Name |
|---|---|
| Rust crates | `level-*` |
| C prefix | `lvl_` |
| Kotlin package | `com.monogon.level` (Maven coordinates later: `com.monogon:level`) |
| Swift module | `Level` |

---

## 4. Architecture

### 4.1 Threads and data flow

```
 App main thread (Compose / SwiftUI / winit)
   │ commands: surface, touches/gestures, camera ops, style edits, source data, feature state, theme
   ▼  (lock-free queue; never blocks the UI)
 ┌────────────────────── GPU thread (one per process) ──────────────────────┐
 │ vsync tick → apply commands → gestures/animations → tile wishlist        │
 │ → upload ready buckets (per-frame budget) → placement (≤10 Hz)           │
 │ → symbol/circle instances → encode → present;  snapshots, surface config │
 └──────────┬─────────────────────────────────────────────▲─────────────────┘
            │ tile jobs (priority, cancel)                │ ready buckets
            ▼                                             │
 ┌──── worker pool (2–3 threads) ──────┐    cache miss   ┌┴── IO thread ──────────────────┐
 │ disk cache → gunzip → decode        │ ──────────────▶ │ fetch() → host platform         │
 │ → style-driven bucket build         │ ◀────────────── │ (OkHttp / URLSession / ureq);   │
 │   (fills, lines, symbols, circles)  │      bytes      │ completions come back           │
 │ → shaping + glyph SDFs; GeoJSON tiling│               │                                 │
 └─────────────────────────────────────┘                 └─────────────────────────────────┘
 Events (click with features, camera changed/idle, snapshot ready, errors) → queue → wake() → host drains on main thread
```

- **Engine.** One per process. It owns the wgpu instance, device and queue, the worker pool, the caches, the
  font/glyph/icon atlases and the pipeline cache. It is created at app start, off the main thread, and pre-warms
  pipelines and Latin glyphs. Device creation measured 70–200 ms on desktop; expect a few hundred ms on phones.
- **Map.** One per map view. It holds a surface, a camera, gesture state, a style instance with runtime edits and
  themes, source data, feature state and label placement state. Maps are cheap, so there can be many.
- **Frames happen only when something changes.**
  - Android vsync comes from `AChoreographer` on the GPU thread's `ALooper` (NDK API 24+). The engine asks for 120 Hz
    with `Surface.setFrameRate` while moving (API 30+).
  - iOS vsync comes from a `CADisplayLink` on the GPU thread's run loop, with `preferredFrameRateRange(80…120)`.
    Apps set `CADisableMinimumFrameDurationOnPhone`.
  - Animations use the vsync target present time, never the wall clock.
  - Present mode is `Fifo` with frame latency 1.
- **Web later.** The worker and GPU-thread abstractions don't assume OS threads, so a single-threaded or web-worker
  backend can be added.

### 4.2 Coordinates and camera

- **Units.** Web Mercator in normalised 0..1 coordinates, stored as f64.
- **Zoom convention.** 512-px tiles: world width = 512·2^zoom logical px. Range 0–22.
- **Camera.**
  - State: centre, zoom, bearing, pitch, and **padding** (the visual centre sits in the padded area, and padding
    animates).
  - Constraints: min/max zoom, max bounds, min/max pitch.
- **Per-tile matrices.** The tile's origin relative to the camera is computed in f64, then the matrix is cast to f32
  and passed through a dynamic uniform offset.
  - Vertices are i16 in tile units (extent 4096 plus a buffer), exact even at 256× overzoom.
- **Also in f64.** Symbols, circles and the location puck are projected on the CPU.
- **Wrap and pitch.** The world wraps horizontally. Tile cover is frustum-based from day one, so pitch can be added
  without a rewrite.

### 4.3 Tiles

- **Source setup.**
  - Vector sources come from a TileJSON URL (cached for 24 h) or a URL template, plus min/max zoom and attribution.
  - When a TileJSON version changes, old tiles keep being used until new ones arrive (stale while refreshing).
- **Wishlist.** Every frame the engine works out which tiles are needed at the data zoom `clamp(floor(zoom), min, max)`.
  - It adds prefetch along the direction of motion (a fling's end point is known in advance) and parent levels z−1…z−3
    around the centre.
  - Priority: visible before prefetch, then by distance from the centre of the padded viewport.
  - Cancellation: a queued job is dropped, and its fetch is cancelled (`Call.cancel()`, `URLSessionTask.cancel()`).
- **Decoding.** Only the layers and properties the style references get decoded. In an OpenMapTiles downtown tile,
  poi and housenumber alone are 57% of the bytes, and a style that doesn't use them never pays for them.
  - Keys and values are looked up lazily, with no per-feature `String` or `HashMap`.
  - Every read is bounds-checked, so a corrupt tile gets an error, never a panic.
- **Fetching.** The engine sets `Accept-Encoding: gzip` itself and stores the compressed bytes (42% smaller). It
  gunzips with flate2 1.1.10 on the zlib-rs backend in about 1 ms.
- **Retries and offline.** Failed tiles retry with backoff: 1 s, doubling up to 60 s. Failed sources (TileJSON,
  GeoJSON URLs) start at 2 s and go up to 120 s.
  - Offline status comes from the host (`Engine::set_online`; Android's SDK follows `ConnectivityManager`'s default
    network). Offline, failures set no timer, so the engine stays idle; what's in view is tried again whenever a map
    draws anyway.
  - Back online, everything that failed is retried at once, with its backoff reset, rather than up to a minute later.
- **Disk cache.**
  - Files live at `{cacheDir}/level/{source}/{version}/{z}/{x}/{y}` and are written as a temp file, then renamed.
  - An LRU index is scanned in the background at start-up, and hits refresh the mtime.
  - The size cap is configurable (default 250 MB). When the OS purges the cache, those tiles simply become misses.
- **Memory cache.** Built tiles are kept LRU by bytes across every map (`EngineConfig::tile_cache_bytes`: default
  64 MB; 24 MB on low-RAM devices). Tiles a map shows or prefetches are never evicted.
  - Tile geometry lives in pages per vertex kind:
    - 1 MiB of vertices, with as much index room as the kind's meshes use (3 per fill vertex, 2.25 per line vertex,
      1.5 per circle vertex).
    - A new mesh goes in the fullest page with room, in the smallest gap that holds it, so emptier pages drain.
    - Empty pages give their buffers back, keeping one spare per kind.
    - At the tile cache's limit, the meshes fill about three quarters of the buffers.
  - `Engine::trim` (the host's memory-pressure signals) frees every tile no view needs and every empty page, so
    nothing goes blank.
  - `Engine::memory` reports what tiles hold, the GPU buffers their geometry lives in, and how much of those the
    geometry fills (the demo shows it).
- **Fallback while loading.**
  - A missing tile is drawn from the nearest ready ancestor (up to 4 levels up), or from its ready children. Failing
    that, whatever was on screen before stays until the new tile arrives.
  - The stencil prepass writes a clip ID per drawn tile, finest zoom first. So coarse fallback tiles never paint over
    sharper ones.
- **Upload budget.** At most about 2 MB or 3 tiles per frame, so tile arrivals never cause a hitch.

### 4.4 Level Style

**Format.** A style is one JSONC document, with comments and trailing commas allowed (parsed with jsonc-parser
0.33.2). A JSON Schema is generated from the Rust model with schemars 1.2.2, so editors autocomplete and validate. The
exact syntax gets written up in `docs/STYLE.md` during L2. The shape:

```jsonc
{
  "version": 1,
  "name": "Level Light",
  "sources": {
    "base": { "type": "vector", "tilejson": "https://tiles.openfreemap.org/planet" }
  },
  "fonts": { "regular": ["Noto Sans Regular"], "medium": ["Noto Sans Medium"] },
  "colors": { "land": "#F3F3F3", "water": "#CDD1D6", "road": "#FFFFFF", "casing": "#D3D3D3" },
  "themes": { "dark": { "land": "#111111", "water": "#1A1D21", "road": "#262626", "casing": "#1E1E1E" } },
  "layers": [
    { "id": "land", "type": "background", "color": "@land" },
    { "id": "water", "type": "fill", "source": "base", "source_layer": "water", "color": "@water" },
    { "id": "road-major", "type": "line", "source": "base", "source_layer": "transportation",
      "filter": "class in ['primary', 'secondary', 'tertiary'] && brunnel != 'tunnel'",
      "color": "@road",
      "width": "interpolate(exp(1.5), zoom, 12 => 1, 16 => 9, 20 => 90)" },   // dp
    { "id": "street-names", "type": "symbol", "source": "base", "source_layer": "transportation_name",
      "text": "localized_name()", "font": "regular", "text_size": 12, "placement": "line",
      "text_color": "@label", "halo_color": "@land", "halo_width": 1.5 }
  ]
}
```

**Expressions** are small, typed and parsed at load, with line and column in every error. They include:
- feature properties, including non-identifier keys via `get('name:latin')`;
- `zoom`, `geometry_type` and `state.<key>` (feature state);
- comparisons, `&&`, `||`, `!`, `in`, and `?:`;
- `match`, `interpolate(linear | exp(b) | bezier(…), input, stops…)` and `step`;
- `coalesce`, string helpers, `localized_name()`, and number and colour maths.

Palette tokens are written `@name`. Sizes are in dp.

**Evaluation classes** decide where each value is computed, which is what keeps the engine fast:

| Depends on | Computed |
|---|---|
| Nothing | Once, as a constant |
| Zoom only | A uniform per frame |
| Feature properties | At tile build, into vertex attributes. Zoom-and-feature values store two stops per vertex and interpolate in the shader. |
| Feature state | Like feature properties, with each feature's state when the tile is built. A tile keeps a copy of the vertices of features with ids in layers that read state; a change recomputes that feature's paint and rewrites just its vertices (fading over the transition). Labels keep their per-feature values on the CPU and are recomputed the same way. No shader or pipeline differs, so it works on GLES 3.0. |

**Themes and transitions.**
- Themes override palette tokens. `setTheme("dark", animated)` cross-fades every colour, with no rebuild.
- Paint properties animate on change (theme, feature state, runtime edits), with a per-layer `transition` in ms.

**Runtime editing.** Add or remove sources and layers, set properties, and set feature state, from Rust, C, Kotlin and
Swift.

**Layer types for 1.0:**
- **background**
- **fill**, with an optional antialiased outline
- **line**: joins, caps, dashes and data-driven width
- **symbol**:
  - text and/or icon
  - point or line placement
  - anchors, offsets, variable anchors, max width, letter spacing, text transform
  - a **text background box** (padding, radius, shadow) for pill labels, without icon tricks
  - collision options and sort keys
- **circle**: radius, colour, stroke, blur, and a **drop shadow** (analytic)

**Built-in styles.** Level ships neutral light and dark styles for the OpenMapTiles schema. Apps bring their own.

### 4.5 Geometry

- **Fills.** Rings are grouped by signed area: positive is an exterior ring, negative a hole. Zero-area rings are
  dropped.
  - earcut produces i16 vertices and u32 indices: one buffer per tile, with a range per layer.
  - Each tile and layer is one indexed draw, always with base vertex 0, because GLES 3.0 can't take a non-zero one.
- **Line vertex format** (12 bytes):
  - `pos i16×2`
  - `extrude i8×2` (unit normal × 63)
  - `side i8`
  - `flags u8`
  - `dist f32`
- **Line shader.** The vertex shader places vertices at `pos + extrude/63 · halfWidth`. The fragment shader
  antialiases using `|side|`.
- **Joins and caps.** Miter joins (limit 2) or bevel. Round joins and caps are fans in π/8 steps; very wide lines use a
  quad with a circular discard.
- **Other line features.**
  - Casings reuse the same buffer.
  - Dashes come from `dist`.
  - Translucent lines draw once per pixel, using the stencil.
- **Circles and symbols** are instanced quads with analytic shapes (fill, stroke, blur, shadow) in the fragment
  shader.
- **Measured build times** per downtown tile, on desktop: fills 0.8 ms, lines 1.0 ms. Expect 2–4× that on a phone, on
  a worker thread.

### 4.6 Text, icons and placement

**Fonts.**
- Fonts are font stacks (lists of fonts tried in order).
- The built-in defaults are **Noto Sans** subsets: Latin, Latin Extended, Greek and Cyrillic (the Medium subset is
  181 KB).
- Apps register their own font files at runtime. HazardGrid registers Familjen Grotesk, for example.
- Later, OS fonts (CJK, Arabic, Indic) can be passed in over FFI.

**Shaping.**
- harfrust 0.13.3 shapes text using skrifa 0.46.2 font data. skrifa 0.47 needs a newer read-fonts than harfrust
  supports; both get upgraded together, and a build check fails if two `read-fonts` versions appear.
- Any cluster that comes out as missing glyph 0 is re-shaped with the next font in the stack and spliced back in.
- An LRU shaping cache is shared across tiles. 300 street names shape in about 1–2 ms.

**Glyphs.**
- Pipeline: skrifa outline → ab_glyph_rasterizer → sdf_glyph_renderer (Felzenszwalb distance transform) → R8 atlas.
- Atlas parameters: 32 px per em, 6 px buffer, radius 8.
- Clamp and quantise the rasteriser output first; the prototype hit float noise otherwise.
- Glyphs are generated lazily on the worker building each tile. ASCII and Latin-1 are pre-warmed.
- The atlas uses etagere, with R8 pages of 1024² (never above 2048², the GLES limit), and evicts least recently used
  slots.

**Icons.**
- Apps add images as RGBA at a given pixel ratio, or as SVG path data, which is drawn at the device's exact scale with
  kurbo 0.13.1 and tiny-skia 0.12.0.
- Icons can also be **SDF icons**, which can be tinted by the style.
- Full SVG support (resvg 0.48.1) is an optional feature.

**Text shader.**
- Signed distance: `d = (0.75 − v)·8·px_per_texel`.
- Antialiasing width `w = 0.5·length(dpdx(d), dpdy(d))`. Using `fwidth` blurs text by 41% at 45° bearing.
- Halos are the same glyph with the edge moved outwards, drawn as a separate pass: all halos first, then all fills.

**Layout** (on workers).
- Line breaking uses icu_segmenter 2.3.0 (non-complex scripts, compiled data). Lines are balanced, with a configurable
  max width.
- Bidi uses unicode-bidi 0.3.18, and only runs when a string contains right-to-left text. Internally, text is always a
  list of (font, direction) runs.
- Line labels:
  - anchors at a configurable spacing;
  - an anchor is rejected if the text doesn't fit, or if the line bends more than the style's max angle within any
    1 em;
  - pieces of the same line with the same text are joined before anchoring.

**Localisation.** `localized_name()` picks `name:<map language>`, then `name:en`, then `name:latin`, then `name`. The
map language is set per map.

**Placement** (GPU thread).
- **Cross-tile IDs.** Labels are keyed by (layer, text) and matched by anchor proximity across tiles and zoom levels.
  Their opacity, variant and flip state carry over, so a zoom change never re-fades a label.
- **When it runs.** At most every 100 ms while moving, once at idle, and when tiles arrive.
- **Order.** Stable priority: layer order, `sort_key`, currently visible first, then ID. Overlays such as circles and
  "always visible" symbols are inserted first as obstacles.
- **Collision index.** Our own uniform grid, measured at 0.2 ms for 4,500 candidates.
- **Every frame.** Opacity moves toward its target over 200 ms. Line-label glyphs are walked along the projected path
  on the CPU. Labels stay upright (10° hysteresis while rotating), and point labels stay screen-aligned.

**Draw.** One 32-byte instance per glyph, in one dynamic buffer per frame. Two draws per atlas page: halos, then fills.

### 4.7 GeoJSON sources and clustering

- **Data.** GeoJSON comes inline or from a URL (geojson 1.0.0 with serde_json 1.0.151), and can be replaced or
  diffed at runtime.
- **Tiling.** Data is tiled on workers the geojson-vt way: project, simplify per zoom (Douglas–Peucker), clip into
  tile bands. Point-only data takes a fast path.
- **Clustering** is an option on the source: a supercluster-style hierarchy with radius, max zoom and aggregated
  properties. We port the algorithm, because supercluster 3.0.8's geojson-bound API is heavy. Cluster "expansion zoom"
  is exposed for tap-to-zoom.
- **Feature IDs** come from GeoJSON `id` or a `promote_id` property, and enable feature state.

### 4.8 Interaction

**Recognition, Android.** Our Rust recogniser gets every touch sample, including historical ones. It uses values read
at runtime from `ViewConfiguration`. Stock values:

| Setting | Value |
|---|---|
| Touch slop | 8 dp |
| Double tap | ≤ 300 ms and ≥ 40 ms after the first release, within 100 dp |
| Long press | 400 ms |
| Fling velocity | 50–8000 dp/s |

**Recognition, iOS.** UIKit recognisers (pan, pinch, rotation, taps, long press) feed the engine, with native
thresholds and correct cooperation with sheets and back-swipe.

**Velocity.** A least-squares quadratic over the last 100 ms (max 20 samples). A gap of more than 40 ms resets it. On
iOS the engine uses `velocity(in:)`.

**Momentum** is closed-form and computed from absolute time:

| Platform | Model |
|---|---|
| Android | The `OverScroller` spline: friction 0.015, deceleration exponent 2.358, inflexion 0.35, density-scaled |
| iOS | `UIScrollView` decay 0.998 per ms |

Zoom gets a short momentum in log₂ space. Rotation gets none.

**Pinch** zooms around the moving centroid while panning.

**Rotation** starts after 15° and snaps to north within 7°. Each gesture type can be switched on or off.

**Other gestures.**
- **Double tap:** +1 zoom.
- **Two-finger tap:** −1 zoom.
- **One-finger zoom** (double-tap and drag): dragging down zooms in on Android; dragging up zooms in on iOS, as in
  Apple Maps.

**Zoom limits.** Android clamps hard. iOS rubber-bands and springs back.

**Camera API.**
- `jumpTo`, `easeTo`, `flyTo`, `fitBounds` / `fitPoints` with padding, and camera constraints.
- Easing:
  - Android: Material "emphasized decelerate".
  - iOS: a critically damped spring.
  - Long jumps: a van Wijk–Nuij flyTo, with ρ = 1.42 and duration clamped to 0.4–2 s.
- A touch cancels any animation.

**Queries and events.**
- `queryRenderedFeatures(point | box, layers)` and `querySourceFeatures(source, filter)`, backed by a per-tile feature
  grid.
- Click events carry the hit features of interactive layers. A tap on empty map waits out the double-tap timeout.
- `CameraChanged(reason)` is coalesced per frame. `CameraIdle` fires once when everything settles.

**Location puck.**
- A dot with ring and halo, an accuracy circle in metres, and an optional heading cone. The app sets every colour and
  size, and its own icons (any marker icon, a composable or a SwiftUI view included) can replace the dot and the cone.
  An SDF icon is tinted by the dot's or the heading's colour.
- The accuracy circle and the heading lie flat on the map: the circle is an ellipse when the map is tilted, and the
  cone points along the ground. The dot and a dot icon face the screen, upright.
- Every shape is exact and crisp at any density: the fragment shader maps each pixel onto the shape's plane through a
  3×3 homography built on the CPU in f64 each frame (so the puck never lags the camera) and measures its distance to
  the edge there, with a one-pixel ramp. Beyond the horizon nothing is drawn.
- Updates glide over 500 ms: the position (the short way round the world), the accuracy and the heading (the short way
  round) follow a cubic from where the puck is shown, with the speed it has, to rest on the new value. Fixes that come
  faster than that carry the motion on without a jolt. The map draws frames while the puck glides.
- Drawn above every label and below the app's markers: the user's own position matters more than any place name, and a
  marker the app puts there (a destination, a friend) is on top. Labels keep clear of the dot, not of the accuracy
  circle, which would empty a whole neighbourhood of names.
- The host (or the SDK's optional provider) feeds it locations; Level never asks for them.

**Accessibility.**
- Layers can declare `"accessibility": { "label": "<expression>" }`. The label reads the feature's data and its state.
- When the map comes to rest (camera still, labels placed, nothing waiting to upload) and what it shows of those layers
  changed, the engine reports the visible features with their labels and screen rectangles: `AccessibleFeatures`,
  topmost layer first, at most 256. Fills, lines and circles are boxed around all their drawn parts (one box per id
  across tiles), labels and icons around what's shown of them. Blank labels are left out.
- The SDKs turn those into Compose semantics nodes (activating one is a click on that feature; there are none while the
  camera moves) and `UIAccessibilityElement`s.

**Attribution.** The engine collects the attributions of the sources layers draw: each one's `attribution` in the
style, or else its TileJSON's, in style order and each once (`Map::attributions`, and `AttributionsChanged` when the
list changes). The SDKs expose the list and ship a default ⓘ component, which the map shows unless the app shows the
credits itself. OpenStreetMap-based data requires visible attribution.

### 4.9 Rendering (wgpu 30)

**Features per platform.**
- Android: `default-features = false, ["std", "parking_lot", "wgsl", "vulkan", "gles"]`
- iOS: `["std", "parking_lot", "wgsl", "metal"]`
- Desktop: add `"dx12"` and `"metal"` as appropriate.

**Android backend choice.**
- Use Vulkan when API ≥ 29, `FEATURE_VULKAN_HARDWARE_VERSION ≥ 1.1`, and Vulkan hasn't failed on this system
  (`BackendPolicy`).
- **Denylist** (`level_render::denylist`). Driver faults that break rendering in general, taken from Flutter
  Impeller's `IsKnownBadDriver` with its issues:
  - Pixel 10 drivers before 25.1;
  - PowerVR B-Series;
  - Huawei Maleoon;
  - Samsung Xclipse before Vulkan 1.3.

  Impeller's entries about features Level doesn't use (framebuffer fetch on Adreno ≤ 650, external textures on
  Mali-G72) are left out. A denied driver makes the Vulkan start fail.
- **Fallback.** A Vulkan start that fails or panics, whether opening the device or compiling the map's shaders, falls
  back to GLES in the same process. `GpuReady.fallback` says why, and the SDK remembers it.
- **Canary.** The file `{cacheDir}/level/vulkan.canary` exists while a bad driver would crash:
  - from before Vulkan starts until the shaders are compiled;
  - from before the first present until it goes through.

  If it's still there at the next launch, the process died in between, and the SDK uses GLES.
  - Not after 120 frames: an idle map draws only a few, so a frame count would condemn healthy drivers whenever an
    app is closed early.
- **Remembered per system version.** Failures are keyed by `Build.FINGERPRINT`, so an OS update, which brings new
  drivers, gets Vulkan another try.
- Never enable both backends on one surface.

**Frame.** One render pass:
1. Stencil prepass for tile clip IDs.
2. Style layers in order (layer-major, then tile), with fills and lines stencil-tested.
3. Symbols in screen space: the labels, then the location puck, then the app's icon markers. Where a style puts
   layers of other kinds above symbol layers (an app's pins), the labels below them are drawn between the layers
   instead, just before them (`SymbolFrame::cuts`).
4. Debug overlays.
5. MSAA resolve (`TRANSIENT_ATTACHMENT` + `StoreOp::Discard` on Vulkan/Metal), then present.

**Uniforms.**
- Per-frame buffer with tile matrices at 256-byte dynamic offsets.
- Per-layer paint blocks, rewritten only while something animates.
- At most 4 bind groups. Immediates, if used, stay ≤ 128 B.

**Surface events.**

| Event | Handling |
|---|---|
| `Outdated` | Reconfigure |
| `Lost` | Recreate the surface |
| `Timeout` / `Occluded` | Skip the frame |

- **Android.** `surfaceDestroyed` stops drawing, drops the wgpu surface, then drops the `ANativeWindow`, all before
  returning. The device and resources survive.
- **iOS.** No GPU work while in the background.

**Vulkan pipeline cache.** Persisted in the cache folder, keyed by `wgpu::util::pipeline_cache_key`
(`{key}.lvpc`).
- The engine pre-warms the `Rgba8Unorm` pipelines (Android surfaces, the compositor, snapshots) when the GPU starts.
  It then saves the driver's blob off the GPU thread: a temp file, then a rename.
- The file wraps the blob in a header with a checksum, so a torn or damaged file starts an empty cache instead of
  reaching the driver.
- Measured: 505 → 51 ms for the map's pipelines on a desktop Vulkan driver; 142 → 103 ms on the emulator's
  gfxstream, whose host driver has its own cache.

**Snapshots.**
- Render into an `Rgba8Unorm` texture with `COPY_SRC`, copy it to a buffer with 256-byte row alignment, and read it
  back with `map_async`, without stalling live maps.
- A snapshot waits for its tiles, with a timeout.
- The SDKs return a `Bitmap` or a `CGImage`.

**Debug overlays.** Tile borders and IDs, collision boxes, a frame-time graph, memory counts, and the active backend.

### 4.10 Platform SDKs

**Android** (`platform/android`, module `:level`, minSdk 24):

```kotlin
val camera = rememberCameraState(Camera(center = LatLng(45.519, -122.679), zoom = 14.0))
LevelMap(
    style = MapStyle.asset("mono.jsonc"),          // or MapStyle.url(...) / MapStyle.json(...)
    cameraState = camera,
    theme = if (isSystemInDarkTheme()) "dark" else null,
    contentPadding = PaddingValues(top = 120.dp, bottom = 214.dp),
    gestures = MapGestures(rotate = true, pitch = false),
    onClick = { click -> click.features(layer = "places").firstOrNull()?.id },
    modifier = Modifier.fillMaxSize(),
) {
    GeoJsonSource("places", data = placesFeatureCollection)
    FeatureState(source = "places", id = selectedId, state = mapOf("selected" to true))
    LocationPuck(location = userLocation)
}
scope.launch { camera.animateTo(point, zoom = 15.5) }     // camera.fit(points, padding = 48.dp)
StaticMap(style, camera = …, modifier = Modifier.height(220.dp))   // snapshot-backed
```

- **Host view.** `AndroidExternalSurface` (SurfaceView). If the SDK needs `SurfaceHolder.Callback2` or
  `setSurfaceLifecycle` (API 34+), it switches to a SurfaceView created in code inside `AndroidView`. No XML either
  way.
- **Transitions.** During navigation transitions a PixelCopy of the last frame stands in, because a SurfaceView can't
  fade.
- **Input.** `pointerInput` forwards every event with its historical samples, in one JNI call.
- **Fetching.** An OkHttp 5.5.0 client dedicated to tiles.
- **Lifecycle.** The engine is created in an `androidx.startup` initializer on a background thread. `onTrimMemory`
  calls trim.
- **Escape hatch.** `MapEffect { map -> … }` gives imperative access.
- **Build.**
  - A ~40-line Gradle task runs `cargo ndk -t arm64-v8a -t x86_64 -P 24`. It is wired in via
    `androidComponents.onVariants { sources.jniLibs.addGeneratedSourceDirectory(...) }`.
  - NDK **r30 (30.0.16248370)**. The output is 16 KB-page aligned.
  - Release builds use `debug = "line-tables-only"` with AGP stripping and `debugSymbolLevel = "FULL"`.
- **Demo app** with samples: basic map, styles and themes, GeoJSON with clustering, feature state, symbols and pills,
  location, snapshot, and the performance fly-through.

**iOS** (`platform/ios`, Swift package `Level`):

- **API.** `LevelMap` (SwiftUI) mirrors Android, with result-builder content: `GeoJSONSource`, `FeatureState`,
  `LocationPuck`. It also has an `@Observable CameraState`, `StaticMap`, and a UIKit `LevelMapView` underneath.
- **Host view.** A `UIView` with `layerClass = CAMetalLayer`. It sets `contentScaleFactor` from the screen, sends
  size × scale from `layoutSubviews`, and passes the layer to wgpu as `SurfaceTargetUnsafe::CoreAnimationLayer`.
  `presentsWithTransaction` is on only for host frames, while view markers are shown (§4.13).
- **Input.** UIKit recognisers. Coalesced touches are used for velocity; predicted touches are never used.
- **Fetching.** A URLSession connection pool.
- **Lifecycle.** The engine pauses on background and trims on memory warnings.
- **Build (on macOS CI).**
  1. `cargo build` for `aarch64-apple-ios` and `aarch64-apple-ios-sim`.
  2. cbindgen writes the header.
  3. `xcodebuild -create-xcframework` packages it. The module map links Metal, QuartzCore and Foundation.
  4. The Swift package uses it as a `binaryTarget`.
- **Demo app** with the same samples as Android.

**Rust / desktop.**
- `level` with the `winit` feature is enough to embed a map in a desktop app.
- The viewer is the reference example.
- Desktop fetching uses ureq 3.4.2.

### 4.11 Public C API (mirrored by the JNI layer)

```
Engine   lvl_engine_new(config{cache_dir, cache_bytes, fonts[], backend_hint, fetch_cb, wake_cb, ctx}) / pause / resume / trim / free
         lvl_fetch_complete(engine, request_id, status, bytes, len)
Map      lvl_map_new(engine, options{min/max zoom, gestures, language}) / free
         lvl_map_surface_attach(map, window, w, h, scale) / resize / detach
         lvl_map_touch(map, action, count, ids*, xy*, t_ns, history…)                 // Android, desktop
         lvl_map_gesture(map, kind, phase, x, y, dx, dy, scale, rotation, vx, vy, t)  // iOS recognisers
         lvl_map_camera_get / jump / ease / fly / fit / set_padding / set_constraints
Style    lvl_map_set_style_json(map, jsonc) / set_theme(name, animated)
         lvl_map_add_source / remove_source / set_geojson(source, json | features)
         lvl_map_add_layer(json, before) / remove_layer / set_property(layer, name, value_or_expression)
         lvl_map_set_feature_state(source, id, state_json) / add_image(name, rgba | svg_path, pixel_ratio, sdf)
Query    lvl_map_query_rendered(map, x, y, w, h, layers) → features;  lvl_map_project / unproject
Location lvl_map_set_location(map, {lng, lat, accuracy_m, heading, animated} | null) / lvl_map_location
         lvl_map_set_puck_style(map, {colours, sizes, dot_icon, heading_icon} | null)
Events   lvl_map_poll_events(map, buf, cap)   // Click{features}, LongPress, CameraChanged, CameraIdle,
                                              // AccessibleFeatures, AttributionsChanged, SnapshotReady, Error
Snapshot lvl_snapshot_request(engine, {w, h, scale, style, theme, camera, sources}) → id; lvl_snapshot_take(id, out)
```

- The Rust `api` module is the single source of truth; the C and JNI layers are thin mirrors.
- CI regenerates the cbindgen header and fails on unexpected changes.
- A smoke test on each platform calls every function.

### 4.12 Diagnostics and failure handling

- **Logging.** `log` 0.4.34 goes to android_logger 0.15.1 (default features off) on Android, oslog 0.2.0 on iOS, and
  env_logger or tracing on desktop.
- **Profiling.** `tracing` 0.1.44 spans, behind a feature. They show as ATrace/Perfetto sections on Android and
  os_signpost on iOS, and through tracing-tracy 0.12.0 on desktop.
- **Panics.** `panic = "unwind"` (+6% size), with `catch_unwind` at every FFI entry.
  - The GPU and worker loops are guarded, so a panic puts the map into an error state and emits an `Error` event.
  - A panic hook logs the message.
- **Bad tiles.** A tile that fails to decode is logged, marked bad for the session, and drawn from its parent.

### 4.13 What apps control

Level draws the map; the app decides what goes on it and how it looks. Everything here is in the Rust `Map` API and
mirrored in C, Kotlin and Swift (§4.11), so an app changes the map from its own language. Level ships defaults (Noto
Sans, Level Light, a default puck) only as fallbacks, and never hard-codes a marker shape or a font.

**Markers** are the app's own points, added, updated and removed one call each. Each is one of two kinds.

- **Icon marker.** The engine draws an icon: any bitmap, SVG, vector paths, or a Compose or SwiftUI view that the SDK
  renders to an image. It can be tinted (SDF icons), scaled, faded, and rotated with the map or the screen. It is
  drawn in the map's own frame, so it never lags, and hundreds cost almost nothing.
- **View marker.** The app's own live view (any composable, any SwiftUI or UIKit view), with its own state,
  animation, touches and accessibility. It moves exactly with the map, in the same frame (below).

Both kinds share these options.
- Position, anchor (which point of the content sits on the position, such as bottom-centre for a pin), offset,
  z-order and visibility.
- `blocks_labels` (on by default): labels keep clear of the marker. It is placed as an obstacle before any label.
- Optional `collision` with a priority: a marker that overlaps one of higher priority fades out (decluttering).

Taps on icon markers arrive as `MarkerClick` events. View markers get their own touches, and a drag that starts on
one still pans the map.

**Frame-exact view markers.** Each map's camera controller is shared by the host's thread and the GPU thread, behind
a lock.
- Touches, gestures and camera calls apply at once, on the host's thread. `camera()`, `project` and `unproject` are
  exact and synchronous.
- The GPU thread ticks the controller to each frame's vsync time. Ticking is idempotent for a given time, so
  whichever thread ticks first advances it.
- `marker_layout(T)` gives where every view marker is at vsync time T: the camera the engine draws frame T with.

Laying views over the map and moving them each frame isn't enough by itself: the map's layer and the UI reach the
screen separately. On the Android emulator (2026-09-26) such a view was about 3 dp behind in a normal fling and a
frame behind in a fast one. So each platform puts the two in the same frame its own way.

- **Android: the engine draws the view.** A `MarkerView`'s composable is composed off screen (in a layer over the map
  that draws nothing), and drawn only when it changes (the view tree's own invalidation), on the GPU:
  1. A `HardwareRenderer` renders it into an icon surface: an `AImageReader`'s window (API 29+, Vulkan).
  2. The reader's thread takes the newest frame and waits for its fence there, so the GPU queue never waits for UI
     drawing.
  3. The GPU thread imports the buffer into Vulkan (once per buffer) and copies it into the icon's atlas slot.
  4. The marker is an ordinary icon marker, drawn in the map's frame: exact by construction, and z-ordered and
     collided with every other marker.

  A still view's surface is released after 2 s; its icon stays. Where the GPU path isn't available (below API 29, GL),
  the view is drawn on the CPU and uploaded. Touches: the engine's hit test finds the view under the finger, and
  gets the gesture's events. A tap, or a drag it claims (`requestDisallowInterceptTouchEvent`), stays the view's; a
  drag it doesn't claim, or a second finger, goes back to the map. Accessibility services find the view where the
  marker is. A view is drawn within its measured bounds. `live = true` keeps a real view over the map instead, for
  content that can't be drawn into an image (a `SurfaceView`), synced by `SurfaceSyncGroup` on API 34+.
  - Pixel 9 (2026-09-27), a view marker (a ring) and an icon marker at the same point, over a 303-frame screen
    recording of animated pans: under 0.61 px apart in every frame, the pixel rounding of the two icons. Idle views
    hold no surface; animation, taps, drags and redraw on change checked by hand.
- **iOS: the view's own frame and the map's present together.** Real UIKit and SwiftUI views lie over the map. Apple
  gives what Android lacks: with `CAMetalLayer.presentsWithTransaction`, the map's frame reaches the screen in the
  same Core Animation transaction as the views' new positions. (SwiftUI also has no change signal to draw views on
  change only.)
  - The map is still rendered on Level's GPU thread.
  - While view markers are shown, the frame's present moves to the main thread's display-link tick for the same vsync
    time. There the views are laid out for T, and the map's frame T is presented.
  - Without view markers, the GPU thread presents as before. View markers are above icon markers.

**Runtime API.**

| Area | Calls |
|---|---|
| Camera | jump, ease, fly, fit bounds or points (with padding), padding, constraints (zoom, bounds, pitch), gestures on/off, cancel; project, unproject, visible bounds |
| Events | `CameraChanged(reason)`, `CameraIdle`, `Click` and `LongPress` (position, coordinate, the interactive layers' features there, the marker there), `MarkerClick` |
| Style | add or remove a layer or source, set a layer property, set a filter, set GeoJSON data |
| Feature state | set or remove state per (source, feature id) |
| Queries | rendered features at a point or in a box, for chosen layers |
| Location | set or clear the location (coordinate, accuracy, heading, glide or jump); the puck's style (every colour and size, and the app's icons for the dot and the heading, or Level's own) |
| Resources | fonts; icons from bitmaps, SVG, vector paths, or views rendered to images |

Style edits are validated on the calling thread, against the handle's own copy of the style, and return the same
errors a style document would. The GPU thread then applies the same edit to its copy.

---

## 5. Libraries (latest versions, checked 2026-09-24)

| Purpose | Crate | Version |
|---|---|---|
| GPU | wgpu | 30.0.1 |
| Window handles | raw-window-handle | 0.6.2 |
| Android NDK (window, looper, choreographer, trace, bitmap) | ndk / ndk-sys | 0.9.0 / 0.6.0 |
| JNI | jni | 0.22.4 |
| C header | cbindgen | 0.29.4 |
| Maths | glam | 0.33.9 |
| GPU structs | bytemuck | 1.25.2 |
| Gunzip | flate2 (zlib-rs backend) | 1.1.10 |
| Triangulation | earcut | 0.4.11 |
| Spatial index (culling, queries) | rstar | 0.13.0 |
| Shaping | harfrust | 0.13.3 |
| Fonts | skrifa | **0.46.2** (newest compatible with harfrust) |
| Glyph raster / SDF / atlas | ab_glyph_rasterizer / sdf_glyph_renderer / etagere | 0.1.10 / 1.1.0 / 0.3.0 |
| Line breaking / bidi | icu_segmenter / unicode-bidi | 2.3.0 / 0.3.18 |
| Icon paths / raster / full SVG (optional) | kurbo / tiny-skia / resvg | 0.13.1 / 0.12.0 / 0.48.1 |
| Style parsing / schema | jsonc-parser / serde / serde_json / schemars | 0.33.2 / 1.0.229 / 1.0.151 / 1.2.2 |
| GeoJSON | geojson | 1.0.0 |
| Threads / queues | crossbeam-channel / parking_lot | 0.5.17 / 0.12.5 |
| Hashing / LRU | rustc-hash / lru | 2.1.3 / 0.18.5 |
| Errors | thiserror | 2.0.21 |
| Logging / profiling | log / android_logger / oslog / tracing / tracing-tracy | 0.4.34 / 0.15.1 / 0.2.0 / 0.1.44 / 0.12.0 |
| Desktop / viewer | winit / egui + egui-wgpu + egui-winit / pollster / ureq | 0.30.13 / 0.36.2 / 1.0.1 / 3.4.2 |
| Tests / benches | proptest / criterion / png / dssim-core | 1.11.0 / 0.8.2 / 0.18.1 / 3.5.1 |
| Later: PMTiles / raster decode | pmtiles / zune-jpeg / image-webp | 0.24.0 / 0.5.15 / 0.2.4 |
| Android | OkHttp / Compose (BOM 2026.09.00, foundation 1.12.1) / NDK | 5.5.0 / — / r30 30.0.16248370 |
| Toolchain | Rust / cargo-ndk | 1.96.0 / 4.1.2 |

**What we write ourselves, and why:**
- **The MVT decoder:** 35× faster than the crates, panic-free, and it reads only what the style needs.
- **Line geometry:** widths must stay independent of zoom.
- **Placement and collision:** no maintained crate exists.
- **Gestures and physics:** they have to match each platform exactly.
- **GeoJSON tiling and clustering:** the existing crates have heavy geojson-bound APIs.
- **The expression language, the camera, the tile scheduler and the file cache:** each is small and central to
  performance.

Every one of these is covered by tests and benchmarks against real tiles.

**Release profile.** `lto = "fat"`, `codegen-units = 1`, `panic = "unwind"`. `opt-level = "s"` overall, with
`opt-level = 3` for `level-core`, earcut and harfrust, where the CPU time goes.

On Android, `level-ffi`'s build script links with packed relocations (`--pack-dyn-relocs=android`, API 23+). On arm64
the relocation table shrinks from 320 KB to 39 KB.

Size, measured 2026-12-05 (arm64, stripped):
- `liblevel.so` is 9.09 MB, and 3.99 MB gzipped (what Play's download compresses).
- Code is 6.0 MB:
  - naga 0.66 MB, wgpu-core and wgpu-hal 0.6 MB, ash 0.2 MB;
  - harfrust, read-fonts and skrifa 0.9 MB;
  - Level's own crates about 1 MB;
  - core, alloc and hashbrown 1.3 MB.
- Unwind tables are 1.4 MB, which `panic = "unwind"` needs.
- Read-only data is 1.3 MB, of which the built-in fonts are 0.6 MB.

Tried and left out:
- `opt-level = "z"`: −7% installed, the same download, slower code.
- `--icf=all`: −1.3%, but it merges functions that may be compared by address. `--icf=safe` finds nothing to fold,
  because rustc emits no address-significance tables.
- Compressing the fonts: −280 KB, but they'd be inflated on the main thread at every launch, 2–10 ms.
- Replacing tiny-skia for vector icons: about −140 KB, for a rasteriser of our own.

The rest is the renderer (wgpu and naga) and the shaper, so an installed size of 5 MB would mean leaving them.

---

## 6. Budgets

| Budget | Target |
|---|---|
| GPU-thread CPU per frame (Pixel 9, dense downtown, labels on) | ≤ 3 ms |
| GPU time per frame (Pixel 9) | ≤ 4 ms |
| Frame time p99 during the fly-through | ≤ 8.3 ms (120 Hz); ≤ 16.6 ms on a low-end GLES device |
| Tile decode + build, dense z14 (worker, Pixel 9) | ≤ 15 ms (desktop: gunzip 1 + decode 0.3 + fills 0.8 + lines 1 + shaping 1–2 ms) |
| Placement pass | ≤ 1 ms (Pixel 9), ≤ 2 ms (low-end) |
| Engine start → first frame with cached tiles | ≤ 350 ms |
| Memory (GPU + CPU caches) | ≤ 150 MB normal, ≤ 80 MB low-RAM |
| `.so` per ABI | ≤ 5 MB |
| Idle | 0 frames, 0 wakeups |

---

## 7. Testing

- **Unit tests** (`cargo test`, all crates, on Windows and Linux) cover:
  - projection and camera maths;
  - the decoder;
  - earcut and extrusion invariants;
  - the style parser and expression semantics, including error messages;
  - GeoJSON tiling and clustering;
  - shaping, line breaking and placement determinism;
  - gestures, using recorded touch traces (for example, fling distance within 1% of the Android spline).
- **Robustness.** Corrupt-input suites run with proptest for tiles, styles and GeoJSON.
- **Render tests.**
  - Each case in `tests/render/<case>/` has a small style, a camera and an expected PNG, and there is one case per
    feature (line joins, dashes, halos, line labels, text boxes, circles with shadows, feature state, themes,
    fallback, rotation…).
  - They run headless through **WARP**, the software renderer built into Windows (DX12 `force_fallback_adapter`).
    MSAA and transient attachments were verified to work there.
  - Results are compared with a tolerance, a diff image is written on failure, and `--bless` updates the expected
    images.
- **Benchmarks.** criterion benches cover decode, fills, lines, shaping, SDF generation, placement and GeoJSON
  tiling, with results tracked in `BENCHMARKS.md`.
- **On devices.**
  - The demo app's debug HUD.
  - A scripted fly-through started over adb, which reports p50/p95/p99 frame times and dropped frames.
  - Perfetto traces.
  - A 30-minute soak test.
- **Device matrix.** Pixel 9 (Vulkan, 120 Hz), an x86_64 emulator, an API 24–28 GLES device or image, and the iOS
  simulator on CI. A ProMotion iPhone when available.

---

## 8. CI and local checks

GitHub Actions is used **only for iOS**, because there's no Mac here. Everything else runs locally with
`scripts/check.sh`: format, clippy (host and Android), unit and render tests (WARP), the C header check, and the
Android SDK + demo build and lint.

| Workflow | Runner | Runs when |
|---|---|---|
| iOS: XCFramework, Swift package, LevelDemo build, simulator smoke test with a screenshot artifact | macOS | pushes touching `crates/`, `platform/ios/`, the build script or the workflow, plus manual runs |

Signing and TestFlight need an Apple Developer account, which isn't needed until you want it on a real iPhone.

---

## 9. Milestones

Every milestone ends with something you can run. The riskiest part, Rust drawing on the phone at all, comes first.

**L0: Groundwork**
- Create the repos (Level, HazardGrid) on archivesteak.
- Install NDK r30.
- The workspace and crate skeletons, with lints and profiles.
- The viewer: a window with a wgpu clear and the egui panel.
- The fixture download script.
- `scripts/check.sh` for local checks, and an iOS CI job that already builds an XCFramework from a stub crate.
  This proves the Mac pipeline early.
- *Done when:* the local checks pass, the iOS job is green, and the viewer runs on this PC.

**L1: Vertical slice**
- The Android `:level` module, with JNI, the engine and GPU thread, the SurfaceView host, AChoreographer, the backend
  policy and canary, the OkHttp fetcher and the disk cache.
- The decoder, and background and fill layers from a minimal style.
- Pan and pinch.
- The demo app on the Pixel.
- The iOS slice builds on CI and runs in the simulator (screenshot artifact).
- *Done when:* real map fills from live tiles pan at 120 Hz on the Pixel, survive background/foreground and rotation,
  and the simulator screenshot shows the same map.

**L2: Style system and cartography**
- The Level Style v1 spec (`docs/STYLE.md`), parser, expressions, evaluation classes, themes, transitions and the JSON
  Schema.
- Lines (joins, caps, antialiasing, dashes, data-driven width) and fill outlines.
- The full tile pipeline: fallback, priorities, cancelling, prefetch, memory cache and upload budget.
- The built-in Level Light and Dark styles.
- Render tests.
- *Done when:* the style features are covered by render tests, the viewer hot-reloads styles, and tile builds are
  ≤ 15 ms on the Pixel.

**L3: Text and symbols**
- Fonts (built-in and app-registered), shaping, SDF glyphs.
- The icon API (RGBA, SVG paths, SDF icons).
- Point and line labels, text background boxes, collision, cross-tile IDs, fades, upright text and localisation.
- *Done when:* labels never overlap or flicker during pan, zoom, rotate or fling, placement is ≤ 1 ms on the Pixel, and
  the label render tests pass.

**L4: Interaction and data**
- The full gesture set with platform physics, and rotation with snap-to-north.
- The camera API: ease, fly, fit, padding and constraints.
- GeoJSON sources with clustering, circle layers, feature state with transitions.
- Queries and click events, the location puck, snapshots, accessibility hooks and attributions.
- Markers, icon and view kind, with frame-exact view markers, and the whole runtime API of §4.13 in C, Kotlin and
  Swift.
- *Done when:* the demo app's samples all work (including markers built from the app's own composables and SwiftUI
  views), every §4.13 call works from Kotlin and Swift, and a side-by-side feel check against Google Maps on the Pixel
  passes.

**L5: Android SDK preview + HazardGrid Android on Level**
- The Compose API is finished, with KDoc and demo samples.
- HazardGrid Android moves to Level, with its Mono style, pins, compass and rotation (see `HazardGrid/docs/MAP.md`).
- MapLibre is removed from HazardGrid Android.
- *Done when:* HazardGrid's Android release build contains only Level.

**L6: iOS SDK preview + HazardGrid iOS on Level**
- The SwiftUI API and the demo app.
- HazardGrid iOS builds on CI against Level, and MapLibre is removed from it.
- *Done when:* both HazardGrid apps run on Level.

**L7: Hardening for 1.0**
- The device matrix, including a low-end GLES device.
- Memory pressure, offline behaviour and the soak test.
- The Vulkan pipeline cache.
- Tuning the size and opt-levels.
- Fuzzing, and validating the denylist and canary.
- *Done when:* every budget in §6 is met.

**Rough size:** about 25k lines of Rust, plus about 2.5k Kotlin and 2k Swift across the SDKs and demos.

---

## 10. Risks

| Risk | Mitigation |
|---|---|
| No local Mac | The iOS pipeline is proven in L0 on CI. The Swift layer stays thin, the logic lives in Rust, and it's tested on Windows and Linux. |
| Size of the project | Vertical slice first. Every milestone is runnable. HazardGrid keeps MapLibre until Level has parity. |
| Label quality (the hardest part) | Proven algorithms, render tests and device checks. Deterministic placement, so bugs reproduce. |
| Designing a new style language | It's kept small and typed, specified in `STYLE.md` before it's built, with error messages as a first-class goal and the schema used for tooling. |
| Old Android GPU drivers | GLES fallback, the crash canary, the denylist and a low-end device in the matrix. |
| Numbers so far come from a desktop | Measure on the Pixel in L1/L2 before building further. Budgets allow a 2–4× margin. |
| Free tile hosts have no service guarantee | Stale-while-refreshing cache. PMTiles and self-hosting are next on the roadmap. |
| harfrust/skrifa must be upgraded together | The duplicate-`read-fonts` build check. |

---

## 11. After 1.0

- **PMTiles** (local file or HTTP range requests) for serverless hosting.
- **Raster tiles**, and **offline region packs**.
- **Pitch and 3D** (`fill-extrusion`), then **terrain** and hillshade.
- **Globe projection** and heatmaps.
- **Custom layers**: the app draws with wgpu into the map.
- **Web**: wasm with WebGPU, and WebGL2 as a fallback.
- **Kotlin Multiplatform** / Compose Multiplatform bindings.
- **Publishing**: Maven, SPM releases and crates.io, plus a licence and open-source decision.
- An optional converter that imports existing MapLibre-format styles into Level Style.
