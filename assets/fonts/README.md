# Built-in label fonts

Level's default label fonts: static **Noto Sans** Regular, Medium and Bold, subset for map labels. `level-text` embeds
them with `include_bytes!` (feature `builtin-fonts`, on by default) and registers them as `Noto Sans Regular`,
`Noto Sans Medium` and `Noto Sans Bold`.

| File | Size | Glyphs | Mapped code points |
|---|---|---|---|
| `NotoSans-Regular.ttf` | 199,764 B | 2,043 | 1,968 |
| `NotoSans-Medium.ttf` | 201,084 B | 2,043 | 1,968 |
| `NotoSans-Bold.ttf` | 201,560 B | 2,043 | 1,968 |

## Source

- Release: **Noto Sans v2.015** (2024-11-20), the latest release of
  [notofonts/latin-greek-cyrillic](https://github.com/notofonts/latin-greek-cyrillic/releases/tag/NotoSans-v2.015).
- Archive: <https://github.com/notofonts/latin-greek-cyrillic/releases/download/NotoSans-v2.015/NotoSans-v2.015.zip>
- Files used from the archive: `NotoSans/unhinted/ttf/NotoSans-{Regular,Medium,Bold}.ttf` (font revision 2.015).

SHA-256 of the unmodified source files:

```
f3961a9cde016d41a4879aecda1474d3a36d6bf54fa0e4643de029cc2248b0e8  NotoSans-Regular.ttf
220e74546aee1b9a17cd50025dd917a064d0224e653f562287446c2328e4160b  NotoSans-Medium.ttf
87cb2d84472a7d66da659ee47b6cdb9552326e8c128245231f191b6ac72529d9  NotoSans-Bold.ttf
```

## Subsetting

Made with fontTools 4.63.0 `pyftsubset`, once per weight:

```sh
pyftsubset NotoSans-Medium.ttf \
  --unicodes="U+0000-007F,U+0080-00FF,U+0100-017F,U+0180-024F,U+0250-02AF,U+02B9-02BF,U+02C6-02CC,U+02D0,\
U+02D8-02DD,U+0300-036F,U+0370-03FF,U+1F00-1FFF,U+0400-04FF,U+0500-052F,U+1C80-1C8F,U+2DE0-2DFF,U+A640-A69F,\
U+1E00-1EFF,U+2000-206F,U+20A0-20CF,U+2103,U+2105,U+2109,U+2113,U+2116,U+2117,U+211E,U+2120-2122,U+2126,U+212A,\
U+212B,U+212E,U+25CC" \
  --no-hinting --layout-features=kern,mark,mkmk,ccmp,locl,liga,calt --name-IDs='*' \
  --output-file=NotoSans-Medium.ttf
```

| Range | Blocks |
|---|---|
| U+0000–024F | Basic Latin, Latin-1 Supplement, Latin Extended-A and -B |
| U+0250–02AF | IPA Extensions (also the African Latin letters ɛ ɔ ŋ ɓ ɗ …) |
| U+0300–036F | Combining Diacritical Marks |
| U+0370–03FF, U+1F00–1FFF | Greek and Coptic, Greek Extended |
| U+0400–052F, U+1C80–1C8F, U+2DE0–2DFF, U+A640–A69F | Cyrillic, Cyrillic Supplement, Cyrillic Extended-A/B/C |
| U+1E00–1EFF | Latin Extended Additional (Vietnamese, transliteration) |
| U+2000–206F | General Punctuation |
| U+20A0–20CF | Currency Symbols |
| U+2103 … U+212E | Letterlike symbols used in labels: ℃ ℅ ℉ ℓ № ℗ ℞ ℠ ℡ ™ Ω K Å ℮ |
| U+02B9–02DD (selected) | Spacing modifiers used in place names and as spacing accents: ʹ ʺ ʻ ʼ ʽ ʾ ʿ ˆ ˇ ˈ ˉ ˊ ˋ ˌ ː ˘ ˙ ˚ ˛ ˜ ˝ |
| U+25CC | Dotted circle, the shaper's base for stray combining marks |

Two blocks are cut down to stay near 200 KB per weight: Letterlike Symbols keeps only the symbols above (the rest are
mathematical letters, 12 KB), and Spacing Modifier Letters keeps only the characters above (the rest are phonetic
superscripts, 10 KB). The Combining Diacritical Marks Supplement and Extended blocks are left out (9 KB); fonts added at
runtime can supply them.

- `--no-hinting`: glyphs are rendered as SDFs at 32 px per em, so TrueType instructions are never used.
- `--layout-features`: only the features the label shaper needs (kerning, mark positioning, composition, localised
  forms, ligatures and contextual alternates).
- `--name-IDs='*'`: keeps the typographic family and subfamily names (IDs 16 and 17) that `FontLibrary` uses to build
  names such as `Noto Sans Medium`, and the copyright and licence records.

## Licence

Noto Sans is licensed under the SIL Open Font License 1.1; see [`OFL.txt`](OFL.txt), copied unchanged from the release
archive. Subsetting is a modification permitted by the licence; the fonts keep their reserved-name-free family name
"Noto Sans".
