#!/usr/bin/env bash
# Builds the terrain tiles for the hillshade and for the elevation of planned routes: TINITALY
# elevation (INGV, CC BY 4.0) as Terrain-RGB PNG tiles, 512 × 512 px, zoom 5–12, in one PMTiles file.
#
# Usage:  scripts/build-terrain.sh          whole pilot region (BBOX), ~630 tiles, ~2 min
#         scripts/build-terrain.sh test     small area around Pania della Croce (TEST_BBOX)
# Output: out/terrain.pmtiles
# Needs:  the elevation tiles from scripts/fetch-dem.sh (same "test" argument), Rust (rustup).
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

echo "==> Terrain tiles: out/terrain.pmtiles (Terrain-RGB)"
mkdir -p out
cargo run --quiet --release --package route-catalogue -- terrain-tiles "$DEM" "$AREA" out/terrain.pmtiles
echo "    size: $(du -h out/terrain.pmtiles | cut -f1)"
