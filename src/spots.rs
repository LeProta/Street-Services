// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Where she stands: the points where the game itself has passers-by wait or lean, kept only on a pavement, behind the
//! kerb of a road close by, with nothing before nor against her, lit, right by a lively place, with no parked car before her.
//! No good point, no woman. The distances come from places measured in game and judged on pictures: 108, then the 461 of the tour.

use crate::bootstrap::{
    Entity, MIN_USER_ADDR, NativeRuntime, PoolEntitySnapshot, Vec3, native_id, read_mem_slice,
    scan_nearby_vehicles,
};
use std::sync::OnceLock;

/// Street props around the zones and scenario types, from the game's map.
static TABLE: &[u8] = include_bytes!("street_props.bin");

/// Points looked up this far around the ones that may suit her.
const AROUND_M: f32 = 26.0;
/// A business the game serves people at, a place open at night, or a crowd: one of them this close.
const SHOP_M: f32 = 26.0;
const OPEN_M: f32 = 50.0;
const CROWD_M: f32 = 25.0;
const CROWD: usize = 14;
/// From her to the road's edge: on a pavement, farther is a square, a garden path or a shop front; on a car park.
const ROAD_EDGE_M: f32 = 7.5;
/// The road's surface this close to her feet: she stands on it (8 bad places, no good one).
const FEET_M: f32 = 0.4;
/// Lower than this within `KERB_M`, no kerb: a way in for cars, a crossing, a bus lane along a platform (measured: 0 to 4 cm at
/// 20 bad places, 5 cm and more at the good ones but five).
const KERB_CM: f32 = 5.0;
/// Places tried along the road he takes: one every so many metres, this far from the lanes, which end this close to its middle (assumed).
const KERB_EVERY_M: f32 = 5.0;
const FROM_KERB_M: f32 = 2.0;
const ROAD_HALF_M: f32 = 16.0;
/// Steps of the ground read between her and the road.
const STEP_M: f32 = 0.25;
/// Knees, hips, chest, head.
const BODY_M: [f32; 4] = [0.45, 0.8, 1.1, 1.65];
/// Nothing this close before her: straight ahead, then half-way to the side; and beside her, unless it is the wall she has at her back.
const AHEAD_M: f32 = 2.9;
const ASLANT_M: f32 = 2.6;
const BESIDE_M: f32 = 1.2;
const WALL_M: f32 = 0.8;
/// Street furniture of the map with its middle this close, not behind her.
const CLUTTER_M: f32 = 1.0;
/// Half her width, for the rays to the driver.
const HALF_WIDTH_M: f32 = 0.25;
const EYES_ON: usize = 15;
/// Half a parked car and her own view of the road, on either side; and short of the lane.
const PARKED_SIDE_M: f32 = 4.2;
/// A space of the map this close on one side: she stands before the next one of the row, which the map may lack.
const SPACE_SIDE_M: f32 = 6.5;
/// Seen to be bad on pictures: `x,y,metres around` a line, short of the good places next to them.
static REFUSED: &str = include_str!("refused_places.csv");
/// Seen to be good on pictures where the rules say no: `x,y` a line, and on a car park the place where the car stops, `x,y` too.
static ACCEPTED: &str = include_str!("accepted_places.csv");
/// The game's point is this close to the place seen.
const SAME_PLACE_M: f32 = 0.5;
/// Mark of such a place: one lamp and a few passers-by.
const ACCEPTED_MARK: f32 = 8.0;
const PARKED_LANE_M: f32 = 1.5;
/// A space on either side of her, this close along the same kerb: she stands in a row of them, even where the map's list has a gap.
const ROW_M: f32 = 12.0;
/// How far a parked bus or lorry reaches from its middle.
const LONGEST_HALF_M: f32 = 8.0;
/// Ground of `_GET_GROUND_Z_AND_MATERIAL_FOR_3D_COORD`: joaat of `road_tarmac`, `_new`, `_old`.
const TARMAC: [u32; 3] = [0x03A8_480D, 0x5801_750C, 0x3147_D27C];
/// Lawn, earth, gravel, leaves. `terrain_grass_short`, `_dead`, `_long`, `terrain_gravel_small`, `_medium`, `terrain_soil`,
/// `terrain_dirt_compact`, `terrain_leaves_dead`, `road_gravel`; the others without a name, read under gardens, verges and dirt.
const SOFT: [u32; 18] = [
    0x9AFC_2EFD, 0x218E_54FC, 0x2117_AFD1, 0x1000_9370, 0xB1BC_8493, 0x4FA1_C94C, 0xA1C6_7874, 0x811E_A70C, 0x8529_61FE,
    0x1DEA_481B, 0x70A8_3374, 0x7C65_57C2, 0x8016_9A5E, 0x145D_4058, 0x56CB_BE24, 0x59F4_A3F0, 0x8641_4CD8, 0x867B_8C44,
];
const LAMP_M: f32 = 25.0;
const WALL_LIGHT_M: f32 = 8.0;
/// Barriers, scaffolding or rubble this close: a building site or waste ground.
const WORKS_M: f32 = 4.0;
/// A road quieter than this, without both a business and a street lamp: people's homes.
const MIN_TRAFFIC: i32 = 2;
/// Farther than a crossing's stripes from its traffic lights.
const TRAFFIC_LIGHT_M: f32 = 14.0;
/// Measured: 3.8, 5.2 and 6.4 m at bad places by a crossing, 9.0 m at the nearest good one.
const CROSSING_SIGN_M: f32 = 7.0;
/// Two roads this far apart in heading around her: a corner.
const CORNER_DEG: f32 = 30.0;
/// What is this close to the lane is on the road, not between her and it.
const LANE_M: f32 = 2.0;
/// Best points tried with rays each time.
pub const RAY_TRIES: usize = 12;

#[derive(Default)]
struct Table {
    lamps: Vec<(f32, f32)>,
    traffic_lights: Vec<(f32, f32)>,
    /// Poles, signs, meters, trunks.
    thin: Vec<(f32, f32)>,
    /// Bins, plants, hedges.
    bulky: Vec<(f32, f32)>,
    wall_lights: Vec<(f32, f32)>,
    /// Barriers, scaffolding, rubble.
    works: Vec<(f32, f32)>,
    /// Spaces where the game parks cars.
    parking: Vec<(f32, f32)>,
    /// Bars, clubs, motels, shops and food open at night.
    open: Vec<(f32, f32)>,
    /// Signs of a crossing without lights.
    crossings: Vec<(f32, f32)>,
    /// All that stands on a pavement: poles, trees, bollards, benches, chairs, tables, parasols, plants, bins, bikes, cones.
    clutter: Vec<(f32, f32)>,
    waits: Vec<u32>,
    serves: Vec<u32>,
}

impl Table {
    fn parse(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        let mut slice = || -> Option<&[[u8; 4]]> {
            let n = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
            let bytes = b.get(at + 4..at + 4 + n * 4)?;
            at += 4 + n * 4;
            Some(bytes.as_chunks::<4>().0)
        };
        let m = |a: u8, b: u8| f32::from(i16::from_le_bytes([a, b])) / 4.0;
        let mut spots = || Some(slice()?.iter().map(|w| (m(w[0], w[1]), m(w[2], w[3]))).collect::<Vec<_>>());
        let (lamps, traffic_lights, thin, bulky) = (spots()?, spots()?, spots()?, spots()?);
        let (wall_lights, works, parking) = (spots()?, spots()?, spots()?);
        let (open, crossings, clutter) = (spots()?, spots()?, spots()?);
        let mut types = || Some(slice()?.iter().copied().map(u32::from_le_bytes).collect::<Vec<_>>());
        Some(Self { lamps, traffic_lights, thin, bulky, wall_lights, works, parking, open, crossings, clutter, waits: types()?, serves: types()? })
    }

    fn get() -> &'static Self {
        static T: OnceLock<Table> = OnceLock::new();
        T.get_or_init(|| Self::parse(TABLE).unwrap_or_default())
    }
}

/// `x, y, metres around` of the places seen to be bad (sorted by `x` + max radius for fast range query).
fn refused() -> &'static (Vec<[f32; 3]>, f32) {
    static R: OnceLock<(Vec<[f32; 3]>, f32)> = OnceLock::new();
    R.get_or_init(|| {
        let line = |l: &str| <[f32; 3]>::try_from(l.split(',').filter_map(|v| v.parse().ok()).collect::<Vec<f32>>()).ok();
        let mut list: Vec<[f32; 3]> = REFUSED.lines().filter_map(line).collect();
        list.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let max_r = list.iter().map(|r| r[2]).fold(0.0f32, f32::max);
        (list, max_r)
    })
}

fn is_refused_place(p: Vec3) -> bool {
    let (list, max_r) = refused();
    let from = list.partition_point(|r| r[0] < p.x - *max_r);
    list[from..]
        .iter()
        .take_while(|r| r[0] <= p.x + *max_r)
        .any(|r| {
            let dy = (p.y - r[1]).abs();
            dy < r[2] && {
                let dx = p.x - r[0];
                dx * dx + dy * dy < r[2] * r[2]
            }
        })
}

/// The place seen to be good at `p`: where the car stops, when it is on a car park.
fn accepted(p: Vec3) -> Option<Option<(f32, f32)>> {
    static A: OnceLock<Vec<[Option<f32>; 4]>> = OnceLock::new();
    let list = A.get_or_init(|| {
        ACCEPTED.lines().map(|l| {
            let mut v = l.split(',').map(|v| v.parse().ok());
            std::array::from_fn(|_| v.next().flatten())
        }).collect()
    });
    let at = |a: &&[Option<f32>; 4]| a[0].zip(a[1]).is_some_and(|(x, y)| (p.x - x).hypot(p.y - y) < SAME_PLACE_M);
    list.iter().find(at).map(|a| a[2].zip(a[3]))
}

/// Where the car stops before her on a car park, and which way (radians) that lane goes: across her view.
pub fn stop_on_a_car_park(p: Vec3) -> Option<(Vec3, f32)> {
    let (x, y) = accepted(p)??;
    Some((Vec3::new(x, y, p.z), (y - p.y).atan2(x - p.x)))
}

/// Those within `r` metres of `p` (`list` is sorted by x).
fn within(list: &[(f32, f32)], p: Vec3, r: f32) -> impl Iterator<Item = (f32, f32)> + '_ {
    let from = list.partition_point(|q| q.0 < p.x - r);
    let r2 = r * r;
    list[from..]
        .iter()
        .copied()
        .take_while(move |q| q.0 <= p.x + r)
        .filter(move |q| {
            let dy = (q.1 - p.y).abs();
            dy <= r && {
                let dx = q.0 - p.x;
                dx * dx + dy * dy <= r2
            }
        })
}

/// Something of the street stands between `p` and the road, less than `half_width` off the line.
fn in_front(list: &[(f32, f32)], p: Vec3, node: Vec3, half_width: f32) -> bool {
    let d = p.dist_2d(node).max(0.1);
    let (ux, uy) = ((node.x - p.x) / d, (node.y - p.y) / d);
    within(list, p, d.min(8.0)).any(|q| {
        let (dx, dy) = (q.0 - p.x, q.1 - p.y);
        let ahead = dx * ux + dy * uy;
        ahead > 0.2 && ahead < d - LANE_M && (dx * uy - dy * ux).abs() < half_width
    })
}

/// `at` seen from her as she faces the road: metres ahead, metres to the side; and how far ahead the lane starts.
fn from_her(p: Vec3, node: Vec3, at: (f32, f32)) -> (f32, f32, f32) {
    let d = p.dist_2d(node).max(0.1);
    let (ux, uy) = ((node.x - p.x) / d, (node.y - p.y) / d);
    let (dx, dy) = (at.0 - p.x, at.1 - p.y);
    (dx * ux + dy * uy, dx * uy - dy * ux, d - PARKED_LANE_M)
}

/// With a parked car there, she stands behind it or it cuts her view of the road.
fn parked_before(p: Vec3, node: Vec3, at: (f32, f32)) -> bool {
    let (ahead, side, lane) = from_her(p, node, at);
    ahead > -1.0 && ahead < lane && side.abs() < PARKED_SIDE_M
}

/// Before a space of her side of the road, or between two spaces of the same row (single parking scan).
fn near_parking_spaces(t: &Table, p: Vec3, node: Vec3) -> bool {
    let (mut left, mut right) = (false, false);
    for space in within(&t.parking, p, 20.0) {
        let (ahead, side, lane) = from_her(p, node, space);
        if ahead > -PARKED_LANE_M && ahead < lane {
            let abs_side = side.abs();
            if abs_side <= SPACE_SIDE_M {
                return true;
            }
            if abs_side <= ROW_M {
                left |= side < 0.0;
                right |= side > 0.0;
                if left && right {
                    return true;
                }
            }
        }
    }
    false
}

/// Points of a vehicle's outline and middle line, every half metre. `size`: its model's corners.
fn outline(at: Vec3, heading: f32, (min, max): (Vec3, Vec3)) -> impl Iterator<Item = (f32, f32)> {
    let (s, c) = heading.sin_cos();
    let steps = ((max.y - min.y) * 2.0).clamp(1.0, 60.0) as u8;
    (0..=steps).flat_map(move |k| {
        let y = min.y + (max.y - min.y) * f32::from(k) / f32::from(steps);
        [min.x, 0.0, max.x].map(|x| (at.x + x * c - y * s, at.y + x * s + y * c))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotReject {
    Dead,
    Dark,
    Crossing,
    Hidden,
}

/// Public landmark from `street_props.bin` that makes a parked car too exposed for a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposedSpot {
    TrafficLight,
    Crosswalk,
    OpenBusiness,
}

/// Checks zero-cost embedded map data for nearby traffic lights, crosswalks, or open storefronts.
pub fn exposed_reason(p: Vec3) -> Option<ExposedSpot> {
    let t = Table::get();
    if within(&t.traffic_lights, p, 12.0).next().is_some() {
        return Some(ExposedSpot::TrafficLight);
    }
    if within(&t.crossings, p, 10.0).next().is_some() {
        return Some(ExposedSpot::Crosswalk);
    }
    if within(&t.open, p, 10.0).next().is_some() {
        return Some(ExposedSpot::OpenBusiness);
    }
    None
}

/// What surrounds a point, without looking at the world yet. `Ok`: its mark, the higher the better.
fn mark(t: &Table, p: Vec3, node: Vec3, traffic: Option<i32>, walkers: usize, shops: usize) -> Result<f32, SpotReject> {
    let lamps = within(&t.lamps, p, LAMP_M).count();
    let private = (shops == 0 || lamps == 0) && traffic.is_some_and(|d| d < MIN_TRAFFIC);
    let lively = shops > 0 || walkers >= CROWD || within(&t.open, p, OPEN_M).next().is_some();
    if !lively || private || within(&t.works, p, WORKS_M).next().is_some() {
        return Err(SpotReject::Dead);
    }
    let walls = within(&t.wall_lights, p, WALL_LIGHT_M).count();
    // A zone of the ini may lie off the table: its light is unknown.
    if lamps + walls + shops == 0 && within(&t.bulky, p, 90.0).next().is_some() {
        return Err(SpotReject::Dark);
    }
    if within(&t.traffic_lights, p, TRAFFIC_LIGHT_M).next().is_some() || within(&t.crossings, p, CROSSING_SIGN_M).next().is_some() {
        return Err(SpotReject::Crossing);
    }
    if in_front(&t.thin, p, node, 0.8)
        || in_front(&t.bulky, p, node, 1.6)
        || near_parking_spaces(t, p, node)
        || within(&t.clutter, p, CLUTTER_M).any(|q| from_her(p, node, q).0 > -0.5)
        || is_refused_place(p)
    {
        return Err(SpotReject::Hidden);
    }
    Ok(walkers.min(12) as f32 + 2.0 * shops.min(6) as f32 + 4.0 * lamps.min(3) as f32 + walls.min(3) as f32)
}

/// Largest angle (degrees, 0 to 90) between road axes given in radians.
fn widest_angle(axes: &[f32]) -> f32 {
    let mut most = 0.0f32;
    for a in axes {
        for b in axes {
            let d = (a - b).to_degrees().rem_euclid(180.0);
            most = most.max(d.min(180.0 - d));
        }
    }
    most
}

fn at_a_corner(rt: &NativeRuntime, p: Vec3) -> bool {
    let mut axes = [0.0f32; 12];
    let mut len = 0usize;
    for k in 0..12u8 {
        let (s, c) = (f32::from(k) * std::f32::consts::TAU / 12.0).sin_cos();
        if let Some((n, h)) = rt.get_closest_vehicle_node(Vec3::new(p.x + 14.0 * c, p.y + 14.0 * s, p.z))
            && n.dist_2d(p) < 18.0
            && (n.z - p.z).abs() <= 3.5
        {
            axes[len] = h;
            len += 1;
        }
    }
    widest_angle(&axes[..len]) >= CORNER_DEG
}

/// Which way (radians) the game turns the ped at that point.
pub fn heading(rt: &NativeRuntime, s: &Spot) -> Option<f32> {
    let h = (s.id != 0 && rt.has_native(native_id::GET_SCENARIO_POINT_HEADING)).then(|| rt.call_f32(native_id::GET_SCENARIO_POINT_HEADING, &[s.id, 0, 1]))?;
    h.is_finite().then_some(h)
}

/// The road sees her: nothing at hip nor head height straight ahead, nor toward the cars coming from either side.
fn seen_from_the_road(rt: &NativeRuntime, p: Vec3, node: Vec3, node_heading: f32) -> bool {
    let (s, c) = node_heading.sin_cos();
    [(0.6, 0.0), (1.5, 0.0), (1.5, 10.0), (1.5, -10.0)].into_iter().all(|(up, along)| {
        let from = Vec3::new(p.x, p.y, p.z + up);
        let to = Vec3::new(node.x - s * along, node.y + c * along, node.z + 1.2);
        rt.ray_hit(from, to).is_some_and(|hit| hit.is_none_or(|m| m >= from.dist_2d(to) - LANE_M))
    })
}

/// One of the game's points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub id: u64,
    pub pos: Vec3,
    pub node: Vec3,
    pub node_heading: f32,
    pub mark: f32,
    /// The pose the game's own passers-by take there.
    pub kind: u32,
    /// Metres to the road's edge, once `on_the_edge` found it.
    pub edge: f32,
}

/// The best first, `far` ones last; as good as one another: the closest to the kerb.
pub fn by_choice(a: &Spot, b: &Spot, far: impl Fn(&Spot) -> bool) -> std::cmp::Ordering {
    far(a).cmp(&far(b)).then(b.mark.total_cmp(&a.mark)).then(a.edge.total_cmp(&b.edge))
}

/// Two women who wait together stand this far apart, on the same level.
pub const TOGETHER_M: std::ops::RangeInclusive<f32> = 2.5..=8.0;
const TOGETHER_DZ_M: f32 = 1.5;
/// Assumed, not measured: free width around the way of each to the car before her, and around the sight of those who come from the sides.
const HER_WAY_M: f32 = 1.0;
const HER_SIGHT_M: f32 = 0.5;

/// Two women may wait there together: a few metres apart on the same pavement of the same road, neither before the other.
pub fn side_by_side(a: &Spot, b: &Spot) -> bool {
    let (sin, cos) = a.node_heading.sin_cos();
    // Metres to the left of the road's axis.
    let off = |p: Vec3| (p.x - a.node.x) * cos + (p.y - a.node.y) * sin;
    TOGETHER_M.contains(&a.pos.dist_2d(b.pos))
        && (a.pos.z - b.pos.z).abs() <= TOGETHER_DZ_M
        && widest_angle(&[a.node_heading, b.node_heading]) <= 15.0
        && off(b.node).abs() <= 4.0
        && off(a.pos) * off(b.pos) > 0.0
        && !stands_before(a, b.pos)
        && !stands_before(b, a.pos)
}

/// Somebody at `other` is in her way to the car that stops before her, or hides her from a driver there or 5 m up or down the road.
fn stands_before(s: &Spot, other: Vec3) -> bool {
    [(0.0, HER_WAY_M), (-5.0, HER_SIGHT_M), (5.0, HER_SIGHT_M)].into_iter().any(|(along, wide)| {
        let eye = driver_at(s, along);
        let (vx, vy) = (eye.x - s.pos.x, eye.y - s.pos.y);
        let k = (((other.x - s.pos.x) * vx + (other.y - s.pos.y) * vy) / (vx * vx + vy * vy).max(0.01)).clamp(0.0, 1.0);
        Vec3::new(s.pos.x + k * vx, s.pos.y + k * vy, 0.0).dist_2d(other) < wide
    })
}

/// Where a driver sits, in the lane of her side, `along` metres down the road from her.
fn driver_at(s: &Spot, along: f32) -> Vec3 {
    let (p, d) = (s.pos, s.pos.dist_2d(s.node).max(0.1));
    let (sin, cos) = s.node_heading.sin_cos();
    let m = s.edge + 1.75;
    Vec3::new(p.x + (s.node.x - p.x) / d * m - sin * along, p.y + (s.node.y - p.y) / d * m + cos * along, p.z + 1.0)
}

/// The game's scenario points within `r` metres: `(point, position, type)`, filtered to active wait/serve types.
fn points(rt: &NativeRuntime, t: &Table, at: Vec3, r: f32) -> Vec<Point> {
    let mut list = 0u64;
    let c = at.to_cells();
    let n = rt.call_i32(native_id::GET_SCENARIO_POINTS_IN_AREA, &[c[0], c[1], u64::from(r.to_bits()), &raw mut list as u64]);
    let count = n.clamp(0, 2000) as usize;
    if count == 0 || (list as usize) < MIN_USER_ADDR {
        return Vec::new();
    }
    let Some(base_addr) = (list as usize).checked_add(0x28) else {
        return Vec::new();
    };
    // The game keeps this list: 16-byte cells from +0x28, `(point, 0)` each. Read in one bulk copy.
    let mut cells = vec![[0u64; 2]; count];
    if !read_mem_slice(base_addr, &mut cells) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count / 4);
    for [id, _] in cells {
        if id == 0
            || !rt.call_bool(native_id::DOES_SCENARIO_POINT_EXIST, &[id, 0])
            || !rt.call_bool(native_id::IS_SCENARIO_POINT_ACTIVE, &[id, 0])
        {
            continue;
        }
        let kind = rt.call_u32(native_id::GET_SCENARIO_POINT_TYPE, &[id, 0]);
        if t.waits.binary_search(&kind).is_err() && t.serves.binary_search(&kind).is_err() {
            continue;
        }
        let p = rt.call_vec3(native_id::GET_SCENARIO_POINT_COORDS, &[id, 0, 1]);
        if p.is_finite_valid() {
            out.push((id, p, kind));
        }
    }
    out
}

pub fn available(rt: &NativeRuntime) -> bool {
    [
        native_id::GET_SCENARIO_POINTS_IN_AREA,
        native_id::DOES_SCENARIO_POINT_EXIST,
        native_id::IS_SCENARIO_POINT_ACTIVE,
        native_id::GET_SCENARIO_POINT_COORDS,
        native_id::GET_SCENARIO_POINT_TYPE,
        native_id::GET_SCENARIO_POINT_USER,
        native_id::START_SHAPE_TEST_RAY,
        native_id::GET_SHAPE_TEST_RESULT,
    ]
    .iter()
    .all(|&id| rt.has_native(id))
}

/// Places on the pavements of the road he takes (`way`), every `KERB_EVERY_M` on both sides: none of the game's points is there, so
/// everything else has to say yes. The pavement starts past the last lane (`road`), never on a central reservation.
pub fn along_the_kerbs(way: &[Vec3], reach: impl Fn(Vec3) -> bool, road: impl Fn(Vec3) -> bool, ground: impl Fn(Vec3) -> Option<f32>) -> Vec<Vec3> {
    let mut out = Vec::new();
    for w in way.windows(2) {
        let len = w[0].dist_2d(w[1]).max(0.1);
        let (ux, uy) = ((w[1].x - w[0].x) / len, (w[1].y - w[0].y) / len);
        for k in 0..(len / KERB_EVERY_M).round().max(1.0) as u8 {
            let along = f32::from(k) * KERB_EVERY_M;
            for side in [1.0f32, -1.0] {
                let at = |m: f32| Vec3::new(w[0].x + ux * along + uy * side * m, w[0].y + uy * along - ux * side * m, w[0].z);
                if !reach(at(0.0)) {
                    continue;
                }
                let lane = (0..=(ROAD_HALF_M / 0.5) as u8).rev().map(|k| f32::from(k) * 0.5).find(|&m| road(at(m)));
                // Still a road that far out: a junction, or too wide to tell.
                let Some(lane) = lane.filter(|m| *m < ROAD_HALF_M) else { continue };
                let p = at(lane + FROM_KERB_M);
                if let Some(z) = ground(Vec3::new(p.x, p.y, p.z + 1.5)) {
                    out.push(Vec3::new(p.x, p.y, z));
                }
            }
        }
    }
    out
}

/// Points around him that suit her, best first, and the places of `kerbs` under the same rules (no point: `id` 0). `keep` holds the caller's own rules (distances, pavement band): the road's
/// node must come out of it. What was refused, for the log.
pub fn around(rt: &NativeRuntime, him: Vec3, r: f32, kerbs: &[Vec3], keep: impl FnMut(Vec3) -> Option<(Vec3, f32)>) -> (Vec<Spot>, String) {
    let t = Table::get();
    among(rt, t, &points(rt, t, him, r + AROUND_M), him, r, kerbs, keep)
}

type Point = (u64, Vec3, u32);

fn among(rt: &NativeRuntime, t: &Table, all: &[Point], him: Vec3, r: f32, kerbs: &[Vec3], mut keep: impl FnMut(Vec3) -> Option<(Vec3, f32)>) -> (Vec<Spot>, String) {
    let (mut spots, mut seen, mut refused) = (Vec::new(), 0, [0usize; 4]);
    let mut wait_pts: Vec<(u64, Vec3, u32)> = Vec::new();
    let mut serve_pts: Vec<(u64, Vec3)> = Vec::new();
    for &(id, pos, kind) in all {
        if t.waits.binary_search(&kind).is_ok() {
            wait_pts.push((id, pos, kind));
        }
        if t.serves.binary_search(&kind).is_ok() {
            serve_pts.push((id, pos));
        }
    }
    let r2 = r * r;
    let crowd_r2 = CROWD_M * CROWD_M;
    let shop_r2 = SHOP_M * SHOP_M;
    for (id, pos, kind) in wait_pts.iter().copied().chain(kerbs.iter().map(|&p| (0, p, 0))) {
        let dx = pos.x - him.x;
        let dy = pos.y - him.y;
        if dx * dx + dy * dy > r2 {
            continue;
        }
        seen += 1;
        // Run cheap spatial/band filter before native `GET_SCENARIO_POINT_USER`.
        let Some((node, node_heading)) = keep(pos) else { continue };
        let used = id != 0 && rt.call_raw(native_id::GET_SCENARIO_POINT_USER, &[id, 0]).is_some_and(|c| c[0] != 0);
        if used {
            continue;
        }
        let mut walkers = 0usize;
        for &(o, p, _) in &wait_pts {
            if o != id {
                let (wx, wy) = (p.x - pos.x, p.y - pos.y);
                if wx * wx + wy * wy < crowd_r2 {
                    walkers += 1;
                    if walkers >= CROWD {
                        break;
                    }
                }
            }
        }
        let mut shops = 0usize;
        for &(o, p) in &serve_pts {
            if o != id {
                let (sx, sy) = (p.x - pos.x, p.y - pos.y);
                if sx * sx + sy * sy < shop_r2 {
                    shops += 1;
                    if shops >= 6 {
                        break;
                    }
                }
            }
        }
        match mark(t, pos, node, rt.road_traffic(node), walkers, shops) {
            Ok(mark) => spots.push(Spot { id, pos, node, node_heading, mark, kind, edge: 0.0 }),
            Err(_) if accepted(pos).is_some() => spots.push(Spot { id, pos, node, node_heading, mark: ACCEPTED_MARK, kind, edge: 0.0 }),
            Err(why) => refused[why as usize] += 1,
        }
    }
    spots.sort_by(|a, b| b.mark.total_cmp(&a.mark));
    let why = format!("{seen} points, {} fit, dead {} dark {} crossing {} hidden {}", spots.len(), refused[0], refused[1], refused[2], refused[3]);
    (spots, why)
}

/// Metres from her to the road's edge, straight toward it, if she stands behind a kerb close to it: not on the road nor any other
/// way for cars, nor on a lawn or in a yard. The road's own test (`is_point_on_road`) covers the lanes of the traffic only, neither
/// bus lanes nor car parks: the ground tells.
pub fn on_the_edge(rt: &NativeRuntime, s: &Spot) -> Option<f32> {
    let d = s.pos.dist_2d(s.node).max(0.1);
    if accepted(s.pos).is_some() {
        return Some((d - LANE_M).max(0.0));
    }
    let (ux, uy) = ((s.node.x - s.pos.x) / d, (s.node.y - s.pos.y) / d);
    let at = |x: f32, y: f32| Vec3::new(s.pos.x + x, s.pos.y + y, s.pos.z + 1.0);
    let edge = road_edge(|m| rt.is_point_on_road(at(ux * m, uy * m), Entity::NONE))?;
    let probe_ground = |m: f32| {
        let pt = at(ux * m, uy * m);
        let (mat, gz) = rt.ground_material_and_z(pt);
        (mat, gz.or_else(|| rt.get_ground_z(pt)))
    };
    let step0 = probe_ground(0.0);
    let tarmac = |m: Option<u32>| m.is_some_and(|m| TARMAC.contains(&m));
    // Short-circuit before probing the full line when step 0 has no native material or already disqualifies.
    if step0.0.is_none() {
        return Some(edge);
    }
    if step0.0.is_some_and(|m| SOFT.contains(&m)) || tarmac(step0.0) {
        return None;
    }
    let mut feet_ok = true;
    for k in 0..12u8 {
        let (fs, fc) = (f32::from(k) * std::f32::consts::TAU / 12.0).sin_cos();
        if tarmac(rt.ground_material(at(FEET_M * fc, FEET_M * fs))) {
            feet_ok = false;
            break;
        }
    }
    if !feet_ok {
        return None;
    }
    // Probe step-by-step toward the road, stopping 5 steps past the first tarmac.
    let max_steps = ((edge + 1.0) / STEP_M) as usize;
    let mut line = Vec::with_capacity(max_steps + 1);
    line.push(step0);
    let mut stop_at: Option<usize> = None;
    for k in 1..=max_steps {
        let g = probe_ground(k as f32 * STEP_M);
        if stop_at.is_none() && tarmac(g.0) {
            stop_at = Some(k + 4);
        }
        line.push(g);
        if stop_at.is_some_and(|lim| k >= lim) {
            break;
        }
    }
    behind_a_kerb(&line, std::iter::empty()).then_some(edge)
}

/// The first metre of road, not farther than a pavement goes.
fn road_edge(road: impl Fn(f32) -> bool) -> Option<f32> {
    (0..=(ROAD_EDGE_M / STEP_M) as u8).map(|k| f32::from(k) * STEP_M).find(|&m| road(m))
}

/// `line`: material and height of the ground every `STEP_M` from her to the road; `feet`: materials around her feet. What the game does
/// not tell (no native) is not held against the place.
fn behind_a_kerb(line: &[(Option<u32>, Option<f32>)], mut feet: impl Iterator<Item = Option<u32>>) -> bool {
    let tarmac = |m: Option<u32>| m.is_some_and(|m| TARMAC.contains(&m));
    let Some(&(under, _)) = line.first() else { return false };
    if under.is_none() {
        return true;
    }
    if under.is_some_and(|m| SOFT.contains(&m)) || tarmac(under) || feet.any(tarmac) {
        return false;
    }
    // Where cars may drive starts at the first tarmac: the step down must be before it, a metre past it at most.
    let end = line.iter().position(|g| tarmac(g.0)).map_or(line.len(), |k| (k + 5).min(line.len()));
    let z: Vec<f32> = line[..end].iter().filter_map(|g| g.1).collect();
    z.iter().enumerate().any(|(i, high)| z[i..].iter().take(3).any(|low| (high - low) * 100.0 >= KERB_CM))
}

/// Nothing stands before her nor right beside her. `near(k, m)`: something is less than `m` metres away, `k` sixteenths of a turn
/// from the road. A wall beside her is the one she has at her back.
fn has_room(near: impl Fn(u8, f32) -> bool) -> bool {
    let beside = |side: [u8; 3], back: [u8; 3]| side.iter().any(|&k| near(k, BESIDE_M)) && !back.iter().any(|&k| near(k, BESIDE_M + WALL_M));
    ![0, 1, 15].iter().any(|&k| near(k, AHEAD_M))
        && ![2, 14].iter().any(|&k| near(k, ASLANT_M))
        && !beside([3, 4, 5], [6, 7, 8])
        && !beside([11, 12, 13], [8, 9, 10])
}

/// Rays around her body, at each height of it.
fn room_around(rt: &NativeRuntime, s: &Spot, z: f32) -> bool {
    let (p, d) = (s.pos, s.pos.dist_2d(s.node).max(0.1));
    let (ux, uy) = ((s.node.x - p.x) / d, (s.node.y - p.y) / d);
    has_room(|k, m| {
        let (a, b) = (f32::from(k) * std::f32::consts::TAU / 16.0).sin_cos();
        BODY_M.iter().any(|up| {
            let to = Vec3::new(p.x + m * (ux * b - uy * a), p.y + m * (ux * a + uy * b), z + up);
            // No answer: not known to be free.
            rt.ray_hit(Vec3::new(p.x, p.y, z + up), to).is_none_or(|hit| hit.is_some())
        })
    })
}

/// Rays from her body to a driver's eyes `along` metres down the road that meet something, stopping once `limit` is exceeded.
fn hidden_from_capped(rt: &NativeRuntime, s: &Spot, z: f32, along: f32, limit: usize) -> usize {
    let (p, at) = (s.pos, driver_at(s, along));
    let eye = Vec3::new(at.x, at.y, rt.get_ground_z(at).unwrap_or(s.node.z) + 1.2);
    let k = p.dist_2d(eye).max(0.1);
    let (vx, vy) = ((eye.x - p.x) / k, (eye.y - p.y) / k);
    let mut hidden = 0usize;
    for w in [-HALF_WIDTH_M, 0.0, HALF_WIDTH_M] {
        for up in [0.3, 0.6, 0.9, 1.2, 1.5] {
            let f = Vec3::new(p.x - vy * w, p.y + vx * w, z + up);
            if rt.ray_hit(f, eye).is_none_or(|hit| hit.is_some_and(|h| h < f.dist(eye) - LANE_M)) {
                hidden += 1;
                if hidden > limit {
                    return hidden;
                }
            }
        }
    }
    hidden
}

/// The driver who stops before her sees all of her, which is also the way she walks to the car; those who come from either side, most of
/// her. Measured 5 m away: half of her hidden at 29 bad places; farther, good and bad places do not differ.
fn whole_from_the_road(hidden: impl Fn(f32, usize) -> usize) -> bool {
    hidden(0.0, 0) == 0 && [-5.0, 5.0].into_iter().all(|along| hidden(along, EYES_ON / 2) <= EYES_ON / 2)
}

/// This car stands empty before her, whichever part of it. One that drives or waits at the lights has somebody at the wheel.
fn stands_empty_before(rt: &NativeRuntime, car: Entity, p: Vec3, node: Vec3) -> bool {
    if rt.get_ped_in_vehicle_seat(car, -1).is_valid() {
        return false;
    }
    let size = rt.get_model_dimensions(rt.get_entity_model_key(car)).unwrap_or_default();
    outline(rt.get_entity_coords(car), rt.get_entity_heading(car), size).any(|c| parked_before(p, node, c))
}

/// The empty car before a woman who waits at `p`: the `known` one if it is still there, else one a ray from past her body
/// meets. Never `his`. A car no ray meets does not count: nobody knows who is in it.
pub fn empty_car_before(rt: &NativeRuntime, p: Vec3, node: Vec3, known: Entity, his: Entity) -> Entity {
    if !rt.has_native(native_id::GET_PED_IN_VEHICLE_SEAT) {
        return Entity::NONE;
    }
    let blocks = |car: Entity| car.is_valid() && car != his && rt.is_entity_a_vehicle(car) && stands_empty_before(rt, car, p, node);
    if known.is_valid() && rt.does_entity_exist(known) && blocks(known) {
        return known;
    }
    let near = scan_nearby_vehicles(rt.base(), p, PARKED_SIDE_M + LONGEST_HALF_M, 20);
    let rays = near.into_iter().filter_map(|v| {
        if (v.pos.z - p.z).abs() > 3.5 {
            return None;
        }
        let (ahead, side, lane) = from_her(p, node, (v.pos.x, v.pos.y));
        if ahead < -LONGEST_HALF_M || ahead > lane + LONGEST_HALF_M || side.abs() > PARKED_SIDE_M + LONGEST_HALF_M {
            return None;
        }
        let k = 0.7 / p.dist_2d(v.pos).max(0.7);
        rt.ray_entity(Vec3::new(p.x + (v.pos.x - p.x) * k, p.y + (v.pos.y - p.y) * k, p.z + 0.6), v.pos)
    });
    rays.into_iter().find(|&car| blocks(car)).unwrap_or(Entity::NONE)
}

/// An empty car stands before that point. One no ray meets counts by its middle (on the same vertical level).
fn behind_a_parked_car_from(rt: &NativeRuntime, vehicles: &[PoolEntitySnapshot], p: Vec3, node: Vec3) -> bool {
    vehicles.iter().any(|v| {
        if p.dist_2d(v.pos) > 20.0 || (v.pos.z - p.z).abs() > 3.5 {
            return false;
        }
        let (ahead, side, lane) = from_her(p, node, (v.pos.x, v.pos.y));
        if ahead < -LONGEST_HALF_M || ahead > lane + LONGEST_HALF_M || side.abs() > PARKED_SIDE_M + LONGEST_HALF_M {
            return false;
        }
        let car = rt.ray_entity(Vec3::new(p.x, p.y, p.z + 0.6), v.pos).filter(|&e| rt.is_entity_a_vehicle(e));
        let Some(car) = car else { return parked_before(p, node, (v.pos.x, v.pos.y)) };
        stands_empty_before(rt, car, p, node)
    })
}

/// The checks that cost: cars about, roads around, rays to the road (cheapest rejections first).
pub fn check(rt: &NativeRuntime, s: &Spot) -> Result<(), SpotReject> {
    // Single vehicle pool scan reused for both 20 m parked-car checks and 60 m traffic presence.
    let vehicles = scan_nearby_vehicles(rt.base(), s.pos, 60.0, 40);
    if behind_a_parked_car_from(rt, &vehicles, s.pos, s.node) {
        return Err(SpotReject::Hidden);
    }
    if accepted(s.pos).is_some() {
        return Ok(());
    }
    if vehicles.is_empty() {
        return Err(SpotReject::Dead);
    }
    if at_a_corner(rt, s.pos) {
        return Err(SpotReject::Crossing);
    }
    let z = rt.get_ground_z(Vec3::new(s.pos.x, s.pos.y, s.pos.z + 1.0)).unwrap_or(s.pos.z);
    if !seen_from_the_road(rt, s.pos, s.node, s.node_heading)
        || !whole_from_the_road(|along, limit| hidden_from_capped(rt, s, z, along, limit))
        || !room_around(rt, s, z)
    {
        return Err(SpotReject::Hidden);
    }
    Ok(())
}

/// Keeps passers-by off the point she takes (`false`), or gives it back.
pub fn set_open(rt: &NativeRuntime, id: u64, open: bool) {
    if rt.has_native(native_id::SET_SCENARIO_POINT_ACTIVE) && rt.call_bool(native_id::DOES_SCENARIO_POINT_EXIST, &[id, 0]) {
        rt.call_void(native_id::SET_SCENARIO_POINT_ACTIVE, &[id, 0, u64::from(open)]);
    }
}

