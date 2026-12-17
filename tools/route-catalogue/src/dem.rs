//! Elevation from the TINITALY digital elevation model (INGV, 10 m, CC BY 4.0; aret-maps#5).
//!
//! TINITALY 1.1 comes as GeoTIFF tiles of 50 × 50 km in UTM zone 32 (EPSG:32632): uncompressed
//! 32-bit floats, metres above sea level, `-9999` where there is no data. This module reads exactly
//! that format (and refuses anything else) and samples it with bilinear interpolation, reading only
//! the few cells it needs from disk, so memory stays small however many tiles there are.

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use proj4rs::proj::Proj;

/// Citation TINITALY's licence (CC BY 4.0) asks for.
pub const CITATION: &str = "Tarquini S., Isola I., Favalli M., Battistini A., Dotta G. (2023). \
     TINITALY, a digital elevation model of Italy with a 10 meters cell size (Version 1.1). \
     Istituto Nazionale di Geofisica e Vulcanologia (INGV). https://doi.org/10.13127/tinitaly/1.1";

/// EPSG code of UTM zone 32 north on WGS 84, TINITALY's grid.
const EPSG_UTM_32N: u16 = 32632;

/// The elevation model could not be read.
#[must_use]
#[derive(Debug)]
pub struct DemError(pub String);

impl std::fmt::Display for DemError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DemError {}

/// One GeoTIFF tile: where it is, and where each row starts in the file.
struct Tile {
    path: PathBuf,
    file: File,
    width: usize,
    height: usize,
    /// UTM easting of the left edge and northing of the top edge, in metres.
    left: f64,
    top: f64,
    /// Cell size in metres (10 for TINITALY).
    cell: f64,
    nodata: f32,
    /// File offset of the first value of each strip, and rows per strip.
    strip_offsets: Vec<u64>,
    rows_per_strip: usize,
}

/// All tiles of a folder, plus the WGS 84 → UTM 32N conversion.
pub struct Dem {
    tiles: Vec<Tile>,
    /// The tiles overlapping each 50 km square ([`square`]): all of Italy is ~190 tiles, too many
    /// to try one by one for every pixel.
    squares: HashMap<(i64, i64), Vec<usize>>,
    geographic: Proj,
    utm: Proj,
}

/// The 50 km square of a UTM position.
fn square(easting: f64, northing: f64) -> (i64, i64) {
    (
        (easting / 50_000.0).floor() as i64,
        (northing / 50_000.0).floor() as i64,
    )
}

impl Dem {
    /// Opens every `.tif` in `folder` (searched recursively, as the tiles come one per subfolder).
    pub fn open(folder: &Path) -> Result<Self, DemError> {
        let mut paths = Vec::new();
        collect_tiffs(folder, &mut paths)?;
        paths.sort();
        if paths.is_empty() {
            return Err(DemError(format!(
                "no .tif tiles in {} (run scripts/fetch-dem.sh)",
                folder.display()
            )));
        }
        let tiles = paths
            .iter()
            .map(|path| Tile::open(path))
            .collect::<Result<Vec<Tile>, DemError>>()?;
        let mut squares: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
        for (index, tile) in tiles.iter().enumerate() {
            let (west, north) = square(tile.left, tile.top);
            let right = tile.left + tile.width as f64 * tile.cell;
            let bottom = tile.top - tile.height as f64 * tile.cell;
            let (east, south) = square(right, bottom);
            for x in west..=east {
                for y in south..=north {
                    squares.entry((x, y)).or_default().push(index);
                }
            }
        }
        let (geographic, utm) = projections()?;
        Ok(Self {
            tiles,
            squares,
            geographic,
            utm,
        })
    }

    /// Number of tiles.
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    /// Elevation in metres at a WGS 84 position, or `None` outside the tiles or on missing data.
    pub fn elevation(&self, (lon, lat): (f64, f64)) -> Option<f64> {
        let (easting, northing) = self.to_utm((lon, lat))?;
        self.at(easting, northing)
    }

    /// Elevation at a UTM 32N position, from the tiles of its 50 km square.
    fn at(&self, easting: f64, northing: f64) -> Option<f64> {
        self.squares
            .get(&square(easting, northing))?
            .iter()
            .find_map(|&index| self.tiles[index].sample(easting, northing))
    }

    /// WGS 84 longitude/latitude in degrees → UTM 32N easting/northing in metres.
    pub fn to_utm(&self, (lon, lat): (f64, f64)) -> Option<(f64, f64)> {
        let mut point = (lon.to_radians(), lat.to_radians());
        proj4rs::transform::transform(&self.geographic, &self.utm, &mut point).ok()?;
        Some(point)
    }

    /// The cells around UTM 32N `points`, read at once: one read per grid row instead of two per
    /// point, for a terrain tile's 262,144 pixels. Meant for small areas (a terrain tile covers
    /// ~700 × 700 cells, ~2 MB).
    pub fn window(&self, points: impl Iterator<Item = (f64, f64)>) -> Window<'_> {
        let (mut west, mut south) = (f64::INFINITY, f64::INFINITY);
        let (mut east, mut north) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (easting, northing) in points {
            (west, east) = (west.min(easting), east.max(easting));
            (south, north) = (south.min(northing), north.max(northing));
        }
        let mut blocks = HashMap::new();
        if west.is_finite() {
            let ((x0, y0), (x1, y1)) = (square(west, south), square(east, north));
            for x in x0..=x1 {
                for y in y0..=y1 {
                    for &index in self.squares.get(&(x, y)).into_iter().flatten() {
                        if !blocks.contains_key(&index)
                            && let Some(block) = self.tiles[index].block((west, south, east, north))
                        {
                            blocks.insert(index, block);
                        }
                    }
                }
            }
        }
        Window { dem: self, blocks }
    }
}

/// Cells of the elevation model read in advance by [`Dem::window`]; answers exactly as [`Dem`].
pub struct Window<'a> {
    dem: &'a Dem,
    /// Per tile index, the cells read from it.
    blocks: HashMap<usize, Block>,
}

impl Window<'_> {
    /// No cells: the area has no elevation model (sea, outside Italy).
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Elevation at a UTM 32N position, as [`Dem`] would give it; positions outside the cells read
    /// are read from the file.
    pub fn at(&self, easting: f64, northing: f64) -> Option<f64> {
        self.dem
            .squares
            .get(&square(easting, northing))?
            .iter()
            .find_map(|&index| {
                let tile = &self.dem.tiles[index];
                match self.blocks.get(&index) {
                    Some(block) => tile.sample_with(easting, northing, |row, column| {
                        block
                            .pair(row, column)
                            .map_or_else(|| tile.pair(row, column), |[a, b]| tile.valid_pair(a, b))
                    }),
                    None => tile.sample(easting, northing),
                }
            })
    }
}

/// A rectangle of one tile's cells.
struct Block {
    row: usize,
    column: usize,
    columns: usize,
    rows: usize,
    cells: Vec<f32>,
}

impl Block {
    /// Cells (`row`, `column`) and (`row`, `column` + 1) as stored, if inside the block.
    fn pair(&self, row: usize, column: usize) -> Option<[f32; 2]> {
        let (r, c) = (row.checked_sub(self.row)?, column.checked_sub(self.column)?);
        if r >= self.rows || c + 1 >= self.columns {
            return None;
        }
        let at = r * self.columns + c;
        Some([self.cells[at], self.cells[at + 1]])
    }
}

/// WGS 84 longitude/latitude and UTM 32N, TINITALY's grid.
fn projections() -> Result<(Proj, Proj), DemError> {
    let projection = |definition: &str| {
        Proj::from_proj_string(definition)
            .map_err(|error| DemError(format!("projection {definition}: {error:?}")))
    };
    Ok((
        projection("+proj=longlat +datum=WGS84 +no_defs")?,
        projection("+proj=utm +zone=32 +datum=WGS84 +units=m +no_defs")?,
    ))
}

/// Names of the TINITALY 1.1 tiles covering `area`, e.g. `w49060_s10`: the 50 km square of UTM
/// zone 32 starting 4,900 km north and 600 km east (`e41005_s10`: 4,100 km north, 1,050 km east;
/// `w41510_s10`: 4,150 km north, 1,000 km east).
/// Some names may not exist (sea-only squares).
pub fn tile_names(area: &crate::catalogue::BoundingBox) -> Result<Vec<String>, DemError> {
    let (geographic, utm) = projections()?;
    let mut names = std::collections::BTreeSet::new();
    // A grid of points every ~1 km over the area: a square of 50 km can't fall between them
    let steps = 200;
    for i in 0..=steps {
        for j in 0..=steps {
            let lon = area.west + (area.east - area.west) * f64::from(i) / f64::from(steps);
            let lat = area.south + (area.north - area.south) * f64::from(j) / f64::from(steps);
            let mut point = (lon.to_radians(), lat.to_radians());
            proj4rs::transform::transform(&geographic, &utm, &mut point)
                .map_err(|error| DemError(format!("projecting {lon},{lat}: {error:?}")))?;
            let north = (point.1 / 50_000.0).floor() as i64 * 5;
            let east = (point.0 / 50_000.0).floor() as i64 * 5;
            // INGV's names past 1,000 km east: `w…10` for the 1,000 km column (Etna: w41510), then
            // `e…05` for 1,050 km, `e…10` for 1,100 km… (config/tinitaly-tiles.txt)
            names.insert(match east {
                ..100 => format!("w{north:03}{east:02}_s10"),
                100 => format!("w{north:03}10_s10"),
                _ => format!("e{north:03}{:02}_s10", east - 100),
            });
        }
    }
    Ok(names.into_iter().collect())
}

fn collect_tiffs(folder: &Path, paths: &mut Vec<PathBuf>) -> Result<(), DemError> {
    let entries = std::fs::read_dir(folder)
        .map_err(|error| DemError(format!("{}: {error}", folder.display())))?;
    for entry in entries {
        let path = entry
            .map_err(|error| DemError(format!("{}: {error}", folder.display())))?
            .path();
        if path.is_dir() {
            collect_tiffs(&path, paths)?;
        } else if path.extension().is_some_and(|ext| ext == "tif") {
            paths.push(path);
        }
    }
    Ok(())
}

impl Tile {
    fn open(path: &Path) -> Result<Self, DemError> {
        let fail = |what: &str| DemError(format!("{}: {what}", path.display()));
        let file = File::open(path).map_err(|error| fail(&error.to_string()))?;
        let header = Header::read(&file).map_err(|what| fail(&what))?;

        // Only TINITALY's exact layout: anything else would be misread silently
        let width = header.number(256).ok_or_else(|| fail("no width"))? as usize;
        let height = header.number(257).ok_or_else(|| fail("no height"))? as usize;
        if header.number(258) != Some(32) || header.number(339) != Some(3) {
            return Err(fail("expected 32-bit float cells"));
        }
        if header.number(259) != Some(1) {
            return Err(fail("expected an uncompressed file"));
        }
        if header.number(277).unwrap_or(1) != 1 || header.number(284).unwrap_or(1) != 1 {
            return Err(fail("expected one band"));
        }
        if !header.geokeys().contains(&u64::from(EPSG_UTM_32N)) {
            return Err(fail("expected UTM zone 32N (EPSG:32632)"));
        }
        let scale = header.doubles(33550);
        let tiepoint = header.doubles(33922);
        let ([cell_x, cell_y, ..], [0.0, 0.0, _, left, top, ..]) =
            (scale.as_slice(), tiepoint.as_slice())
        else {
            return Err(fail("missing or unusual georeference"));
        };
        if (cell_x - cell_y).abs() > 1e-9 {
            return Err(fail("expected square cells"));
        }
        let strip_offsets = header.numbers(273);
        let rows_per_strip = header.number(278).unwrap_or(height as u64) as usize;
        if strip_offsets.len() != height.div_ceil(rows_per_strip) {
            return Err(fail("unexpected number of strips"));
        }
        let nodata: f32 = header
            .text(42113)
            .and_then(|text| text.trim_end_matches('\0').trim().parse().ok())
            .unwrap_or(-9999.0);
        Ok(Self {
            path: path.to_owned(),
            file,
            width,
            height,
            left: *left,
            top: *top,
            cell: *cell_x,
            nodata,
            strip_offsets,
            rows_per_strip,
        })
    }

    /// Bilinear interpolation between the four cell centres around the point, or `None` if the
    /// point isn't well inside this tile or a cell has no data.
    fn sample(&self, easting: f64, northing: f64) -> Option<f64> {
        self.sample_with(easting, northing, |row, column| self.pair(row, column))
    }

    /// [`Self::sample`] with the cells from `pair`.
    fn sample_with(
        &self,
        easting: f64,
        northing: f64,
        pair: impl Fn(usize, usize) -> Option<[f64; 2]>,
    ) -> Option<f64> {
        let x = (easting - self.left) / self.cell - 0.5;
        let y = (self.top - northing) / self.cell - 0.5;
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let (column, row) = (x.floor() as usize, y.floor() as usize);
        if column + 1 >= self.width || row + 1 >= self.height {
            return None;
        }
        let (dx, dy) = (x - column as f64, y - row as f64);
        let [a, b] = pair(row, column)?;
        let [c, d] = pair(row + 1, column)?;
        let top = a * (1.0 - dx) + b * dx;
        let bottom = c * (1.0 - dx) + d * dx;
        Some(top * (1.0 - dy) + bottom * dy)
    }

    /// Two neighbouring cells of a row, read straight from the file.
    fn pair(&self, row: usize, column: usize) -> Option<[f64; 2]> {
        let strip = self.strip_offsets[row / self.rows_per_strip];
        let offset = strip + (((row % self.rows_per_strip) * self.width + column) * 4) as u64;
        let mut bytes = [0u8; 8];
        if let Err(error) = self.file.read_exact_at(&mut bytes, offset) {
            eprintln!("{}: {error}", self.path.display());
            return None;
        }
        let first = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let second = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        self.valid_pair(first, second)
    }

    /// Two cells as elevations, or `None` if either has no data.
    fn valid_pair(&self, first: f32, second: f32) -> Option<[f64; 2]> {
        let valid =
            |value: f32| (value != self.nodata && value > -1000.0).then_some(f64::from(value));
        Some([valid(first)?, valid(second)?])
    }

    /// The cells bilinear sampling needs for positions in `(west, south, east, north)` (UTM),
    /// read one row at a time; `None` if the area misses this tile.
    fn block(&self, (west, south, east, north): (f64, f64, f64, f64)) -> Option<Block> {
        let column_of = |easting: f64| ((easting - self.left) / self.cell - 0.5).floor();
        let row_of = |northing: f64| ((self.top - northing) / self.cell - 0.5).floor();
        let last = |n: usize| n as f64 - 1.0;
        let first_column = column_of(west).max(0.0);
        let last_column = (column_of(east) + 1.0).min(last(self.width));
        let first_row = row_of(north).max(0.0);
        let last_row = (row_of(south) + 1.0).min(last(self.height));
        if first_column > last_column || first_row > last_row {
            return None;
        }
        let (column, row) = (first_column as usize, first_row as usize);
        let columns = last_column as usize - column + 1;
        let rows = last_row as usize - row + 1;
        let mut cells = vec![0f32; rows * columns];
        let mut bytes = vec![0u8; columns * 4];
        for (r, out) in cells.chunks_mut(columns).enumerate() {
            let at = row + r;
            let strip = self.strip_offsets[at / self.rows_per_strip];
            let offset = strip + (((at % self.rows_per_strip) * self.width + column) * 4) as u64;
            if let Err(error) = self.file.read_exact_at(&mut bytes, offset) {
                eprintln!("{}: {error}", self.path.display());
                return None;
            }
            for (cell, value) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *cell = f32::from_le_bytes(*value);
            }
        }
        Some(Block {
            row,
            column,
            columns,
            rows,
            cells,
        })
    }
}

/// The tags of a little-endian classic TIFF's first image.
struct Header {
    entries: Vec<(u16, Value)>,
}

enum Value {
    Numbers(Vec<u64>),
    Doubles(Vec<f64>),
    Text(String),
}

impl Header {
    fn read(file: &File) -> Result<Self, String> {
        let read = |offset: u64, length: usize| -> Result<Vec<u8>, String> {
            let mut buffer = vec![0u8; length];
            file.read_exact_at(&mut buffer, offset)
                .map_err(|error| format!("reading the header: {error}"))?;
            Ok(buffer)
        };
        let head = read(0, 8)?;
        if &head[..4] != b"II\x2a\x00" {
            return Err("expected a little-endian classic TIFF".to_owned());
        }
        let ifd = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        let count_bytes = read(ifd, 2)?;
        let count = usize::from(u16::from_le_bytes([count_bytes[0], count_bytes[1]]));
        let raw = read(ifd + 2, count * 12)?;

        let mut entries = Vec::with_capacity(count);
        for entry in raw.as_chunks::<12>().0 {
            let tag = u16::from_le_bytes([entry[0], entry[1]]);
            let kind = u16::from_le_bytes([entry[2], entry[3]]);
            let n = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]) as usize;
            let unit = match kind {
                1 | 2 => 1,
                3 => 2,
                4 => 4,
                12 => 8,
                _ => continue, // types we never need
            };
            let data = if unit * n <= 4 {
                entry[8..8 + unit * n].to_vec()
            } else {
                let at = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
                read(u64::from(at), unit * n)?
            };
            let value = match kind {
                2 => Value::Text(String::from_utf8_lossy(&data).into_owned()),
                3 => Value::Numbers(
                    data.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| u64::from(u16::from_le_bytes(*b)))
                        .collect(),
                ),
                4 => Value::Numbers(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| u64::from(u32::from_le_bytes(*b)))
                        .collect(),
                ),
                12 => Value::Doubles(
                    data.as_chunks::<8>()
                        .0
                        .iter()
                        .map(|b| f64::from_le_bytes(*b))
                        .collect(),
                ),
                _ => Value::Numbers(data.iter().map(|&byte| u64::from(byte)).collect()),
            };
            entries.push((tag, value));
        }
        Ok(Self { entries })
    }

    fn get(&self, tag: u16) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, value)| value)
    }

    fn numbers(&self, tag: u16) -> Vec<u64> {
        match self.get(tag) {
            Some(Value::Numbers(values)) => values.clone(),
            _ => Vec::new(),
        }
    }

    fn number(&self, tag: u16) -> Option<u64> {
        self.numbers(tag).first().copied()
    }

    fn doubles(&self, tag: u16) -> Vec<f64> {
        match self.get(tag) {
            Some(Value::Doubles(values)) => values.clone(),
            _ => Vec::new(),
        }
    }

    fn text(&self, tag: u16) -> Option<&str> {
        match self.get(tag) {
            Some(Value::Text(text)) => Some(text),
            _ => None,
        }
    }

    /// The GeoKey directory (tag 34735) as plain numbers.
    fn geokeys(&self) -> Vec<u64> {
        self.numbers(34735)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::catalogue::BoundingBox;

    /// Writes a tiny TINITALY-like tile: `width` × `height` cells of 10 m whose top-left corner is
    /// at (`left`, `top`) in UTM 32N, with `value(column, row)` as elevation.
    pub fn write_tile(
        path: &Path,
        (width, height): (usize, usize),
        (left, top): (f64, f64),
        value: impl Fn(usize, usize) -> f32,
    ) {
        let data_offset = 8u32;
        let data_len = (width * height * 4) as u32;
        let mut extra: Vec<u8> = Vec::new(); // out-of-line tag values, after the image data
        let extra_base = data_offset + data_len;
        let mut entries: Vec<[u8; 12]> = Vec::new();
        let mut entry = |tag: u16, kind: u16, count: u32, inline: Option<u32>, payload: &[u8]| {
            let mut bytes = [0u8; 12];
            bytes[0..2].copy_from_slice(&tag.to_le_bytes());
            bytes[2..4].copy_from_slice(&kind.to_le_bytes());
            bytes[4..8].copy_from_slice(&count.to_le_bytes());
            let field = inline.unwrap_or_else(|| {
                let at = extra_base + extra.len() as u32;
                extra.extend_from_slice(payload);
                at
            });
            bytes[8..12].copy_from_slice(&field.to_le_bytes());
            entries.push(bytes);
        };
        let strips: Vec<u8> = (0..height)
            .flat_map(|row| (data_offset + (row * width * 4) as u32).to_le_bytes())
            .collect();
        let doubles = |values: &[f64]| {
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let shorts = |values: &[u16]| {
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        entry(256, 4, 1, Some(width as u32), &[]);
        entry(257, 4, 1, Some(height as u32), &[]);
        entry(258, 3, 1, Some(32), &[]);
        entry(259, 3, 1, Some(1), &[]);
        entry(273, 4, height as u32, None, &strips);
        entry(277, 3, 1, Some(1), &[]);
        entry(278, 4, 1, Some(1), &[]);
        entry(339, 3, 1, Some(3), &[]);
        entry(33550, 12, 3, None, &doubles(&[10.0, 10.0, 0.0]));
        entry(
            33922,
            12,
            6,
            None,
            &doubles(&[0.0, 0.0, 0.0, left, top, 0.0]),
        );
        entry(34735, 3, 8, None, &shorts(&[1, 1, 0, 1, 3072, 0, 1, 32632]));
        entry(42113, 2, 6, None, b"-9999\0");

        let ifd_offset = extra_base + extra.len() as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"II\x2a\x00");
        bytes.extend_from_slice(&ifd_offset.to_le_bytes());
        for row in 0..height {
            for column in 0..width {
                bytes.extend_from_slice(&value(column, row).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&extra);
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for entry in &entries {
            bytes.extend_from_slice(entry);
        }
        bytes.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(path, bytes).expect("write test tile");
    }

    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("route-catalogue-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("temp folder");
        folder
    }

    #[test]
    fn projects_to_utm_32n() {
        let folder = temp_folder("utm");
        write_tile(&folder.join("t.tif"), (2, 2), (0.0, 0.0), |_, _| 0.0);
        let dem = Dem::open(&folder).expect("open");
        // On the zone's central meridian (9° E) at 45° N: easting 500 km, northing = 0.9996 × the
        // WGS 84 meridian arc to 45° (4,984,944.378 m)
        let (easting, northing) = dem.to_utm((9.0, 45.0)).expect("projects");
        assert!((easting - 500_000.0).abs() < 0.001, "easting {easting}");
        assert!(
            (northing - 4_982_950.400).abs() < 0.01,
            "northing {northing}"
        );
        // East of the meridian: easting grows, and stays in the zone's range
        let (east, _) = dem.to_utm((10.33, 44.03)).expect("projects");
        assert!((600_000.0..620_000.0).contains(&east), "easting {east}");
    }

    #[test]
    fn interpolates_between_cell_centres() {
        let folder = temp_folder("bilinear");
        // Elevation = 100 + 2 × column + 3 × row, a plane: bilinear interpolation must be exact
        write_tile(
            &folder.join("t.tif"),
            (5, 5),
            (600_000.0, 4_900_050.0),
            |c, r| 100.0 + 2.0 * c as f32 + 3.0 * r as f32,
        );
        let dem = Dem::open(&folder).expect("open");
        let tile = &dem.tiles[0];
        // Centre of cell (1, 1) is 15 m right of and 15 m below the corner
        assert_eq!(tile.sample(600_015.0, 4_900_035.0), Some(105.0));
        // Halfway between cells (1, 1) and (2, 2)
        let between = tile.sample(600_020.0, 4_900_030.0).expect("inside");
        assert!((between - 107.5).abs() < 1e-9, "{between}");
        // Outside, or too close to the edge for four neighbours
        assert_eq!(tile.sample(599_000.0, 4_900_000.0), None);
        assert_eq!(tile.sample(600_049.0, 4_900_001.0), None);
    }

    #[test]
    fn finds_a_tile_across_a_square_edge() {
        let folder = temp_folder("squares");
        // Crosses the 650 km line, as TINITALY's tiles overlap their neighbours by a few cells
        write_tile(
            &folder.join("t.tif"),
            (4, 4),
            (649_980.0, 4_900_040.0),
            |_, _| 70.0,
        );
        let dem = Dem::open(&folder).expect("open");
        assert_eq!(dem.at(649_995.0, 4_900_015.0), Some(70.0));
        assert_eq!(dem.at(650_005.0, 4_900_015.0), Some(70.0));
        assert_eq!(
            dem.at(700_005.0, 4_900_015.0),
            None,
            "no tile in that square"
        );
    }

    #[test]
    fn names_eastern_tiles_e() {
        // Lecce, ~1,290 km east in zone 32; Pania della Croce, ~600 km
        let lecce = BoundingBox {
            west: 18.16,
            south: 40.34,
            east: 18.17,
            north: 40.35,
        };
        assert_eq!(tile_names(&lecce).expect("names"), ["e45025_s10"]);
        let etna = BoundingBox {
            west: 14.99,
            south: 37.74,
            east: 15.0,
            north: 37.75,
        };
        assert_eq!(tile_names(&etna).expect("names"), ["w41510_s10"]);
        let pania = BoundingBox {
            west: 10.32,
            south: 44.03,
            east: 10.33,
            north: 44.04,
        };
        assert_eq!(tile_names(&pania).expect("names"), ["w48560_s10"]);
    }

    #[test]
    fn a_window_answers_as_the_files() {
        let folder = temp_folder("window");
        // Two tiles side by side with a gap of no data, uneven heights
        let height = |c: usize, r: usize| {
            if (c, r) == (3, 4) {
                -9999.0
            } else {
                (c * 7 + r * 13 % 5) as f32
            }
        };
        write_tile(
            &folder.join("a.tif"),
            (10, 10),
            (649_950.0, 4_900_100.0),
            height,
        );
        write_tile(
            &folder.join("b.tif"),
            (10, 10),
            (650_050.0, 4_900_100.0),
            height,
        );
        let dem = Dem::open(&folder).expect("open");
        // Positions over both tiles, their edges and beyond, every 3.7 m
        let points: Vec<(f64, f64)> = (0..60)
            .flat_map(|i| {
                (0..30).map(move |j| {
                    (
                        649_940.0 + 3.7 * f64::from(i),
                        4_900_000.0 + 3.7 * f64::from(j),
                    )
                })
            })
            .collect();
        // A window over part of them: inside it from memory, outside from the files, all the same
        let window = dem.window(points[..900].iter().copied());
        assert!(!window.is_empty());
        for &(easting, northing) in &points {
            assert_eq!(
                window.at(easting, northing),
                dem.at(easting, northing),
                "{easting} {northing}"
            );
        }
        assert!(
            dem.window([(800_000.0, 4_900_000.0)].into_iter())
                .is_empty(),
            "no tile there"
        );
    }

    #[test]
    fn missing_data_gives_none() {
        let folder = temp_folder("nodata");
        write_tile(
            &folder.join("t.tif"),
            (3, 3),
            (600_000.0, 4_900_030.0),
            |c, r| {
                if (c, r) == (1, 1) { -9999.0 } else { 50.0 }
            },
        );
        let dem = Dem::open(&folder).expect("open");
        assert_eq!(dem.tiles[0].sample(600_010.0, 4_900_020.0), None);
    }

    #[test]
    fn refuses_other_formats() {
        let folder = temp_folder("refuse");
        std::fs::write(folder.join("bad.tif"), b"MM\x00\x2a not a tinitaly tile").expect("write");
        let Err(error) = Dem::open(&folder) else {
            panic!("a big-endian file must be refused");
        };
        assert!(error.0.contains("little-endian"), "{}", error.0);
        let Err(error) = Dem::open(&temp_folder("empty")) else {
            panic!("an empty folder must be refused");
        };
        assert!(error.0.contains("fetch-dem.sh"), "{}", error.0);
    }
}
