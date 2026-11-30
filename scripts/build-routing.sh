#!/usr/bin/env bash
# Cuts the OpenStreetMap extract to the pilot region for the routing engine (Valhalla, ADR-0006):
# every path, track and road, so hikers can plan their own routes ("design your own route").
#
# Usage:  scripts/build-routing.sh          pilot region (BBOX), ~1 min
#         scripts/build-routing.sh test     small area around Pania della Croce (TEST_BBOX)
# Output: out/routing/pilot.osm.pbf  the cut extract (ODbL). The backend's `routing` service
#         (aret-backend compose.yaml) builds its routing graph from this file on first start.
# Needs:  data/sources/italy.osm.pbf (scripts/build-pilot.sh downloads it) and osmium
#         (`brew install osmium-tool`); without osmium it runs Debian's osmium-tool in Docker.
#
# Valhalla can't build all of Italy in a laptop's Docker VM (it needs more memory than Colima's
# default 4 GB); the pilot region builds in a few minutes.
set -euo pipefail
cd "$(dirname "$0")/.."
source config/pilot-region.env

case "${1:-}" in
  "")   AREA="$BBOX" ;;
  test) AREA="$TEST_BBOX" ;;
  *)    echo "usage: $0 [test]"; exit 1 ;;
esac

INPUT="data/sources/${OSM_AREA}.osm.pbf"
[[ -f "$INPUT" ]] || { echo "$INPUT not found: run  scripts/build-pilot.sh  first (it downloads it)"; exit 1; }

echo "==> Routing extract for $AREA: out/routing/pilot.osm.pbf"
mkdir -p out/routing
rm -f out/routing/pilot.osm.pbf
# complete_ways: a way crossing the edge is kept whole, so no path ends in the middle of nowhere
args=(extract --bbox "$AREA" --strategy complete_ways --overwrite -o out/routing/pilot.osm.pbf "$INPUT")
if command -v osmium >/dev/null; then
  osmium "${args[@]}"
else
  # Needs ~2 GB of memory for the Italy extract: more than Colima's 4 GB VM has free while the
  # backend stack runs. On a Mac, prefer `brew install osmium-tool`.
  echo "    osmium not installed: using Debian's osmium-tool in Docker (needs ~2 GB free in the VM)"
  docker run --rm -e DEBIAN_FRONTEND=noninteractive -v "$PWD:/work" -w /work debian:trixie-slim sh -c \
    "apt-get update -qq && apt-get install -y -qq --no-install-recommends osmium-tool >/dev/null && osmium ${args[*]@Q}"
fi
echo "    $(du -h out/routing/pilot.osm.pbf | cut -f1), OSM data as in $INPUT"
