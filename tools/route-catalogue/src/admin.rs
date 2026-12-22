//! Comune, province and region of each place, from OpenStreetMap's administrative boundaries, so
//! search results tell same-named places apart: "Monte Croce · Stazzema (LU), Toscana".
//!
//! Only Italy's areas are read: they are the `boundary=administrative` relations with a `ref:ISTAT`
//! tag (the extract also has French, Swiss and Austrian ones near the border, which have none).
//! Levels: 4 region, 6 province or metropolitan city, 8 comune. The province code is the
//! `ISO3166-2` tag (`IT-LU`), which every Italian province has, else a two-letter `short_name` or
//! `ref`. Valle d'Aosta has no province: its places get a comune and a region only.
//!
//! A place is inside an area when it is inside an odd number of the area's closed rings (outer and
//! inner rings need no roles: a hole is a ring inside a ring). A place on the border between two
//! areas gets the one with the lower relation id. Province and region are looked up once per
//! comune, from the first place found in it, so the large region outlines are scanned only a few
//! thousand times for all of Italy.

use std::collections::HashMap;

use geo::{BoundingRect, Coord, Intersects, LineString, MultiPolygon, Point, Polygon, Rect};

use crate::assemble::{self, Way};
use crate::osm::{NodePositions, WayNodes};

/// Side of the cells of the lookup grid, in degrees (~10 km: a comune spans a few).
const CELL_DEG: f64 = 0.1;

/// Administrative level of an Italian area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Region (`admin_level=4`).
    Region,
    /// Province, metropolitan city or free consortium (`admin_level=6`).
    Province,
    /// Comune (`admin_level=8`).
    Comune,
}

/// An Italian administrative boundary relation, as read from the file.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminRelation {
    /// OpenStreetMap relation id.
    pub id: i64,
    /// Region, province or comune.
    pub level: Level,
    /// `name:it`, else `name`.
    pub name: String,
    /// Two-letter code, for provinces that have one (`LU`).
    pub code: Option<String>,
    /// Member way ids (outer and inner alike).
    pub way_ids: Vec<i64>,
}

/// The relation as an [`AdminRelation`] if it is an Italian region, province or comune.
pub fn relation(id: i64, tags: &[(&str, &str)], way_ids: Vec<i64>) -> Option<AdminRelation> {
    let tag = |key: &str| {
        tags.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    };
    if tag("boundary") != Some("administrative") || tag("ref:ISTAT").is_none() {
        return None;
    }
    let level = match tag("admin_level")? {
        "4" => Level::Region,
        "6" => Level::Province,
        "8" => Level::Comune,
        _ => return None,
    };
    let two_letters = |code: &str| {
        (code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_uppercase()))
            .then(|| code.to_owned())
    };
    let code = match level {
        Level::Province => tag("ISO3166-2")
            .and_then(|iso| iso.strip_prefix("IT-"))
            .and_then(two_letters)
            .or_else(|| tag("short_name").and_then(two_letters))
            .or_else(|| tag("ref").and_then(two_letters)),
        _ => None,
    };
    Some(AdminRelation {
        id,
        level,
        name: tag("name:it").or(tag("name"))?.to_owned(),
        code,
        way_ids,
    })
}

/// Where a place is; each part absent when unknown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Location {
    /// Comune, e.g. `Stazzema`.
    pub comune: Option<String>,
    /// Province, e.g. `Lucca`.
    pub province: Option<String>,
    /// Province code, e.g. `LU`.
    pub province_code: Option<String>,
    /// Region, e.g. `Toscana`.
    pub region: Option<String>,
}

/// One area with its outline.
struct Area {
    relation: AdminRelation,
    /// Closed rings, each as a polygon without holes.
    rings: MultiPolygon,
    bounds: Rect,
}

impl Area {
    /// Inside an odd number of rings; on a ring counts as inside.
    fn contains(&self, point: Point) -> bool {
        self.bounds.intersects(&point)
            && self
                .rings
                .iter()
                .filter(|ring| ring.intersects(&point))
                .count()
                % 2
                == 1
    }
}

/// Italy's regions, provinces and comuni, for point lookups.
pub struct AdminAreas {
    /// Sorted by relation id, so a point on a border always gets the same area.
    areas: Vec<Area>,
    /// Areas whose bounds touch each grid cell, in `areas` order.
    cells: HashMap<(i64, i64), Vec<usize>>,
    /// Relations dropped because a member way is missing or no ring closes.
    pub broken: usize,
}

impl AdminAreas {
    /// The areas of `relations`, with their ways and nodes.
    pub fn new(relations: &[AdminRelation], ways: &WayNodes, nodes: &NodePositions) -> Self {
        let mut areas: Vec<Area> = Vec::new();
        let mut broken = 0;
        for relation in relations {
            match outline(relation, ways, nodes) {
                Some((rings, bounds)) => areas.push(Area {
                    relation: relation.clone(),
                    rings,
                    bounds,
                }),
                None => broken += 1,
            }
        }
        areas.sort_by_key(|area| area.relation.id);
        let mut cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
        for (index, area) in areas.iter().enumerate() {
            let (west, south) = cell(area.bounds.min().into());
            let (east, north) = cell(area.bounds.max().into());
            for x in west..=east {
                for y in south..=north {
                    cells.entry((x, y)).or_default().push(index);
                }
            }
        }
        Self {
            areas,
            cells,
            broken,
        }
    }

    /// Number of areas at `level`.
    pub fn count(&self, level: Level) -> usize {
        self.areas
            .iter()
            .filter(|area| area.relation.level == level)
            .count()
    }

    /// The area at `level` containing `position`, with its index.
    fn find(&self, level: Level, position: (f64, f64)) -> Option<(usize, &AdminRelation)> {
        let point = Point::from(position);
        self.cells
            .get(&cell(position))?
            .iter()
            .map(|&index| (index, &self.areas[index]))
            .find(|(_, area)| area.relation.level == level && area.contains(point))
            .map(|(index, area)| (index, &area.relation))
    }

    /// The location of each of `positions`, in order.
    pub fn locate(&self, positions: &[(f64, f64)]) -> Vec<Location> {
        // Province and region of each comune, from the first point found in it
        let mut above: HashMap<usize, (Option<&AdminRelation>, Option<&AdminRelation>)> =
            HashMap::new();
        positions
            .iter()
            .map(|&position| {
                let up = || {
                    (
                        self.find(Level::Province, position).map(|(_, area)| area),
                        self.find(Level::Region, position).map(|(_, area)| area),
                    )
                };
                let comune = self.find(Level::Comune, position);
                let (province, region) = match comune {
                    Some((index, _)) => *above.entry(index).or_insert_with(up),
                    None => up(),
                };
                Location {
                    comune: comune.map(|(_, area)| area.name.clone()),
                    province: province.map(|area| area.name.clone()),
                    province_code: province.and_then(|area| area.code.clone()),
                    region: region.map(|area| area.name.clone()),
                }
            })
            .collect()
    }
}

/// The grid cell of a (longitude, latitude) point.
fn cell((lon, lat): (f64, f64)) -> (i64, i64) {
    (
        (lon / CELL_DEG).floor() as i64,
        (lat / CELL_DEG).floor() as i64,
    )
}

/// The closed rings of `relation` and their bounds, if all its ways are in the file and at least
/// one ring closes.
fn outline(
    relation: &AdminRelation,
    ways: &WayNodes,
    nodes: &NodePositions,
) -> Option<(MultiPolygon, Rect)> {
    let members: Vec<Way> = relation
        .way_ids
        .iter()
        .map(|&id| {
            ways.get(&id).map(|refs| Way {
                id,
                nodes: refs.clone(),
            })
        })
        .collect::<Option<Vec<Way>>>()?;
    let rings: Vec<Polygon> = assemble::assemble(&members)
        .lines
        .into_iter()
        .filter(|line| line.len() >= 4 && line.first() == line.last())
        .map(|line| {
            line.iter()
                .map(|node| nodes.get(node).map(|&(x, y)| Coord { x, y }))
                .collect::<Option<Vec<Coord>>>()
                .map(|coords| Polygon::new(LineString::new(coords), Vec::new()))
        })
        .collect::<Option<Vec<Polygon>>>()?;
    let rings = MultiPolygon::new(rings);
    let bounds = rings.bounding_rect()?;
    Some((rings, bounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An area of one way whose id is the relation id.
    fn area(id: i64, level: Level, name: &str, code: Option<&str>) -> AdminRelation {
        AdminRelation {
            id,
            level,
            name: name.to_owned(),
            code: code.map(str::to_owned),
            way_ids: vec![id],
        }
    }

    /// Areas drawn as squares (west, south, east, north), each one closed way.
    fn areas(squares: &[(AdminRelation, [f64; 4])]) -> AdminAreas {
        let mut ways = WayNodes::new();
        let mut nodes = NodePositions::new();
        for (relation, [west, south, east, north]) in squares {
            let corners = [
                (*west, *south),
                (*east, *south),
                (*east, *north),
                (*west, *north),
            ];
            let refs: Vec<i64> = (0..4).map(|corner| relation.id * 10 + corner).collect();
            nodes.extend(refs.iter().copied().zip(corners));
            ways.insert(relation.id, [refs.clone(), vec![refs[0]]].concat());
        }
        let relations: Vec<AdminRelation> = squares.iter().map(|(area, _)| area.clone()).collect();
        AdminAreas::new(&relations, &ways, &nodes)
    }

    fn tuscany() -> AdminAreas {
        areas(&[
            (
                area(40, Level::Region, "Toscana", None),
                [10.0, 43.0, 11.0, 44.5],
            ),
            (
                area(6, Level::Province, "Lucca", Some("LU")),
                [10.0, 43.8, 10.6, 44.3],
            ),
            // Province without a code: still named
            (
                area(7, Level::Province, "Massa-Carrara", None),
                [10.0, 44.3, 10.6, 44.5],
            ),
            (
                area(82, Level::Comune, "Stazzema", None),
                [10.2, 43.95, 10.35, 44.05],
            ),
            (
                area(81, Level::Comune, "Seravezza", None),
                [10.2, 43.9, 10.35, 43.95],
            ),
        ])
    }

    fn located(areas: &AdminAreas, position: (f64, f64)) -> Location {
        areas.locate(&[position]).remove(0)
    }

    #[test]
    fn a_place_gets_its_comune_province_and_region() {
        assert_eq!(
            located(&tuscany(), (10.3, 44.0)),
            Location {
                comune: Some("Stazzema".to_owned()),
                province: Some("Lucca".to_owned()),
                province_code: Some("LU".to_owned()),
                region: Some("Toscana".to_owned()),
            }
        );
    }

    #[test]
    fn a_place_on_a_border_gets_the_lower_relation_id() {
        // Latitude 43.95 is the border of Stazzema (82) and Seravezza (81)
        let tuscany = tuscany();
        for _ in 0..3 {
            assert_eq!(
                located(&tuscany, (10.3, 43.95)).comune.as_deref(),
                Some("Seravezza")
            );
        }
    }

    #[test]
    fn outside_italy_nothing_is_known() {
        assert_eq!(located(&tuscany(), (7.0, 46.0)), Location::default());
    }

    #[test]
    fn missing_parts_stay_absent() {
        let tuscany = tuscany();
        // In a province without a code, outside every comune
        let location = located(&tuscany, (10.5, 44.4));
        assert_eq!(location.comune, None);
        assert_eq!(location.province.as_deref(), Some("Massa-Carrara"));
        assert_eq!(location.province_code, None);
        assert_eq!(location.region.as_deref(), Some("Toscana"));
        // In the region only
        let location = located(&tuscany, (10.8, 43.2));
        assert_eq!(
            (location.province, location.region.as_deref()),
            (None, Some("Toscana"))
        );
    }

    #[test]
    fn a_hole_is_outside() {
        // A comune with an enclave: the enclave's ring inside the outer ring
        let mut ways = WayNodes::new();
        let mut nodes = NodePositions::new();
        let square = |first: i64, [west, south, east, north]: [f64; 4]| {
            [(west, south), (east, south), (east, north), (west, north)]
                .into_iter()
                .enumerate()
                .map(move |(corner, position)| (first + corner as i64, position))
        };
        nodes.extend(square(1, [0.0, 0.0, 1.0, 1.0]));
        nodes.extend(square(11, [0.4, 0.4, 0.6, 0.6]));
        ways.insert(100, vec![1, 2, 3, 4, 1]);
        // The hole drawn as two ways
        ways.insert(101, vec![11, 12, 13]);
        ways.insert(102, vec![13, 14, 11]);
        let relation = AdminRelation {
            id: 1,
            level: Level::Comune,
            name: "Outer".to_owned(),
            code: None,
            way_ids: vec![100, 101, 102],
        };
        let areas = AdminAreas::new(&[relation], &ways, &nodes);
        assert_eq!(located(&areas, (0.2, 0.2)).comune.as_deref(), Some("Outer"));
        assert_eq!(located(&areas, (0.5, 0.5)).comune, None);
    }

    #[test]
    fn a_relation_with_a_missing_way_is_dropped() {
        let relation = AdminRelation {
            id: 1,
            level: Level::Region,
            name: "Toscana".to_owned(),
            code: None,
            way_ids: vec![404],
        };
        let areas = AdminAreas::new(&[relation], &WayNodes::new(), &NodePositions::new());
        assert_eq!(areas.broken, 1);
        assert_eq!(areas.count(Level::Region), 0);
    }

    #[test]
    fn reads_italian_areas_and_province_codes() {
        let province = |extra: &[(&'static str, &'static str)]| {
            let tags = [
                ("boundary", "administrative"),
                ("admin_level", "6"),
                ("ref:ISTAT", "046"),
                ("name", "Lucca"),
            ];
            relation(9, &[&tags[..], extra].concat(), Vec::new())
        };
        let code =
            |extra: &[(&'static str, &'static str)]| province(extra).and_then(|area| area.code);
        assert_eq!(code(&[("ISO3166-2", "IT-LU")]).as_deref(), Some("LU"));
        assert_eq!(code(&[("ref", "MI")]).as_deref(), Some("MI"));
        assert_eq!(code(&[("short_name", "Monza Brianza")]), None);
        assert_eq!(code(&[]), None, "a missing code stays absent");
        assert_eq!(
            province(&[("name:it", "Bolzano")]).map(|area| area.name),
            Some("Bolzano".to_owned()),
            "the Italian name first"
        );

        let comune = relation(
            1,
            &[
                ("boundary", "administrative"),
                ("admin_level", "8"),
                ("ref:ISTAT", "046030"),
                ("name", "Stazzema"),
            ],
            vec![5],
        )
        .expect("an Italian comune");
        assert_eq!((comune.level, comune.code), (Level::Comune, None));

        // A Swiss commune near the border has no ISTAT code
        let swiss = [
            ("boundary", "administrative"),
            ("admin_level", "8"),
            ("name", "Bosco/Gurin"),
        ];
        assert_eq!(relation(2, &swiss, Vec::new()), None);
        let district = [
            ("boundary", "administrative"),
            ("admin_level", "10"),
            ("ref:ISTAT", "1"),
            ("name", "Municipio 1"),
        ];
        assert_eq!(relation(3, &district, Vec::new()), None);
    }
}
