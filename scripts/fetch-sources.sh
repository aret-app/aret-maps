#!/usr/bin/env bash
# Downloads the build inputs into data/sources/: the Italy OpenStreetMap extract (config/pilot-region.env)
# and Planetiler's other inputs (sea polygons, Natural Earth, lake centre lines), each only if missing.
#
#   scripts/fetch-sources.sh                  a fresh extract (scheduled and manual builds)
#   scripts/fetch-sources.sh --reuse-extract  keep an extract already there (dry runs: a cache)
#
# With retries: Geofabrik and the other hosts are free services that sometimes refuse connections
# (GitHub runners share IP addresses with many other projects). Planetiler skips downloading files
# that already exist, so it never contacts them itself.
set -euo pipefail
cd "$(dirname "$0")/.."
source config/pilot-region.env
USER_AGENT="${USER_AGENT:-aret-maps build (+https://github.com/aret-app/aret-maps)}"
mkdir -p data/sources
fetch() { curl -fL -A "$USER_AGENT" --retry 5 --retry-all-errors --retry-delay 60 --connect-timeout 30 -o "$2" "$1"; }

# Italy extract. First Geofabrik, checked against its MD5 (tried again if the daily update lands
# between the two requests). If Geofabrik stays unreachable after the retries (it has refused GitHub
# runners for hours at a time), the same extract from OpenStreetMap France, which publishes no
# checksum: a truncated file fails in Planetiler, and the builds' own checks guard what gets published.
pbf="data/sources/${OSM_AREA}.osm.pbf"
from_geofabrik() {
  local attempt expected
  for attempt in 1 2 3; do
    expected=$(curl -fsSL -A "$USER_AGENT" --retry 5 --retry-all-errors --retry-delay 60 --connect-timeout 30 \
      "${OSM_DOWNLOAD_URL}.md5" | cut -d' ' -f1) || return 1
    fetch "$OSM_DOWNLOAD_URL" "$pbf" || return 1
    if echo "${expected}  ${pbf}" | md5sum --check --status; then return 0; fi
    echo "::warning::MD5 mismatch on attempt ${attempt}, downloading again"
  done
  return 1
}
if [[ "${1:-}" == --reuse-extract && -f "$pbf" ]]; then
  source_name="cache of the latest weekly build (dry run)"
elif from_geofabrik; then
  source_name="Geofabrik (MD5 ok)"
else
  echo "::warning::Geofabrik unreachable, using the OpenStreetMap France extract"
  rm -f "$pbf"
  fetch "$OSM_FALLBACK_URL" "$pbf"
  # A whole Italy extract is over 2 GB; anything far smaller is an error page or cut short
  if (( $(stat -c %s "$pbf") < 1000000000 )); then
    echo "::error::${pbf} is only $(du -h "$pbf" | cut -f1): not a complete extract"
    exit 1
  fi
  source_name="OpenStreetMap France (fallback)"
fi
echo "✓ ${pbf}: $(du -h "$pbf" | cut -f1) from ${source_name}"
if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
  echo "**OSM extract:** ${source_name}, $(du -h "$pbf" | cut -f1)" >> "$GITHUB_STEP_SUMMARY"
fi

# Planetiler 0.10.2's other inputs, only when missing (the workflows cache them for a month)
while read -r file url; do
  [[ -f "data/sources/$file" ]] || fetch "$url" "data/sources/$file"
done <<'LIST'
water-polygons-split-3857.zip https://osmdata.openstreetmap.de/download/water-polygons-split-3857.zip
natural_earth_vector.sqlite.zip https://naciscdn.org/naturalearth/packages/natural_earth_vector.sqlite.zip
lake_centerline.shp.zip https://github.com/acalcutt/osm-lakelines/releases/download/v12/lake_centerline.shp.zip
LIST
ls -lh data/sources
