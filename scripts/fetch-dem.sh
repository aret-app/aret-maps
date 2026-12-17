#!/usr/bin/env bash
# Downloads the TINITALY 1.1 elevation tiles (INGV, 10 m, CC BY 4.0) covering an area — aret-maps#5.
#
# Usage:  scripts/fetch-dem.sh          tiles for the pilot region (BBOX), 11 tiles, ~1.3 GB
#         scripts/fetch-dem.sh italy    all of Italy: the 193 tiles, ~19 GB unzipped
#         scripts/fetch-dem.sh test     tiles for the Pania test area (TEST_BBOX), 1 tile
# Output: data/dem/tinitaly/<tile>.tif (git-ignored). Tiles already there are kept: TINITALY
#         rarely changes, so this downloads each tile once.
#
# Only tiles INGV publishes are fetched (config/tinitaly-tiles.txt, from its download page on
# 2026-12-17; squares of only sea aren't published), so a failed download always fails the script.
#
# With DEM_MIRROR=<release tag> (CI), tiles come from that GitHub Release of this repository, a copy
# of INGV's zips, instead of INGV's server: all of Italy is ~15 GB a week. With DEM_MIRROR_UPLOAD=true
# a tile the copy lacks is downloaded from INGV and added to it (the release is made if missing).
#
# Credit required by the licence (also in the README and in routes.geojson):
#   Tarquini S. et al. (2023). TINITALY, a digital elevation model of Italy with a 10 meters cell
#   size (Version 1.1). INGV. https://doi.org/10.13127/tinitaly/1.1

set -euo pipefail
cd "$(dirname "$0")/.."
source config/pilot-region.env

PUBLISHED="config/tinitaly-tiles.txt"
case "${1:-}" in
  ""|pilot) tiles=$(cargo run --quiet --release --package route-catalogue -- dem-tiles "$BBOX" | grep -Fxf "$PUBLISHED") ;;
  test)    tiles=$(cargo run --quiet --release --package route-catalogue -- dem-tiles "$TEST_BBOX" | grep -Fxf "$PUBLISHED") ;;
  italy)   tiles=$(cat "$PUBLISHED") ;;
  *)       echo "usage: $0 [pilot|italy|test]"; exit 1 ;;
esac

BASE="https://tinitaly.pi.ingv.it/data_1.1"
USER_AGENT="${USER_AGENT:-aret-maps map build (+https://github.com/aret-app/aret-maps)}"
OUT="data/dem/tinitaly"
mkdir -p "$OUT"

echo "==> TINITALY tiles: $(echo "$tiles" | wc -l | tr -d ' ')${DEM_MIRROR:+ (copy: release $DEM_MIRROR)}"

for tile in $tiles; do
  if [[ -f "$OUT/$tile.tif" ]]; then
    echo "    $tile: already here"
    continue
  fi
  zip="$OUT/$tile.zip"
  if [[ -n "${DEM_MIRROR:-}" ]] && gh release download "$DEM_MIRROR" -p "$tile.zip" -O "$zip" 2>/dev/null; then
    from="copy"
  else
    status=$(curl -sL -A "$USER_AGENT" --retry 5 --retry-delay 30 --connect-timeout 30 \
      -o "$zip" -w '%{http_code}' "$BASE/$tile/$tile.zip" || echo 000)
    if [[ "$status" != 200 ]]; then
      rm -f "$zip"
      echo "!!  $tile: download failed (HTTP $status)" >&2
      exit 1
    fi
    from="INGV"
    if [[ -n "${DEM_MIRROR:-}" && "${DEM_MIRROR_UPLOAD:-}" == true ]]; then
      gh release view "$DEM_MIRROR" >/dev/null 2>&1 \
        || gh release create "$DEM_MIRROR" --latest=false --title "TINITALY 1.1 elevation tiles (copy)" \
             --notes "INGV's TINITALY 1.1 tiles, unchanged, for the map builds (scripts/fetch-dem.sh). CC BY 4.0: Tarquini S. et al. (2023). TINITALY, a digital elevation model of Italy with a 10 meters cell size (Version 1.1). INGV. https://doi.org/10.13127/tinitaly/1.1"
      gh release upload "$DEM_MIRROR" "$zip" --clobber
      from="INGV, added to the copy"
    fi
  fi
  unzip -q -o -j "$zip" "*.tif" -d "$OUT"
  rm -f "$zip"
  echo "    $tile: $(du -h "$OUT/$tile.tif" | cut -f1) ($from)"
done
echo "    total: $(du -sh "$OUT" | cut -f1)"
