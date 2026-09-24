"""Download the test tiles in fixtures/openmaptiles: downtown Portland, OR, zoom 10-14, from OpenFreeMap.

Tiles are stored exactly as served (gzip bytes, `{z}/{x}/{y}.pbf.gz`) next to the TileJSON they came from, so tests
and the viewer can run offline against real data. Re-run to refresh them:  python scripts/fetch_fixtures.py
"""
import gzip
import json
import math
import urllib.request
from pathlib import Path

TILEJSON_URL = "https://tiles.openfreemap.org/planet"
# West, south, east, north: downtown Portland and both river banks.
BBOX = (-122.715, 45.500, -122.645, 45.540)
ZOOMS = range(10, 15)
OUT = Path(__file__).resolve().parent.parent / "fixtures" / "openmaptiles"
HEADERS = {"User-Agent": "level-fixtures", "Accept-Encoding": "gzip"}
GZIP_MAGIC = bytes([0x1F, 0x8B])


def tile_xy(lng: float, lat: float, z: int) -> tuple[int, int]:
    n = 2**z
    x = int((lng + 180.0) / 360.0 * n)
    y = int((1.0 - math.asinh(math.tan(math.radians(lat))) / math.pi) / 2.0 * n)
    return x, y


def get(url: str) -> bytes:
    with urllib.request.urlopen(urllib.request.Request(url, headers=HEADERS), timeout=30) as response:
        return response.read()


def main() -> None:
    raw = get(TILEJSON_URL)
    tilejson = json.loads(gzip.decompress(raw) if raw[:2] == GZIP_MAGIC else raw)
    template = tilejson["tiles"][0]
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "tilejson.json").write_text(json.dumps(tilejson, indent=2) + "\n", encoding="utf-8")

    total = 0
    count = 0
    for z in ZOOMS:
        x0, y0 = tile_xy(BBOX[0], BBOX[3], z)
        x1, y1 = tile_xy(BBOX[2], BBOX[1], z)
        for x in range(x0, x1 + 1):
            for y in range(y0, y1 + 1):
                body = get(template.format(z=z, x=x, y=y))
                if body[:2] != GZIP_MAGIC:
                    raise SystemExit(f"{z}/{x}/{y}: expected a gzip body")
                path = OUT / str(z) / str(x) / f"{y}.pbf.gz"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(body)
                total += len(body)
                count += 1
    print(f"{count} tiles, {total / 1e6:.1f} MB (gzip) from {template}")


if __name__ == "__main__":
    main()
