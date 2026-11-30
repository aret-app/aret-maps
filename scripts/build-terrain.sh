#!/usr/bin/env bash
# Builds the terrain tiles for the hillshade: TINITALY elevation as Terrain-RGB PNG tiles.
#
# Usage:  scripts/build-terrain.sh          whole pilot region (BBOX), ~630 tiles, ~2 min
#         scripts/build-terrain.sh test     small area around Pania della Croce (TEST_BBOX)
# Output: out/terrain/{z}/{x}/{y}.png  512 × 512 px, zoom 5–12, Terrain-RGB ("mapbox" encoding);
#         published at https://aret-tiles.pages.dev/terrain/{z}/{x}/{y}.png
# Needs:  the elevation tiles from scripts/fetch-dem.sh (same "test" argument), Rust (rustup).
#
# MapLibre source (web and iOS), drawn as a "hillshade" layer, or as 3D terrain:
#   "terrain": { "type": "raster-dem", "tiles": ["https://aret-tiles.pages.dev/terrain/{z}/{x}/{y}.png"],
#                "tileSize": 512, "encoding": "mapbox", "minzoom": 5, "maxzoom": 12 }
# Credit (CC BY 4.0): elevation TINITALY/INGV, https://doi.org/10.13127/tinitaly/1.1
set -euo pipefail
cd "$(dirname "$0")/.."
source config/pilot-region.env

case "${1:-}" in
  "")   AREA="$BBOX" ;;
  test) AREA="$TEST_BBOX" ;;
  *)    echo "usage: $0 [test]"; exit 1 ;;
esac

DEM="data/dem/tinitaly"
[[ -n "$(ls "$DEM"/*.tif 2>/dev/null)" ]] || { echo "no elevation tiles in $DEM: run  scripts/fetch-dem.sh ${1:-}  first"; exit 1; }

echo "==> Terrain tiles: out/terrain/ (Terrain-RGB, for the hillshade)"
rm -rf out/terrain
cargo run --quiet --release --package route-catalogue -- terrain-tiles "$DEM" "$AREA" out/terrain
echo "    tiles: $(find out/terrain -name '*.png' | wc -l | tr -d ' ')   total size: $(du -sh out/terrain | cut -f1)"
