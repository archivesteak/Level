# Test fixtures

`openmaptiles/` holds real vector tiles of downtown Portland, OR (zoom 10–14), in the OpenMapTiles schema, exactly as
served by OpenFreeMap (gzip bytes). `scripts/fetch_fixtures.py` downloads them; `tilejson.json` records the build they
came from.

Map data © OpenStreetMap contributors (ODbL). Schema © OpenMapTiles (CC-BY 4.0). Tiles by OpenFreeMap.

`geojson/` holds made-up GeoJSON for the render tests, served as `fixture://geojson/<file>`. `clusters.geojson`: named
points, a group of 40 and a group of 12 points around Portland, and a MultiPoint of 1050 on a grid.
