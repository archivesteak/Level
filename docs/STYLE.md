# Level Style v1

Level Style is the style format of the Level map engine. A style is one JSONC document that says which data to load
(sources), how to draw it (layers), and which colours and fonts to use (palette, themes, fonts). Values can be
constants or small typed **expressions** such as `class in ['primary', 'secondary'] && brunnel != 'tunnel'`.

This document is the specification. It is implemented by the `level-style` crate, and every example in it is checked
by that crate's tests (see [About this document](#16-about-this-document)).

Contents:

1. [A first style](#1-a-first-style)
2. [The document](#2-the-document)
3. [Sources](#3-sources)
4. [Fonts](#4-fonts)
5. [Colours and the palette](#5-colours-and-the-palette)
6. [Themes](#6-themes)
7. [Layers](#7-layers)
8. [Layer types and properties](#8-layer-types-and-properties)
9. [Expressions](#9-expressions)
10. [Evaluation classes](#10-evaluation-classes)
11. [Transitions](#11-transitions)
12. [Feature state](#12-feature-state)
13. [Runtime editing](#13-runtime-editing)
14. [Errors and warnings](#14-errors-and-warnings)
15. [JSON Schema and editor support](#15-json-schema-and-editor-support)
16. [About this document](#16-about-this-document)

---

## 1. A first style

```jsonc
{
  "$schema": "../styles/level-style.schema.json",
  "version": 1,
  "name": "Level Light",
  "sources": {
    "base": { "type": "vector", "tilejson": "https://tiles.openfreemap.org/planet" }
  },
  "fonts": { "regular": ["Noto Sans Regular"], "medium": ["Noto Sans Medium"] },
  "colors": { "land": "#F3F3F3", "water": "#CDD1D6", "road": "#FFFFFF", "casing": "#D3D3D3", "label": "#333333" },
  "themes": { "dark": { "land": "#111111", "water": "#1A1D21", "road": "#262626", "casing": "#1E1E1E", "label": "#DDDDDD" } },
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

Things to notice:

- Keys are `snake_case`. Layers are flat objects: there are no `paint` or `layout` sub-objects.
- Sizes are in **dp** (density-independent pixels): 1 dp is one physical pixel at a screen scale of 1.
- `@land` is a palette token. Switching to the `dark` theme swaps the palette and cross-fades every colour, without
  rebuilding any geometry.
- Any string in a property value is an expression. `"@water"` is an expression that reads the palette, and `"12"`
  would be an expression that evaluates to the number 12.

---

## 2. The document

A style is a single [JSONC](https://code.visualstudio.com/docs/languages/json#_json-with-comments) document: JSON plus
`//` and `/* */` comments and trailing commas. Nothing else is relaxed: keys and strings use double quotes, and numbers
are plain JSON numbers (no hex, no leading `+`).

| Key | Type | Default | Meaning |
|---|---|---|---|
| `$schema` | string | none | Path or URL of the JSON Schema, for editors. Ignored by Level. |
| `version` | number | required | The format version. Must be `1`. |
| `name` | string | none | A human-readable name. |
| `metadata` | any JSON | none | Free-form data for tools. Level ignores it and keeps it verbatim. |
| `sources` | object | `{}` | Source id → [source](#3-sources). |
| `fonts` | object | `{}` | Font name → font stack. See [Fonts](#4-fonts). |
| `colors` | object | `{}` | The base palette: token → colour. See [Colours](#5-colours-and-the-palette). |
| `themes` | object | `{}` | Theme name → palette overrides. See [Themes](#6-themes). |
| `transition` | number | `300` | Default duration of paint transitions, in whole milliseconds. See [Transitions](#11-transitions). |
| `layers` | array | required | The layers, drawn in order: the first layer is at the bottom. |

A duplicate key in any object is an error. Unknown keys are warnings, and are otherwise ignored.

---

## 3. Sources

A source provides features. Its id (the key in `sources`) is how layers refer to it.

### 3.1 Vector tiles

Mapbox Vector Tiles (MVT), either described by a TileJSON document or by URL templates.

```jsonc source
{ "type": "vector", "tilejson": "https://tiles.openfreemap.org/planet" }
```

```jsonc source
{
  "type": "vector",
  "tiles": ["https://tiles.example.com/v3/{z}/{x}/{y}.pbf"],
  "minzoom": 0,
  "maxzoom": 14,
  "bounds": [-123.2, 45.2, -122.2, 45.8],
  "attribution": "© OpenStreetMap contributors"
}
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `type` | `"vector"` | required | |
| `tilejson` | string | — | URL of a TileJSON document. Exactly one of `tilejson` and `tiles` is required. |
| `tiles` | array of strings | — | Tile URL templates. Each must contain `{z}`, `{x}` and `{y}`. |
| `minzoom` | whole number, 0–30 | TileJSON's, else `0` | Lowest zoom with tiles. |
| `maxzoom` | whole number, 0–30 | TileJSON's, else `14` | Highest zoom with tiles. Beyond it, tiles are over-zoomed, which stays crisp for vector data. |
| `bounds` | `[west, south, east, north]` | TileJSON's, else the world | In degrees. No tiles are requested outside. |
| `attribution` | string | TileJSON's | Attribution text (may contain HTML links). |

When `tilejson` is used, `minzoom`, `maxzoom`, `bounds` and `attribution` override the TileJSON values.

Layers that use a vector source must name the tile layer they read with `source_layer`.

### 3.2 GeoJSON

GeoJSON data from a URL or inline, tiled on the device. It can be clustered.

```jsonc source
{
  "type": "geojson",
  "data": "https://example.com/incidents.geojson",
  "cluster": true,
  "cluster_radius": 60,
  "cluster_max_zoom": 14,
  "cluster_properties": {
    "total": { "op": "sum", "value": "count" },
    "worst": { "op": "max", "value": "severity" },
    "any_open": { "op": "any", "value": "status == 'open'" }
  },
  "promote_id": "incident_id"
}
```

```jsonc source
{
  "type": "geojson",
  "data": {
    "type": "FeatureCollection",
    "features": [
      { "type": "Feature", "id": 1, "geometry": { "type": "Point", "coordinates": [-122.68, 45.52] },
        "properties": { "name": "Pioneer Square" } }
    ]
  }
}
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `type` | `"geojson"` | required | |
| `data` | string or object | required | A URL, or an inline GeoJSON object (`FeatureCollection`, `Feature` or a geometry). |
| `cluster` | bool | `false` | Group nearby points into clusters. |
| `cluster_radius` | number ≥ 0 | `50` | Cluster radius in dp. |
| `cluster_max_zoom` | whole number | `max_zoom - 1` | The highest zoom that clusters points. Must be below `max_zoom`. |
| `cluster_properties` | object | `{}` | Aggregated cluster properties, see below. |
| `promote_id` | string | none | A property to use as the feature id, instead of the GeoJSON `id`. |
| `max_zoom` | whole number, 0–24 | `18` | The highest zoom the data is tiled at. |
| `tolerance` | number ≥ 0 | `0.375` | Douglas–Peucker simplification tolerance, in dp at each zoom. |
| `buffer` | whole number, 0–512 | `128` | Tile buffer in dp (a tile is 512 dp wide). |
| `attribution` | string | none | Attribution text. |

GeoJSON sources have a single layer, so their layers must **not** set `source_layer`.

**Clusters.** A cluster is a point feature with these properties: `cluster` (`true`), `cluster_id` (a number),
`point_count` (a number), `point_count_abbreviated` (a string such as `"1.2k"`), plus one property per entry of
`cluster_properties`. Each entry has an `op` and a `value` expression, which is evaluated for every point in the
cluster (it can read the point's properties, but not `zoom` or feature state):

| `op` | `value` type | Result |
|---|---|---|
| `sum` | Number | The sum of the values. |
| `min` | Number | The smallest value. |
| `max` | Number | The largest value. |
| `any` | Bool | `true` if any value is `true`. |
| `all` | Bool | `true` if every value is `true`. |

The names `cluster`, `cluster_id`, `point_count` and `point_count_abbreviated` are reserved.

Cluster ids are numbered from 0 in each source's data, and change when the data changes. Clusters have no feature
id, so feature state can't be set on them; use `cluster_id` to ask for a cluster's children or points.

**Feature ids.** A feature's id is its `promote_id` property if the source sets one, otherwise its GeoJSON `id`. A
whole number from 0 to 2^64 − 1 (`5` and `5.0` alike) is its own 64-bit key. Any other id (a string, or a negative,
fractional or larger number) is hashed to a key with its top bit set, so it never equals a whole-number id below
2^63: 64-bit FNV-1a over a type byte (`s` for a string, `n` for a number) followed by the string's UTF-8 bytes or
the eight little-endian bytes of the number's IEEE 754 bits, then the splitmix64 finaliser. Feature state is keyed
by this key, which is the same on every device and in every version. An id that is neither a number nor a string (or
a missing one) leaves the feature without an id.

**Loading.** Data from a URL is fetched with the app's fetcher every time the style loads and is not kept in the
tile cache, since it names data that changes. Data that isn't GeoJSON is reported as a source error, and so are
features that were skipped (for example a feature without a geometry); the other features still show. If new data
is bad, the source keeps showing its previous data.

### 3.3 Reserved source types

`"raster"` and `"pmtiles"` are reserved for later versions of the format. Using them is an error that says so. Any
other `type` is an error.

---

## 4. Fonts

Text is drawn with **font stacks**: lists of font names tried in order, per character. `fonts` gives stacks short names,
and symbol layers refer to those names with `font`.

```jsonc
{
  "version": 1,
  "fonts": {
    "label": ["Familjen Grotesk Medium", "Noto Sans Medium"],
    "default": ["Noto Sans Regular"]
  },
  "layers": []
}
```

- Each stack is a non-empty array of non-empty font names. The fonts themselves are registered with the engine at
  runtime (Level ships Noto Sans).
- A symbol layer without `font` uses the stack named `default`, or the engine's built-in Noto Sans Regular if there is
  none.
- Referring to a font name that isn't in `fonts` is an error.

---

## 5. Colours and the palette

### 5.1 Colour values

Colours are **sRGB** and **not premultiplied**. Wherever a colour is expected, these forms work (they are all
expressions, see [§9](#9-expressions)):

| Form | Example | Meaning |
|---|---|---|
| `#rgb` | `#f80` | Hex, 4 bits per channel. |
| `#rgba` | `#f808` | Hex with alpha. |
| `#rrggbb` | `#ff8800` | Hex, 8 bits per channel. |
| `#rrggbbaa` | `#ff880080` | Hex with alpha. |
| `rgb(r, g, b)` | `rgb(255, 136, 0)` | Channels 0–255, or percentages. |
| `rgba(r, g, b, a)` | `rgba(255, 136, 0, 0.5)` | Alpha 0–1, or a percentage. |
| `hsl(h, s, l)` | `hsl(32, 100%, 50%)` | Hue in degrees; saturation and lightness in percent (the `%` is optional). |
| `hsla(h, s, l, a)` | `hsla(32, 100%, 50%, 0.5)` | With alpha. |
| `@token` | `@water` | A palette colour. |

Hex digits are case-insensitive. Out-of-range channels are clamped. There are no colour names: `"red"` would read a
feature property called `red`, so it is rejected (see [§9.9](#99-typing-rules)).

Colours are **interpolated in sRGB (gamma) space**, channel by channel, without premultiplying. This matches how design
tools blend, so a gradient from `#000000` to `#ffffff` passes through `#808080`. It applies to `interpolate`, `mix`,
transitions and theme cross-fades.

### 5.2 The palette

`colors` is the base palette: token names mapped to colours. Anything that takes a colour can use a token as `@name`.

```jsonc
{
  "version": 1,
  "colors": {
    "land": "#f3f3f1",
    "water": "#cdd1d6",
    "water_line": "mix(@water, #000000, 0.15)",   // derived from another token
    "halo": "@land",                              // an alias
    "label": "rgba(0, 0, 0, 0.8)"
  },
  "layers": [
    { "id": "land", "type": "background", "color": "@land" }
  ]
}
```

- Token names match `[A-Za-z_][A-Za-z0-9_]*` (no hyphens, since `@road-casing` would read as a subtraction).
- A palette value is any constant colour expression. It may refer to other tokens, and those references are resolved
  **per theme**: in the example, a theme that overrides `water` also changes `water_line`. Cycles are errors.
- Referring to a token that isn't in `colors` is an error, in layers and in themes.

---

## 6. Themes

A theme overrides some palette tokens. Everything else in the style stays the same, so switching theme only changes
colours: the engine cross-fades from the old palette to the new one (see [Transitions](#11-transitions)) without
rebuilding geometry (see [Evaluation classes](#10-evaluation-classes) for the one exception).

```jsonc
{
  "version": 1,
  "colors": { "land": "#f3f3f1", "water": "#cdd1d6", "label": "#333333", "halo": "@land" },
  "themes": {
    "dark": { "land": "#111111", "water": "#1a1d21", "label": "#dddddd" },
    "sepia": { "land": "#f1e7d0" }
  },
  "layers": [
    { "id": "land", "type": "background", "color": "@land" }
  ]
}
```

- A theme can only override tokens that exist in `colors`. Its values follow the same rules as palette values, and
  they may refer to any token (resolved within that theme).
- With no theme selected, the base palette applies. In the `dark` theme above, `halo` follows the dark `land`.
- The runtime API resolves a theme to a complete palette (`Style::palette(Some("dark"))`) and can blend two palettes
  (`Palette::lerp(&light, &dark, t)`) for animated switches.

---

## 7. Layers

`layers` is an ordered array: each layer is drawn over the ones before it. Symbol layers too: their labels are drawn
over the layers below them and under the layers above, so a circle layer added over a base map's labels (an app's
pins) covers them. Symbol layers next to each other draw as one, which keeps one label's halo off another's text: all
their halos, then their glyphs and icons. A layer with `text_background` starts afresh: its boxes go over the labels
of the symbol layers below it, and its text over its boxes. The location puck and an app's markers are drawn over
every layer.

### 7.1 Common fields

| Key | Type | Default | Meaning |
|---|---|---|---|
| `id` | string | required | Unique, non-empty. |
| `type` | string | required | `background`, `fill`, `line`, `symbol` or `circle`. |
| `source` | source id | required | The source to draw. Not allowed on `background`. |
| `source_layer` | string | — | The tile layer to read. Required for vector sources, not allowed for GeoJSON sources or `background`. |
| `filter` | Bool expression | all features | Which features to draw. Not allowed on `background`. May use `zoom` and feature data (Z F). |
| `minzoom` | number, 0–24 | `0` | The layer is drawn when `minzoom ≤ zoom < maxzoom`. |
| `maxzoom` | number, 0–24 | `24` | Must be greater than `minzoom`. |
| `visible` | bool | `true` | Hidden layers are not drawn, and their tiles are not built. |
| `transition` | whole number ≥ 0 | the style's `transition` | Paint transition duration for this layer, in ms. |
| `interactive` | bool | `false` | Include this layer's features in click hit tests and events. |
| `accessibility` | object | none | `{ "label": <String expression> }`. Visible features of the layer are reported to the platform's accessibility services with this label (Z F S). |
| `sort_key` | Number expression | none | Symbol and circle layers only. See those types. |

In `filter`, `sort_key` and other layout properties, `zoom` is the zoom of the tile being built (a whole number). See
[Evaluation classes](#10-evaluation-classes).

```jsonc layer
{
  "id": "poi-cafes",
  "type": "symbol",
  "source": "base",
  "source_layer": "poi",
  "filter": "class == 'cafe' && has('name')",
  "minzoom": 15,
  "interactive": true,
  "accessibility": { "label": "name + ', café'" },
  "icon": "'cafe'",
  "text": "name",
  "text_anchor": "top",
  "text_offset": [0, 0.8]
}
```

### 7.2 Property values

Every layer type has its own properties, listed in [§8](#8-layer-types-and-properties). A property value is one of:

- **A constant** of the property's type: a JSON number, bool or array (`"width": 2`, `"text_offset": [0, 1]`).
- **An expression**: any JSON string (`"width": "rank < 3 ? 4 : 2"`). See [§9](#9-expressions).
- **A multi-line expression**: a JSON array of strings, joined with line breaks. This keeps long expressions readable,
  since JSON strings can't span lines.
- **A keyword**, for keyword properties (such as `text_anchor`): a string that is exactly one of the keywords is that
  keyword. Any other string is an expression that must produce one of the keywords.

```jsonc layer
{
  "id": "road-width-example",
  "type": "line",
  "source": "base",
  "source_layer": "transportation",
  "width": [
    "interpolate(exp(1.5), zoom,",
    "  10 => match(class, ['motorway', 'trunk'] => 2, 'primary' => 1.5, _ => 0.75),",
    "  18 => match(class, ['motorway', 'trunk'] => 28, 'primary' => 20, _ => 10))"
  ],
  "cap": "round"
}
```

Each property also has a **kind**, which decides when it is computed and what a change to it costs:

| Kind | Computed | Can use (see [§10](#10-evaluation-classes)) |
|---|---|---|
| **paint** | Per frame for zoom; per feature when the tile is built; per state change for feature state. Cheap to change. | `zoom`, feature data, feature state, palette |
| **layout** | When the tile is built. Changing one rebuilds the layer's tiles. | `zoom` (the tile's zoom), feature data, palette |
| **constant** | Once. Only constants are allowed. | nothing |

The **Expressions** column of the property tables lists what each property may depend on: **Z** (`zoom`), **F**
(feature data: properties, id, geometry type) and **S** (feature state). `—` means constants only. The palette can be
used by any property that takes an expression.

Numeric ranges are checked for constants (an out-of-range constant is an error) and clamped for expression results.

---

## 8. Layer types and properties

### 8.1 background

Fills the whole map. Takes no `source`, `source_layer` or `filter`.

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `color` | color | `"#000000"` | | paint | Z |
| `opacity` | number | `1` | 0–1 | paint | Z |

```jsonc layer
{ "id": "background", "type": "background", "color": "@land", "opacity": "interpolate(linear, zoom, 0 => 0.8, 6 => 1)" }
```

### 8.2 fill

Filled polygons.

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `color` | color | `"#000000"` | | paint | Z F S |
| `opacity` | number | `1` | 0–1 | paint | Z F S |
| `outline_color` | color | none | draws an antialiased outline when set | paint | Z F S |
| `outline_width` | number | `1` | dp, ≥ 0 | paint | Z F S |
| `antialias` | bool | `true` | antialiased edges | constant | — |

```jsonc layer
{
  "id": "parks",
  "type": "fill",
  "source": "base",
  "source_layer": "park",
  "color": "@park",
  "opacity": "interpolate(linear, zoom, 8 => 0, 10 => 1)",
  "outline_color": "mix(@park, #000000, 0.1)",
  "outline_width": 1
}
```

### 8.3 line

Stroked lines. `width` and `offset` are evaluated in the shader, so zooming never re-tessellates.

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `color` | color | `"#000000"` | | paint | Z F S |
| `opacity` | number | `1` | 0–1 | paint | Z F S |
| `width` | number | `1` | dp, ≥ 0 | paint | Z F S |
| `offset` | number | `0` | dp; positive is right of the line's direction | paint | Z F S |
| `blur` | number | `0` | dp, ≥ 0 | paint | Z F S |
| `dasharray` | number[] | none | 1–8 lengths ≥ 0, in line widths; dash, gap, dash… (odd lists repeat). With `"cap": "round"` every dash gets round ends reaching half a width past it, so `[0, 2]` is a dotted line | paint | Z |
| `cap` | keyword | `"butt"` | `butt`, `round`, `square` | constant | — |
| `join` | keyword | `"miter"` | `miter`, `bevel`, `round` | constant | — |
| `miter_limit` | number | `2` | ≥ 1; sharper joins are bevelled | constant | — |

```jsonc layer
{
  "id": "rail",
  "type": "line",
  "source": "base",
  "source_layer": "transportation",
  "filter": "class == 'rail' && brunnel != 'tunnel'",
  "color": "#b5b5b5",
  "width": "interpolate(linear, zoom, 12 => 1, 18 => 3)",
  "dasharray": [3, 3],
  "cap": "butt",
  "join": "round"
}
```

### 8.4 symbol

Text and icons, placed at points or along lines, with collision detection. The properties come in five groups.

**Placement**

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `placement` | keyword | `"point"` | `point`, `line` (repeated along the line), `line_center` (once, at the middle) | constant | — |
| `spacing` | number | `250` | dp between labels on a line, ≥ 1 | layout | Z |
| `max_angle` | number | `45` | degrees, 0–180: the most a line label may bend within 1 em | layout | Z |
| `allow_overlap` | bool | `false` | draw even if it collides | constant | — |
| `ignore_placement` | bool | `false` | don't block other symbols | constant | — |
| `optional` | bool | `false` | with text and icon: show the icon alone when the text collides | constant | — |
| `padding` | number | `2` | dp added around the collision box, ≥ 0 | layout | Z F |
| `sort_key` | number | none | lower values are placed first | layout | Z F |

**Text content**

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `text` | string | none | the label text; always an expression | layout | Z F |
| `font` | font name | none | a key of `fonts`; defaults to the `default` stack | constant | — |
| `text_size` | number | `16` | dp, ≥ 0; zoom changes apply smoothly every frame | layout | Z F |
| `text_transform` | keyword | `"none"` | `none`, `uppercase`, `lowercase` | layout | Z F |
| `text_max_width` | number | `10` | em, ≥ 0; longer text wraps (balanced lines); `0` disables wrapping | layout | Z F |
| `text_line_height` | number | `1.2` | em, ≥ 0 | layout | Z F |
| `text_letter_spacing` | number | `0` | em (may be negative) | layout | Z F |

**Text position**

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `text_anchor` | keyword | `"center"` | `center`, `left`, `right`, `top`, `bottom`, `top_left`, `top_right`, `bottom_left`, `bottom_right`: the part of the text placed at the anchor point | layout | Z F |
| `text_variable_anchors` | keyword[] | none | anchors tried in order until one fits; overrides `text_anchor` | constant | — |
| `text_offset` | [number, number] | `[0, 0]` | em; `[x, y]`, y down | layout | Z F |
| `text_justify` | keyword | `"center"` | `auto` (follows the anchor), `left`, `center`, `right` | layout | Z F |
| `text_rotation_alignment` | keyword | `"auto"` | `map`, `viewport`, `auto` (`map` for line placement, else `viewport`) | constant | — |
| `text_slant` | number | `0` | degrees, −45–45: synthetic italic | layout | Z F |

**Text paint**

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `text_color` | color | `"#000000"` | | paint | Z F S |
| `text_opacity` | number | `1` | 0–1 | paint | Z F S |
| `halo_color` | color | `"#00000000"` | | paint | Z F S |
| `halo_width` | number | `0` | dp, ≥ 0 | paint | Z F S |
| `halo_blur` | number | `0` | dp, ≥ 0 | paint | Z F S |
| `text_background` | object | none | a box behind the text, for pill labels | paint | Z F S |
| `text_background.color` | color | `"#ffffff"` | | paint | Z F S |
| `text_background.padding` | [number, number] | `[6, 3]` | dp, `[x, y]`, ≥ 0 | layout | Z F |
| `text_background.radius` | number | `0` | dp, ≥ 0; clamped to half the box height, so large values make a pill | paint | Z F S |
| `text_background.shadow` | object | none | a drop shadow under the box | paint | Z F S |
| `text_background.shadow.color` | color | `"#00000040"` | | paint | Z F S |
| `text_background.shadow.blur` | number | `4` | dp, ≥ 0 | paint | Z F S |
| `text_background.shadow.offset` | [number, number] | `[0, 1]` | dp, `[x, y]`, y down | paint | Z F S |

**Icons**

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `icon` | string | none | an image name registered with the engine; always an expression | layout | Z F |
| `icon_size` | number | `1` | scale factor, ≥ 0; zoom changes apply smoothly every frame | layout | Z F |
| `icon_color` | color | `"#000000"` | tint; SDF icons only | paint | Z F S |
| `icon_opacity` | number | `1` | 0–1 | paint | Z F S |
| `icon_anchor` | keyword | `"center"` | the same keywords as `text_anchor` | layout | Z F |
| `icon_offset` | [number, number] | `[0, 0]` | dp, `[x, y]`, y down | layout | Z F |
| `icon_rotate` | number | `0` | degrees clockwise | layout | Z F |

**Icons come from the app.** Level has no built-in markers: an app registers each icon under a name, and styles pick
names, per feature if they like (`"icon": "'pin-' + severity"`). Anything the app can draw can be a marker:

- an image: RGBA pixels at a pixel ratio (`Engine::add_icon`; a `Bitmap` on Android, a `UIImage` on iOS);
- SVG path data, filled and stroked, drawn at the screen's exact density (`Engine::add_vector_icon`; `VectorIcon` on
  Android, `LevelVectorIcon` on iOS);
- a whole SVG document, with gradients, groups, opacity, clipping, masks and filters (`Engine::add_svg_icon`; needs
  the `svg` build feature).

Registering a name again replaces the icon everywhere, and labels are laid out again with its new size. Each can be a
**colour icon**, drawn as it is (`icon_color` doesn't apply; `icon_opacity` does), or an **SDF icon**, which keeps only
the shape and takes `icon_color`, like text. A name nothing is registered under draws nothing; a symbol with text
still shows its text.

Icons turn with `text_rotation_alignment` too: along the line for line placement (`auto`), upright otherwise. With
`"text_rotation_alignment": "viewport"`, line labels are drawn straight and upright on their anchor instead of along
the line, and can have a `text_background` (route shields); backgrounds show only on straight text.

`text` and `icon` are **string properties**, and string properties are **always expressions**: `"text": "name"` shows
each feature's `name`, and literal text is quoted inside the expression: `"text": "'Hello'"`, `"icon": "'pin'"`.
This is deliberate:

1. It is the one rule every property follows ("a string is an expression"), with no second template language and no
   escaping rules to learn.
2. Labels and icons are data-driven in almost every style, so the common case is the shortest: `"text": "name"`,
   `"text": "localized_name()"`, `"icon": "class + '_11'"`.
3. There is never a doubt whether `"name"` means the text *name* or the feature's name, and literal text is
   type-checked like everything else. When a string property doesn't parse or has the wrong type, the error suggests
   the quoted form.

A symbol layer needs `text`, `icon` or both; without either it draws nothing, which is a warning.

```jsonc layer
{
  "id": "place-labels",
  "type": "symbol",
  "source": "base",
  "source_layer": "place",
  "filter": "class in ['city', 'town']",
  "text": "localized_name()",
  "font": "medium",
  "text_size": "interpolate(linear, zoom, 8 => 12, 14 => 18)",
  "text_transform": "class == 'city' ? 'uppercase' : 'none'",
  "text_letter_spacing": 0.05,
  "text_max_width": 8,
  "text_variable_anchors": ["top", "bottom", "left", "right"],
  "text_color": "@label",
  "halo_color": "@halo",
  "halo_width": 1.5,
  "sort_key": "rank"
}
```

A pill label with a shadow, and an icon:

```jsonc layer
{
  "id": "route-shields",
  "type": "symbol",
  "source": "base",
  "source_layer": "transportation_name",
  "filter": "has('ref') && length(ref) <= 6",
  "placement": "line",
  "spacing": 400,
  "text": "ref",
  "font": "medium",
  "text_size": 11,
  "text_rotation_alignment": "viewport",
  "text_color": "#ffffff",
  "text_background": {
    "color": "state.hover ? @accent : #2b6cb0",
    "padding": [6, 2],
    "radius": 100,
    "shadow": { "color": "#00000033", "blur": 3, "offset": [0, 1] }
  },
  "icon": "'shield'",
  "icon_size": 0.75,
  "icon_color": "#2b6cb0",
  "optional": true
}
```

### 8.5 circle

Circles at points, with an analytic stroke, blur and drop shadow. Each point of a point feature gets a circle (a
multipoint feature gets several); lines and polygons draw nothing.

| Property | Type | Default | Units / range | Kind | Expressions |
|---|---|---|---|---|---|
| `radius` | number | `5` | dp, ≥ 0 | paint | Z F S |
| `color` | color | `"#000000"` | | paint | Z F S |
| `opacity` | number | `1` | 0–1 | paint | Z F S |
| `stroke_width` | number | `0` | dp, ≥ 0; drawn outside the radius | paint | Z F S |
| `stroke_color` | color | `"#000000"` | | paint | Z F S |
| `stroke_opacity` | number | `1` | 0–1 | paint | Z F S |
| `blur` | number | `0` | 0–1, as a fraction of the radius with the stroke: the edge fades inwards over that much, so `1` leaves only the centre fully opaque | paint | Z F S |
| `shadow` | object | none | a drop shadow of the whole circle, under it | paint | Z F S |
| `shadow.color` | color | `"#00000040"` | | paint | Z F S |
| `shadow.blur` | number | `4` | dp, ≥ 0 | paint | Z F S |
| `shadow.offset` | [number, number] | `[0, 1]` | dp, `[x, y]`, y down on the screen | paint | Z F S |
| `sort_key` | number | none | lower values are drawn first (below), within each tile | layout | Z F |

Circles face the screen: they stay round and keep their size in dp whatever the map's bearing and pitch (a pitched
map doesn't shrink them in the distance), and their shadows fall down the screen. They are drawn in layer order, and a
circle near a tile's edge is whole. The fill and the stroke each cover their own part of the circle, so a translucent
fill doesn't show the stroke through it. The shadow is blurred like a CSS box shadow (a Gaussian of half the blur), and
a circle's shadow falls on the circles drawn before it.

```jsonc layer
{
  "id": "place-clusters",
  "type": "circle",
  "source": "places",
  "filter": "has('point_count')",
  "radius": "step(point_count, 14, 10 => 18, 100 => 24)",
  "color": "@accent",
  "stroke_width": 2,
  "stroke_color": "#ffffff",
  "shadow": { "color": "#00000059", "blur": 6, "offset": [0, 2] },
  "sort_key": "point_count"
}
```

### 8.6 Reserved layer types

`raster`, `fill_extrusion`, `heatmap` and `hillshade` are reserved for later versions. Using them is an error that says
so.

---

## 9. Expressions

Expressions are written in JSON strings. They are parsed and type-checked when the style loads, so every mistake is
reported up front with its line and column, and they are compiled to a small tree with constants folded, which makes
evaluation fast and allocation-free for numbers, bools and colours.

### 9.1 Literals

| Literal | Examples | Type |
|---|---|---|
| Number | `3`, `-1.5`, `.5`, `1e3` | Number |
| String | `'text'`, `"text"` (escapes: `\\` `\'` `\"` `\n` `\t` `\u{e9}`) | String |
| Bool | `true`, `false` | Bool |
| Null | `null` | Value |
| Colour | `#fff`, `#ffffffcc` | Color |
| Array | `[1, 2]`, `['a', 'b']`, `[]` | Array |

Single quotes are easiest inside JSON strings, because double quotes need escaping there (`"\"text\""`).

### 9.2 Reading data

| Syntax | Type | Reads |
|---|---|---|
| `class` | Value | The feature property `class`. Any identifier (`[A-Za-z_][A-Za-z0-9_]*`) that isn't a keyword or a function call reads a property. A missing property is `null`. |
| `get('name:latin')` | Value | Any property, including keys that aren't identifiers. The key must be a string literal. |
| `has('key')` | Bool | Whether the feature has the property (even if its value is `null`). |
| `zoom` | Number | The zoom level. |
| `geometry_type()` | String | `'point'`, `'line'` or `'polygon'` (multi-geometries included). |
| `feature_id()` | Value | The feature id (a number or string), or `null`. |
| `state.key`, `state('key')` | Value | Feature state, see [§12](#12-feature-state). Missing state is `null`. |
| `@token` | Color | A palette colour, see [§5](#5-colours-and-the-palette). |
| `localized_name()` | Value | The feature's name in the map language: `name:<language>`, then `name:en`, `name:latin`, then `name`. |

The keywords `true`, `false`, `null`, `zoom`, `state`, `in`, `not` and `_` can't be used as bare property names: use
`get('zoom')` for a property called `zoom`.

`localized_name()` skips missing and empty values. With a language that has a region or script (`pt-BR`, `zh-Hant`),
it tries the full tag first and then the primary language (`name:pt-BR`, then `name:pt`). With no map language set, it
starts at `name:en`.

### 9.3 Operators

From highest to lowest precedence:

| Operators | Meaning | Associativity |
|---|---|---|
| `f(…)`, `[…]`, `(…)`, `state.key` | calls, arrays, grouping, state access | |
| `!x`, `-x` | not, negate | right |
| `*` `/` `%` | multiply, divide, remainder (sign of the left side) | left |
| `+` `-` | add or concatenate, subtract | left |
| `??` | null-coalescing | right |
| `<` `<=` `>` `>=` `in` `not in` | comparison and membership | none |
| `==` `!=` | equality | none |
| `&&` | and (short-circuit) | left |
| `\|\|` | or (short-circuit) | left |
| `c ? a : b` | conditional | right |

Comparisons don't chain: `1 < x < 5` is an error; write `1 < x && x < 5`.

- **`+`** adds numbers and concatenates strings. If either side is a String, the result is the concatenation, and the
  other side is converted with `to_string`. If both sides are Numbers, it adds. If a side is a Value (feature data), it
  decides at runtime by the same rule.
- **`==` / `!=`** work on any two values. Values of different types are never equal (`'5' == 5` is false), numbers
  compare numerically, and arrays element by element. Comparing two constants of different types is an error, since
  it is always false.
- **`<` `<=` `>` `>=`** compare two numbers, or two strings (by Unicode code point). Anything else, including `null`,
  compares as `false`.
- **`x in [a, b]`** is `true` if `x == a || x == b`. `x not in […]` is its negation. The right side is usually an
  array literal, which is compiled into a set.
- **`a ?? b`** is `a`, unless `a` is `null` or fails at runtime (a type error, division by zero…); then it is `b`.
- **`&&`, `||`, `!` and `?:`** take Bools. A `null` there counts as `false`, so `state.hover ? a : b` works for
  features with no state.

### 9.4 Functions

**Data access** is in [§9.2](#92-reading-data).

**Control flow**

| Function | Result |
|---|---|
| `match(input, label => value, …, _ => default)` | The value of the first arm whose label equals `input`, else `default`. A label is a string, number or bool literal, or an array of them (`['a', 'b'] => v`). Labels must be unique. The `_` arm is required and comes last. |
| `interpolate(curve, input, stop => value, …)` | A smooth function of `input`: below the first stop, the first value; above the last, the last value; in between, the two neighbouring values blended by `curve`. Stops are number literals in increasing order. Values are Numbers, Colors or Arrays of numbers of the same length. |
| `step(input, value0, stop => value, …)` | `value0` when `input` is below the first stop, otherwise the value of the last stop that is `≤ input`. Stops are number literals in increasing order. |
| `coalesce(a, b, …)` | The first argument that is not `null` and doesn't fail, else `null`. |

Interpolation curves, where `t` is the input's position between the two stops (0 to 1):

| Curve | Blend factor |
|---|---|
| `linear` | `t` |
| `exp(base)` | `(base^(t·d) − 1) / (base^d − 1)`, where `d` is the distance between the stops. `base` > 0; `exp(1)` is linear. Values above 1 grow faster towards the upper stop, which suits sizes over zoom. |
| `bezier(x1, y1, x2, y2)` | The cubic Bézier through (0, 0), (x1, y1), (x2, y2), (1, 1), like CSS `cubic-bezier`. `x1` and `x2` must be in 0–1. |

**Maths** (all take and return Numbers)

| Function | Result |
|---|---|
| `min(a, b, …)`, `max(a, b, …)` | The smallest or largest argument. |
| `abs(x)` | The absolute value. |
| `round(x)` | The nearest whole number; halves round away from zero. |
| `floor(x)`, `ceil(x)` | Rounded down or up. |
| `sqrt(x)` | The square root. |
| `pow(x, y)` | `x` to the power `y`. |
| `clamp(x, lo, hi)` | `x` limited to `lo`–`hi`. |
| `ln(x)`, `log2(x)` | Natural and base-2 logarithms. |

A result that isn't a finite number (division by zero, `sqrt(-1)`, `ln(0)`…) is a runtime failure, which `??` and
`coalesce` can catch.

**Strings**

| Function | Result |
|---|---|
| `upper(s)`, `lower(s)` | Upper or lower case (Unicode-aware). |
| `concat(a, b, …)` | All arguments converted with `to_string` and joined. |
| `to_string(x)` | `null` → `''`; `true`/`false`; numbers without a trailing `.0` (`3`, `2.5`); colours as `#rrggbb` or `#rrggbbaa`; arrays as `[1, 2]`. |
| `to_number(x)` | Numbers unchanged; strings parsed (surrounding spaces allowed); `true` → 1, `false` → 0. Anything else fails. |
| `length(x)` | The number of characters in a string, or of items in an array. |

**Colours**

| Function | Result |
|---|---|
| `rgb(r, g, b)`, `rgba(r, g, b, a)` | Channels 0–255, alpha 0–1. Literal arguments may be percentages: `rgb(100%, 50%, 0%)`. |
| `hsl(h, s, l)`, `hsla(h, s, l, a)` | Hue in degrees, saturation and lightness in percent. |
| `mix(a, b, t)` | `a` blended towards `b` by `t` (0–1), in sRGB. |
| `alpha(c, a)` | `c` with its alpha replaced by `a` (0–1). |

### 9.5 Examples

The examples below are evaluated against this sample feature, at zoom 14, with map language `de`, and with the
palette of the [reference style](#16-about-this-document). Each line shows an expression and, after `//`, its value.

```json sample-feature
{
  "zoom": 14,
  "language": "de",
  "geometry_type": "line",
  "id": 42,
  "properties": {
    "class": "primary",
    "brunnel": "bridge",
    "name": "Hawthorne Boulevard",
    "name:de": "Hawthorne-Boulevard",
    "name:en": "Hawthorne Boulevard",
    "ref": "US 26",
    "rank": 3,
    "oneway": 1,
    "population": 652503,
    "ele": 15.5,
    "color": "#3366cc",
    "empty": ""
  },
  "state": { "hover": true }
}
```

Data access:

```expr
class                                    // 'primary'
get('name:de')                           // 'Hawthorne-Boulevard'
has('name:fr')                           // false
missing                                  // null
zoom                                     // 14
geometry_type()                          // 'line'
feature_id()                             // 42
state.hover                              // true
state('selected')                        // null
localized_name()                         // 'Hawthorne-Boulevard'
@accent                                  // #e8590c
```

Operators:

```expr
rank * 2 + 1                             // 7
7 % 3                                    // 1
-rank                                    // -3
name + ' (' + ref + ')'                  // 'Hawthorne Boulevard (US 26)'
ele + ' m'                               // '15.5 m'
'n' + 1                                  // 'n1'
rank == 3                                // true
rank == '3'                              // false
class == 'primary' && brunnel != 'tunnel'  // true
class in ['primary', 'secondary']        // true
class not in ['motorway', 'trunk']       // true
rank in [1, 2]                           // false
ele < 20                                 // true
missing < 20                             // false
'abc' < 'abd'                            // true
!has('name')                             // false
state.selected ? 1 : 0                   // 0
missing ?? 'n/a'                         // 'n/a'
1 / 0 ?? -1                              // -1
rank > 2 ? 'major' : 'minor'             // 'major'
```

Functions:

```expr
match(class, 'motorway' => 6, ['trunk', 'primary'] => 4, _ => 1)   // 4
match(rank, 1 => 'a', 2 => 'b', _ => 'c')                          // 'c'
interpolate(linear, zoom, 10 => 1, 18 => 9)                        // 5
interpolate(exp(2), zoom, 12 => 0, 16 => 150)                      // 30
interpolate(bezier(0.42, 0, 0.58, 1), zoom, 12 => 0, 16 => 100)    // 50
interpolate(linear, zoom, 10 => #000000, 18 => #cc88ee)            // #664477
interpolate(linear, zoom, 10 => [0, 0], 18 => [4, 2])              // [2, 1]
interpolate(linear, population, 0 => 8, 1000000 => 18)             // 14.52503
step(zoom, 'small', 12 => 'medium', 15 => 'large')                 // 'medium'
coalesce(get('name:fr'), empty, name)                              // ''
min(rank, 10, 2)                                                   // 2
max(1, rank)                                                       // 3
abs(-3)                                                            // 3
round(2.5)                                                         // 3
round(-2.5)                                                        // -3
floor(2.7)                                                         // 2
ceil(2.1)                                                          // 3
sqrt(16)                                                           // 4
pow(2, 10)                                                         // 1024
clamp(rank, 1, 2)                                                  // 2
ln(1)                                                              // 0
log2(8)                                                            // 3
round(population / 1000)                                           // 653
upper(name)                                                        // 'HAWTHORNE BOULEVARD'
lower('ÉTÉ')                                                       // 'été'
concat(ref, ' / ', rank, missing)                                  // 'US 26 / 3'
to_string(2.50)                                                    // '2.5'
to_string(#ff8800)                                                 // '#ff8800'
to_number(' 12.5 ') + 1                                            // 13.5
to_number('abc') ?? 0                                              // 0
length(name)                                                       // 19
length([1, 2, 3])                                                  // 3
rgb(255, 136, 0)                                                   // #ff8800
rgba(0, 0, 0, 50%)                                                 // #00000080
hsl(210, 50%, 40%)                                                 // #336699
mix(#ff0000, #0000ff, 0.5)                                         // rgb(127.5, 0, 127.5)
alpha(@accent, 0.5)                                                // rgba(232, 89, 12, 0.5)
get('color')                                                       // '#3366cc'
```

A string from feature data becomes a colour where a colour is expected (see [§9.9](#99-typing-rules)), so
`"color": "get('color')"` draws this feature in `#3366cc`.

### 9.6 Grammar

```text
expression   = conditional ;
conditional  = or [ "?" expression ":" conditional ] ;
or           = and { "||" and } ;
and          = equality { "&&" equality } ;
equality     = relation [ ( "==" | "!=" ) relation ] ;
relation     = coalesce [ ( "<" | "<=" | ">" | ">=" | "in" | "not" "in" ) coalesce ] ;
coalesce     = additive [ "??" coalesce ] ;
additive     = term { ( "+" | "-" ) term } ;
term         = unary { ( "*" | "/" | "%" ) unary } ;
unary        = ( "!" | "-" ) unary | primary ;
primary      = number | string | colour | "true" | "false" | "null" | "zoom"
             | "@" identifier
             | "state" "." identifier
             | identifier "(" [ argument { "," argument } [ "," ] ] ")"
             | identifier
             | "[" [ expression { "," expression } [ "," ] ] "]"
             | "(" expression ")" ;
argument     = ( expression | "_" ) [ "=>" expression ] | number "%" ;
identifier   = ( letter | "_" ) { letter | digit | "_" } ;
number       = digits [ "." digits ] [ exponent ] | "." digits [ exponent ] ;
colour       = "#" hex-digits ;        (3, 4, 6 or 8 digits)
string       = "'" { char } "'" | '"' { char } '"' ;
```

`label => value` arguments are only valid in `match`, `interpolate` and `step`, and `number %` only in `rgb`, `rgba`,
`hsl` and `hsla`. Whitespace, including line breaks, is allowed between any two tokens. Expressions can nest up to 64
levels deep.

### 9.7 Types

Every expression has a static type, inferred and checked when the style loads:

| Type | Values |
|---|---|
| Number | Finite 64-bit floating-point numbers. |
| String | Unicode text. |
| Bool | `true` or `false`. |
| Color | An sRGB colour with alpha. |
| Array | A list, e.g. `Array<Number, 2>`. |
| Value | Anything, including `null`: the type of feature data, feature state and `null`. |

A property's expression must produce the property's type (for keyword properties, a String that is one of the
keywords). Type errors are load errors, with the line and column of the offending part of the expression.

### 9.8 Runtime failures

Feature data is only known at runtime, so an expression can still fail while it is evaluated: reading `rank * 2`
where `rank` is a string, dividing by zero, or a `match` input that is `null`… Failures never crash, and never produce
garbage:

- `a ?? b` and `coalesce(…)` catch a failure and move on to the next argument.
- A failing **filter** excludes the feature.
- A failing **property** uses the property's default.

### 9.9 Typing rules

Where an expression of type Value (feature data or state) is used as another type, it is converted at runtime:

| Expected | Accepted at runtime | Otherwise |
|---|---|---|
| Number | a number | failure |
| String | a string; numbers and bools are converted with `to_string` | failure (`null` too) |
| Bool | a bool; `null` counts as `false` | failure |
| Color | a colour, or a string in a colour syntax (hex, `rgb()`, `rgba()`, `hsl()`, `hsla()`) | failure |
| Array | an array whose items fit | failure |

Static values are not converted implicitly: `"text": "rank + 1"` is fine (Value `+` Number is decided at runtime),
but `"text": "1 + 2"` is a type error (Number where a String is expected). Use `to_string(…)` or `to_number(…)`.

Two more load-time checks catch common slips:

- In a **colour** or **keyword** property, an expression that is only a bare identifier (`"color": "red"`,
  `"text_anchor": "centre"`) is an error, because it is almost always a colour name or a misspelt keyword. To really
  read a feature property there, write `get('red')`.
- Comparing `geometry_type()` with anything other than `'point'`, `'line'` or `'polygon'` is an error.

Invalid expressions, and what they report:

```expr invalid
class in 'primary'                  // error: the right side of `in` must be an array
get(name)                           // error: get() needs a string literal
3 < 'a'                             // error: can't compare Number with String
1 < rank < 5                        // error: comparisons can't be chained
zoom()                              // error: `zoom` is not a function
interpolate(linear, zoom, 16 => 1, 12 => 2)   // error: stops must increase
match(class, 'a' => 1)              // error: needs a default arm
rgb(1, 2)                           // error: rgb() takes 3 arguments
lenght(name)                        // error: did you mean `length`
@nope                               // error: unknown palette token `@nope`
geometry_type() == 'polygons'       // error: geometry_type() is 'point', 'line' or 'polygon'
'a' + 1 == 2                        // error: always false
#12345                              // error: 3, 4, 6 or 8 hex digits
```

---

## 10. Evaluation classes

When a style loads, every expression gets an **evaluation class**: the set of inputs it depends on. It is what lets the
renderer compute each value in the cheapest place:

| Class | Depends on | Computed |
|---|---|---|
| Constant | nothing | once, at load (constant subexpressions are folded) |
| Zoom | `zoom` | per frame, as a uniform |
| Feature | feature data | per feature at tile build, into vertex attributes |
| Zoom and feature | both | per feature at tile build, at two zoom stops; blended per frame (see below) |
| State | feature state (combines with the others) | like Feature, with each feature's state of the moment; a state change recomputes that feature's values and rewrites just its vertices (labels: its values on the CPU) |

Independently of its class, an expression may read the **palette** (`@token`). Palette colours are uniforms: they
change on theme switches, which don't rebuild tiles. A per-feature colour that *chooses* a token
(`class == 'park' ? @park : @land`, or `match`, `step` and `??` over tokens and plain colours) is stored in the tile
as a reference to the token, so it cross-fades like the rest. Only a per-feature colour that *computes* with a token
(`mix(@land, @water, rank / 10)`, `alpha(@land, …)`, a token in a condition) is baked into the tile; the tiles of
such a source are rebuilt on theme switches (they keep drawing until the rebuild arrives), so prefer choosing between
tokens, and give computed shades their own tokens. An expression may also depend on the **map language**
(`localized_name()`), which rebuilds the affected tiles when the language changes.

**Zoom-and-feature values.** The renderer stores two values per feature and blends them per frame:

1. When it builds a tile that is shown over the zoom range `[z0, z1]` (normally `[tile zoom, tile zoom + 1]`), it asks
   the property for its **zoom stops** for that range, `lower` and `upper`, and evaluates the property for each
   feature at `zoom = lower` and at `zoom = upper`.
2. Each frame, it asks the stops for the **interpolation factor** at the camera zoom and blends the two values with
   it, in the shader for vertex attributes.

The stops and the factor come from the property's outermost `interpolate(…, zoom, …)` (the same curve is used, so
`exp` and `bezier` curves stay exact) or `step(zoom, …)` (the factor is 0 or 1). This is exact whenever no stop lies
strictly inside the range. Other zoom-and-feature expressions, such as
`rank < 3 ? interpolate(linear, zoom, …) : 2`, are sampled at the two ends of the range and blended linearly. For exact
results with feature-dependent curves, put the zoom `interpolate` outermost:

```jsonc layer
{
  "id": "roads-exact",
  "type": "line",
  "source": "base",
  "source_layer": "transportation",
  "width": "interpolate(exp(1.5), zoom, 12 => rank < 3 ? 2 : 1, 18 => rank < 3 ? 24 : 12)"
}
```

---

## 11. Transitions

Paint properties animate when their value changes because of:

- a **theme** switch (the palette cross-fades);
- a **feature state** change, for properties that read `state`;
- a **runtime edit** of a paint property.

The duration is the layer's `transition`, or the style's `transition` (default 300 ms). `0` switches instantly.
Numbers blend linearly, colours in sRGB, and arrays item by item, all with an ease-in-out curve
(`bezier(0.42, 0, 0.58, 1)`). Layout properties, filters and constants never animate: they apply when the layer's tiles
are rebuilt.

```jsonc layer
{
  "id": "incidents",
  "type": "circle",
  "source": "places",
  "transition": 150,
  "radius": "state.selected ? 10 : 6",
  "color": "state.hover ? @accent : #d6336c"
}
```

---

## 12. Feature state

Feature state is small, per-feature data that the app sets at runtime, such as `hover` or `selected`. It is keyed by
source and feature id; vector tile features use their tile id, and GeoJSON features their `id` or `promote_id`
property.

- Read it with `state.key` or `state('key')`. A key that isn't set is `null`, so it counts as `false` in conditions:
  `state.selected ? 3 : 1`.
- It can be used in **paint** properties and `accessibility.label`. Filters and layout properties can't use it: they
  are computed when tiles are built, and a state change never rebuilds tiles. Using it there is a load error that
  explains this.
- Changes animate with the layer's transition: numbers and colours blend; a colour that switches between a palette
  token and another colour switches halfway.
- The app sets it with `set_feature_state(source, id, state)`, which merges keys (a `null` value removes one),
  `remove_feature_state(source, id, key)` (no key: all of it) and reads it back with `feature_state(source, id)`.
  State lasts until it's removed, the source is removed or the style is replaced; it can be set before the feature
  has loaded, and applies to tiles that load later. Rendered-feature queries report each feature's state.
- Paint that reads state is stored per feature, like paint that reads feature data: a tile keeps the vertices of
  features with an id in such layers, and a state change rewrites just those, in every tile that has the feature.
  It costs about as much as a data-driven property, so prefer it to editing a layer's paint per feature.

---

## 13. Runtime editing

A loaded style can be edited while the map is showing. Each edit is validated exactly like the same content in a style
document, and returns a **change** that tells the runtime the least it must redo:

| Change | Meaning |
|---|---|
| `None` | Nothing changed (for example, a property was set to the value it had). |
| `Paint { layer }` | Only paint values changed: update the layer's uniforms. No tile work. |
| `Layout { layer }` | Rebuild that layer's tile buckets: a layout property, the filter, the zoom range, `visible`, `interactive`, `accessibility`, `source_layer`, a paint property whose old or new value is stored per feature (it reads feature data or feature state), or adding or removing a group that holds layout properties (`text_background`, whose `padding` affects collisions). |
| `LayerAdded { layer, index }` | Build buckets for the new layer. |
| `LayerRemoved { layer, index }` | Drop the layer's buckets. |
| `SourceAdded { source }` | A source was added; nothing uses it yet. |
| `SourceRemoved { source }` | Drop the source's tiles. |

The Rust API (mirrored by the C, Kotlin and Swift APIs):

| Call | Notes |
|---|---|
| `add_layer_json(json, before)` | Adds a layer (JSONC), before the layer `before` or on top. |
| `remove_layer(id)` | |
| `set_layer_property(id, name, value)` | `name` is any layer key except `id`, `type` and `source`; nested keys use dots (`text_background.radius`). `null` resets the property to its default. |
| `set_filter(id, expression)` | An empty string removes the filter. |
| `add_source_json(id, json)` | Fails if the id is taken. |
| `remove_source(id)` | Fails while layers use the source. |

Unknown keys are warnings when loading a document, but errors in `set_layer_property`, since there the key is the whole
point of the call.

---

## 14. Errors and warnings

Loading a style reports **every** problem at once. Each diagnostic has a severity, a code, a message, the JSON path,
the line and column (1-based; columns count characters), and usually a hint. Positions inside an expression point at the
offending part of the expression, not just at the string.

| Code | Severity | Meaning |
|---|---|---|
| `json-syntax` | error | The document isn't valid JSONC. |
| `expression-syntax` | error | An expression can't be parsed. |
| `type-mismatch` | error | A value or expression has the wrong type. |
| `invalid-value` | error | A value is out of range or malformed. |
| `missing-key` | error | A required key is missing. |
| `duplicate-key` | error | A key appears twice in one object. |
| `duplicate-layer-id` | error | Two layers have the same id. |
| `unknown-source` | error | A layer uses a source that isn't defined. |
| `unknown-font` | error | A layer uses a font name that isn't in `fonts`. |
| `unknown-token` | error | An expression or theme uses a palette token that isn't in `colors`. |
| `unknown-function` | error | An expression calls a function that doesn't exist. |
| `unknown-layer` | error | A runtime edit names a layer that doesn't exist. |
| `source-layer` | error | A bad combination of layer type, `source` and `source_layer`. |
| `invalid-dependency` | error | An expression uses `zoom`, feature data or feature state where the property can't. |
| `palette-cycle` | error | Palette tokens refer to each other in a cycle. |
| `unsupported` | error | A feature reserved for a later version (raster or PMTiles sources, other layer types). |
| `version` | error | `version` is missing or not `1`. |
| `unknown-key` | warning | A key that isn't part of the format; it is ignored. (An error in `set_layer_property`.) |
| `deprecated` | warning | A legacy spelling was accepted, such as `source-layer` for `source_layer`. |
| `no-effect` | warning | Something valid that does nothing, such as a symbol layer with neither `text` nor `icon`. |

Deprecated spellings that still work: hyphenated keys (`text-size` for `text_size`), `"visibility": "none"` for
`"visible": false`, and `url` for `tilejson` on vector sources. Keys spelled the Mapbox way, with the layer type as a
prefix (`line-width`, `text-font`, `icon-image`, `text-field`), are unknown keys, and their hint names the Level Style
key (`width`, `font`, `icon`, `text`).

This style has four mistakes:

```jsonc invalid
{
  "version": 1,
  "sources": { "base": { "type": "vector", "tilejson": "https://example.com/tiles.json" } },
  "colors": { "road": "#ffffff" },
  "layers": [
    { "id": "roads", "type": "line", "source": "bsae", "source_layer": "transportation",
      "color": "@raod", "width": "interpolate(linear, zoom, 10 => 1, 16 => '4')" },
    { "id": "labels", "type": "symbol", "source": "base", "source_layer": "place",
      "text": "name", "text_sise": 12 }
  ]
}
```

```text
error[unknown-source]: unknown source "bsae"
 --> 6:48 at layers[0].source (layer "roads")
  |
6 |     { "id": "roads", "type": "line", "source": "bsae", "source_layer": "transportation",
  |                                                ^^^^^^
  = hint: did you mean "base"?

error[unknown-token]: unknown palette token `@raod`
 --> 7:17 at layers[0].color (layer "roads")
  |
7 |       "color": "@raod", "width": "interpolate(linear, zoom, 10 => 1, 16 => '4')" },
  |                 ^^^^^
  = hint: did you mean `@road`?

error[type-mismatch]: interpolate() can only blend numbers, colours and arrays of numbers, but this value is a String
 --> 7:76 at layers[0].width (layer "roads")
  |
7 |       "color": "@raod", "width": "interpolate(linear, zoom, 10 => 1, 16 => '4')" },
  |                                                                            ^^^
  = hint: write 4, without quotes

warning[unknown-key]: unknown key `text_sise` in a symbol layer
 --> 9:23 at layers[1].text_sise (layer "labels")
  |
9 |       "text": "name", "text_sise": 12 }
  |                       ^^^^^^^^^^^
  = hint: did you mean `text_size`?

3 errors, 1 warning
```

---

## 15. JSON Schema and editor support

`styles/level-style.schema.json` is a JSON Schema (draft-07) generated from the Rust model, with the descriptions,
defaults and ranges from this document. Point a style at it for autocomplete, hover docs and validation:

```jsonc
{ "$schema": "../styles/level-style.schema.json", "version": 1, "layers": [] }
```

The schema checks structure, keys, JSON types, keywords and ranges. Expressions are only checked by Level itself, so
always load a style once (the viewer hot-reloads and prints diagnostics) before shipping it.

---

## 16. About this document

The `level-style` tests extract the fenced blocks of this file and check them, so the examples can't drift from the
implementation:

| Block | Check |
|---|---|
| ` ```jsonc ` | A complete style: loads with no errors or warnings. |
| ` ```jsonc reference ` | The reference style below: loads cleanly, and is the base for `layer` and `source` blocks. |
| ` ```jsonc layer ` | One layer: `add_layer_json` accepts it on the reference style, with no warnings. |
| ` ```jsonc source ` | One source: `add_source_json` accepts it, with no warnings. |
| ` ```jsonc invalid ` | A style that must fail to load. A ` ```text ` block right after it must match the report exactly. |
| ` ```json sample-feature ` | The context for `expr` blocks. |
| ` ```expr ` | Each line compiles, and evaluates to the value after `//` (itself written as an expression). |
| ` ```expr invalid ` | Each line fails to compile with a message containing the text after `// error:`. |

The property tables in §8 are checked against the implementation's property list: names, defaults, kinds and the
Expressions column.

The reference style:

```jsonc reference
{
  "version": 1,
  "name": "Reference",
  "sources": {
    "base": { "type": "vector", "tilejson": "https://tiles.openfreemap.org/planet" },
    "places": { "type": "geojson", "data": "https://example.com/places.geojson", "cluster": true }
  },
  "fonts": {
    "regular": ["Noto Sans Regular"],
    "medium": ["Familjen Grotesk Medium", "Noto Sans Medium"]
  },
  "colors": {
    "land": "#f3f3f1",
    "water": "#cdd1d6",
    "park": "#dcead0",
    "road": "#ffffff",
    "casing": "#d3d3d3",
    "label": "#333333",
    "halo": "@land",
    "accent": "#e8590c"
  },
  "themes": {
    "dark": { "land": "#111111", "water": "#1a1d21", "park": "#1b261b", "road": "#262626", "casing": "#1e1e1e",
              "label": "#dddddd" }
  },
  "layers": [
    { "id": "land", "type": "background", "color": "@land" }
  ]
}
```
