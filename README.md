# aret-maps
Builds Aret's map data from OpenStreetMap and TINITALY, on GitHub Actions, and publishes it as GitHub
Releases that the servers download (aret-infra `server/fetch-maps.sh`; nothing is built on a server).
The backend's places-svc serves the tiles to the app, behind the login. Design:
[aret-docs/docs/design.md](https://github.com/aret-app/aret-docs/blob/main/docs/design.md).

| Release | Built | Files |
|---|---|---|
| `italy-YYYY-MM-DD-HHMM` | 1st of every month ([`build-italy.yml`](.github/workflows/build-italy.yml), [`config/italy.env`](config/italy.env)) | `italy.pmtiles` basemap (Planetiler, OpenMapTiles schema, z0–14); `valhalla_tiles.tar` routing graph and the `admins.sqlite` it was built with |
| `routes-YYYY-MM-DD-HHMM` | every Monday, all of Italy ([`publish-routes.yml`](.github/workflows/publish-routes.yml), [`config/italy.env`](config/italy.env)) | `routes.pmtiles` route tiles (layer `routes`, z9–14); `routes.geojson.gz`, `places.geojson.gz`, `version.json`: the catalogue places-svc loads |
| `terrain-YYYY-MM-DD-HHMM` | by hand, when the terrain code or TINITALY changes ([`publish-terrain.yml`](.github/workflows/publish-terrain.yml)) | `terrain.pmtiles` Terrain-RGB relief (512 px, z5–12; no tiles over the sea), also the elevation of planned routes |

Every release has `SHA256SUMS`. Files over GitHub's 2 GiB limit come in parts: `cat name.part-* > name`.
Manual runs: Actions → the workflow → *Run workflow* (untick **publish** for a dry run). Pull requests
touching a build get a dry run on the cached extract of the latest weekly build (routes: the pilot region,
[`config/pilot-region.env`](config/pilot-region.env)). `tinitaly-1.1` is an unchanged copy of INGV's
elevation tiles that the weekly build downloads instead of INGV's server.

## Building on a laptop
Needs Rust ([rustup](https://rustup.rs), version pinned in `rust-toolchain.toml`), `brew install tippecanoe`
and `jq`. `data/` and `out/` are git-ignored.
```bash
scripts/fetch-sources.sh                                  # the Italy extract, ~2 GB
scripts/fetch-dem.sh test && scripts/build-routes.sh test # ~30 routes around Pania della Croce
scripts/build-terrain.sh test                             # out/terrain.pmtiles
scripts/fetch-dem.sh && scripts/build-routes.sh           # the whole pilot region
scripts/fetch-dem.sh italy && scripts/build-routes.sh italy # all of Italy: ~8 GB of elevation tiles to download
```
`build-routes.sh` writes `out/routes.pmtiles`, `out/catalogue/` and, for review, `out/routes/report.md`
(complete/incomplete counts, incomplete CAI routes with OpenStreetMap links, elevation checks). Drag a
`.pmtiles` file onto [pmtiles.io](https://pmtiles.io) to look at it.

Checks before a pull request (CI runs the same, through aret-infra's `rust-ci.yml`):
```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo deny check
```

## Route catalogue rules
[`tools/route-catalogue`](tools/route-catalogue/src/main.rs) keeps every `type=route` + `route=hiking`
relation touching the area and joins each route's ways into lines.

- **Gaps are never bridged.** A route whose ways don't all connect keeps its pieces and is
  `complete: false`; fix it in OpenStreetMap and the next build picks it up.
- **Difficulty only from tags** (`cai_scale`, then `sac_scale`), otherwise `"unknown"`. **Names are never
  invented**: many CAI routes only have a `ref`.
- **Places** (`places.geojson.gz`): peaks, passes, huts, trailheads, settlements. **No springs or
  drinking water**: Aret can't vouch that a source exists or is safe. Each place has its `comune`,
  `province`, `province_code` and `region` (absent when unknown), from the Italian
  `boundary=administrative` relations with `ref:ISTAT` (levels 8, 6, 4; code from `ISO3166-2`), so
  same-named places can be told apart. Valle d'Aosta has no province; places abroad have none.
- **Elevation** from TINITALY 1.1 (10 m, ground not treetops): profile every 10 m, smoothed over 30 m,
  changes counted from 3 m; calibrated against mapped `ascent` and `duration` tags (table in
  [`elevation.rs`](tools/route-catalogue/src/elevation.rs)). A one-line route starts at its lower end.
  **Walking time** DIN 33466 (4 km/h, 300 m/h up, 500 m/h down), only for complete single-line routes.
- **Safety:** the weekly build doesn't publish if it has more than 10% fewer routes than the latest release
  for the same area.

`route-catalogue trail-gaps <extract> <bbox> out/gaps` lists marked trails that are in no route relation
(the catalogue can't see them), with links to fix them in OpenStreetMap.

## Downloads
[`scripts/fetch-sources.sh`](scripts/fetch-sources.sh): the extract from Geofabrik with retries and an MD5
check, OpenStreetMap France if Geofabrik refuses; with `--basemap`, Planetiler's sea polygons and Natural
Earth (cached a month). [`scripts/fetch-dem.sh`](scripts/fetch-dem.sh): the TINITALY tiles the area
needs among those INGV publishes ([`config/tinitaly-tiles.txt`](config/tinitaly-tiles.txt)), once; in CI
from the `tinitaly-1.1` release. Every download names this project in its User-Agent.

## Licences and credits
- Code: BSD-3-Clause.
- Basemap, routes, places: © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright), ODbL.
  The basemap also needs "© OpenMapTiles" on every map.
- Relief and elevation: TINITALY 1.1, INGV, CC BY 4.0. Tarquini S., Isola I., Favalli M., Battistini A.,
  Dotta G. (2023). https://doi.org/10.13127/tinitaly/1.1
