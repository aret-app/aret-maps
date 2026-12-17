//! Terrain tiles for hillshading: TINITALY elevation as Terrain-RGB PNG tiles, the format MapLibre
//! reads for a `raster-dem` source (`"encoding": "mapbox"`). MapLibre draws the hillshade itself,
//! on the device, and can raise the map in 3D from the same tiles.
//!
//! ```text
//! route-catalogue terrain-tiles <elevation-tiles-dir> <west,south,east,north> <output.pmtiles>
//! ```
//!
//! One PMTiles file, which aret-backend's places-svc serves to the map and reads for the elevation
//! of planned routes.
//!
//! Tiles are 512 × 512 pixels, zoom 5–12: at zoom 12 one pixel is ~14 m, about TINITALY's 10 m
//! cells, and MapLibre enlarges zoom 12 for closer views. Zoom 12 is sampled from the model
//! (bilinear); each lower zoom averages the four tiles below it, so distant views stay smooth.
//! Where the model has no data (sea, outside Italy) the height is 0, and a tile with no data at all
//! isn't written: the map and places-svc treat a missing tile as no elevation.
//!
//! Encoding: `height = -10000 + (R × 65536 + G × 256 + B) × 0.1` metres.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Mutex;

use pmtiles::{PmTilesStreamWriter, PmTilesWriter, TileCoord, TileType};

use crate::catalogue::BoundingBox;
use crate::dem::Dem;

/// Pixels per tile side.
pub const TILE_SIZE: usize = 512;
/// Most detailed zoom built.
pub const MAX_ZOOM: u8 = 12;
/// Least detailed zoom built.
pub const MIN_ZOOM: u8 = 5;

/// Half a tile, kept from each tile to build its parent.
const HALF: usize = TILE_SIZE / 2;

/// Elevations of one tile, row by row from the north-west corner.
type Grid = Vec<f32>;
/// What a worker returns: each written zoom-12 tile's half-size grid, by (x, y).
type Halves = Result<Vec<((u32, u32), Grid)>, String>;
/// The output file, shared by the workers.
type Output = Mutex<PmTilesStreamWriter<BufWriter<File>>>;

/// Builds every tile of `area` from zoom [`MAX_ZOOM`] down to [`MIN_ZOOM`] into one PMTiles file at
/// `output`. Returns the number of tiles written.
pub fn build(
    dem: &Dem,
    area: &BoundingBox,
    output: &Path,
) -> Result<usize, Box<dyn std::error::Error>> {
    let started = std::time::Instant::now();
    let mut written = 0;
    let file: Output = Mutex::new(
        PmTilesWriter::new(TileType::Png)
            .min_zoom(MIN_ZOOM)
            .max_zoom(MAX_ZOOM)
            .bounds(area.west, area.south, area.east, area.north)
            .create(BufWriter::new(File::create(output)?))?,
    );
    let output = &file;

    // Zoom 12 from the model, in parallel
    let tiles = tiles_covering(area, MAX_ZOOM);
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    let chunk = tiles.len().div_ceil(threads).max(1);
    let mut halves: HashMap<(u32, u32), Grid> = HashMap::new();
    let results: Vec<Halves> = std::thread::scope(|scope| {
        let workers: Vec<_> = tiles
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .filter_map(|&(x, y)| {
                            let grid = sample(dem, MAX_ZOOM, x, y)?;
                            Some(
                                add_png(output, MAX_ZOOM, x, y, &grid)
                                    .map(|()| ((x, y), halve(&grid)))
                                    .map_err(|e| e.to_string()),
                            )
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|_| Err("a worker panicked".to_owned()))
            })
            .collect()
    });
    for result in results {
        for (key, half) in result? {
            halves.insert(key, half);
        }
    }
    written += halves.len();
    eprintln!(
        "  zoom {MAX_ZOOM}: {} tiles with elevation of {} ({:.0} s)",
        halves.len(),
        tiles.len(),
        started.elapsed().as_secs_f64()
    );

    // Each lower zoom from the four tiles below
    for zoom in (MIN_ZOOM..MAX_ZOOM).rev() {
        let mut parents: HashMap<(u32, u32), Grid> = HashMap::new();
        for (&(x, y), half) in &halves {
            let parent = parents
                .entry((x / 2, y / 2))
                .or_insert_with(|| vec![0.0; TILE_SIZE * TILE_SIZE]);
            let (left, top) = ((x % 2) as usize * HALF, (y % 2) as usize * HALF);
            for row in 0..HALF {
                let target = (top + row) * TILE_SIZE + left;
                parent[target..target + HALF].copy_from_slice(&half[row * HALF..(row + 1) * HALF]);
            }
        }
        for (&(x, y), grid) in &parents {
            add_png(output, zoom, x, y, grid)?;
        }
        written += parents.len();
        eprintln!("  zoom {zoom}: {} tiles", parents.len());
        halves = parents
            .into_iter()
            .map(|(key, grid)| (key, halve(&grid)))
            .collect();
    }
    file.into_inner()
        .map_err(|_| "a worker panicked while writing")?
        .finalize()?;
    Ok(written)
}

/// The (x, y) tiles of `zoom` that overlap `area`.
pub fn tiles_covering(area: &BoundingBox, zoom: u8) -> Vec<(u32, u32)> {
    let (x0, y0) = tile_of((area.west, area.north), zoom);
    let (x1, y1) = tile_of((area.east, area.south), zoom);
    (x0..=x1)
        .flat_map(|x| (y0..=y1).map(move |y| (x, y)))
        .collect()
}

/// The tile containing a point.
fn tile_of((lon, lat): (f64, f64), zoom: u8) -> (u32, u32) {
    let n = f64::from(1u32 << zoom);
    let x = ((lon + 180.0) / 360.0 * n).floor();
    let y = ((1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0 * n).floor();
    (x.clamp(0.0, n - 1.0) as u32, y.clamp(0.0, n - 1.0) as u32)
}

/// Longitude and latitude of a position inside a tile (`px`, `py` in pixels, may be fractional).
fn position(zoom: u8, x: u32, y: u32, px: f64, py: f64) -> (f64, f64) {
    let n = f64::from(1u32 << zoom);
    let size = TILE_SIZE as f64;
    let lon = (f64::from(x) + px / size) / n * 360.0 - 180.0;
    let merc_y = std::f64::consts::PI * (1.0 - 2.0 * (f64::from(y) + py / size) / n);
    (lon, merc_y.sinh().atan().to_degrees())
}

/// Elevations at the centre of every pixel of a tile, 0 where the model has none; `None` when it
/// has none anywhere in the tile.
fn sample(dem: &Dem, zoom: u8, x: u32, y: u32) -> Option<Grid> {
    let utm: Vec<Option<(f64, f64)>> = (0..TILE_SIZE * TILE_SIZE)
        .map(|i| {
            let (row, column) = (i / TILE_SIZE, i % TILE_SIZE);
            dem.to_utm(position(zoom, x, y, column as f64 + 0.5, row as f64 + 0.5))
        })
        .collect();
    // The model's cells under the tile, read at once (Dem::window)
    let window = dem.window(utm.iter().flatten().copied());
    if window.is_empty() {
        return None;
    }
    let mut any = false;
    let grid = utm
        .iter()
        .map(|point| {
            let height = point.and_then(|(easting, northing)| window.at(easting, northing));
            any |= height.is_some();
            height.unwrap_or(0.0) as f32
        })
        .collect();
    any.then_some(grid)
}

/// The tile at half size: each pixel the mean of 2 × 2.
fn halve(grid: &[f32]) -> Grid {
    let mut half = Vec::with_capacity(HALF * HALF);
    for row in 0..HALF {
        for column in 0..HALF {
            let at = |r: usize, c: usize| grid[(2 * row + r) * TILE_SIZE + 2 * column + c];
            half.push((at(0, 0) + at(0, 1) + at(1, 0) + at(1, 1)) / 4.0);
        }
    }
    half
}

/// Terrain-RGB colour of a height in metres (0.1 m steps).
pub fn encode(height: f32) -> [u8; 3] {
    let value = ((f64::from(height) + 10_000.0) * 10.0)
        .round()
        .clamp(0.0, 16_777_215.0) as u32;
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

/// Height in metres of a Terrain-RGB colour (the inverse of [`encode`]).
#[cfg(test)]
fn decode([r, g, b]: [u8; 3]) -> f64 {
    -10_000.0 + f64::from(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)) * 0.1
}

fn add_png(
    output: &Output,
    zoom: u8,
    x: u32,
    y: u32,
    grid: &[f32],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, TILE_SIZE as u32, TILE_SIZE as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header()?;
    let pixels: Vec<u8> = grid.iter().flat_map(|&height| encode(height)).collect();
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    output
        .lock()
        .map_err(|_| "a worker panicked while writing")?
        .add_tile(TileCoord::new(zoom, x, y)?, &png)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_heights_to_a_tenth_of_a_metre() {
        for height in [0.0_f32, 1859.3, -2.5, 4808.7] {
            let back = decode(encode(height));
            assert!(
                (back - f64::from(height)).abs() < 0.051,
                "{height} → {back}"
            );
        }
        assert_eq!(encode(0.0), [1, 134, 160], "MapLibre's sea level");
    }

    #[test]
    fn tiles_and_positions_agree() {
        // Pania della Croce
        let pania = (10.3229, 44.0317);
        let (x, y) = tile_of(pania, 12);
        assert_eq!((x, y), (2165, 1488));
        let (lon, lat) = position(12, x, y, 0.0, 0.0);
        let (lon2, lat2) = position(12, x, y, TILE_SIZE as f64, TILE_SIZE as f64);
        assert!(lon <= pania.0 && pania.0 <= lon2);
        assert!(lat2 <= pania.1 && pania.1 <= lat);
    }

    #[test]
    fn halving_averages_two_by_two() {
        let grid: Grid = (0..TILE_SIZE * TILE_SIZE)
            .map(|i| {
                if (i / TILE_SIZE).is_multiple_of(2) {
                    100.0
                } else {
                    300.0
                }
            })
            .collect();
        assert!(halve(&grid).iter().all(|&h| (h - 200.0).abs() < 1e-3));
    }
}
