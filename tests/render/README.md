# Render tests

One folder per case: `case.json` (camera, size, theme, failing tiles, tolerance; see `crates/level/tests/render.rs`),
`style.jsonc` (or a built-in style named in `case.json`) and `expected.png`. Each case runs through the whole engine,
headless on WARP, with the OpenMapTiles fixtures of downtown Portland.

```sh
cargo test -p level --test render                # every case
cargo test -p level --test render -- dashes     # cases whose name contains "dashes"
cargo test -p level --test render -- --bless    # accept what the cases draw now
```

A failing case writes `actual.png` and `diff.png` (differing pixels red) under `target/tmp/render/<case>/`. Look at
every picture before blessing it: an expected image is only as right as the review it got.
