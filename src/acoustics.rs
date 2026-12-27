// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! What the place does to her voice, as the game does it to its passers-by (measured: `docs/TECHNIQUE.md`).
//!
//! A closed room takes the highs away; the corner of a building, outside, almost nothing; the walls of the
//! interior they share, nothing. Rooms and tunnels echo; streets, bridges and covered car parks do not.
//! From one room to another, or to the street, an open door lets her voice through whole: it then comes from
//! the edge of the opening the shortest way goes round.
//! Left and right follow the game too: from 45° on, her voice is all on one side.

use std::cell::Cell;
use std::f32::consts::{FRAC_PI_4, TAU};

use crate::bootstrap::{Entity, NativeRuntime, Vec3, native_id};
use crate::listener::Listener;
use crate::voice_stream::Mix;

/// The place is looked at this often, only while she speaks.
const LOOK_SECS: f32 = 0.2;
/// Her head above her coordinates.
const HEAD_M: f32 = 0.65;
/// Her head is no further than this from her coordinates, which are those of the car when she sits in one.
const REACH_M: f32 = 2.0;
/// Around her head: a pole hides the head alone, a wall all of it.
const AROUND_M: f32 = 0.8;
/// A building between her and the camera, both outside.
const OUTDOOR_WALL: f32 = 0.16;
/// She is outside, the camera inside: -6.5 dB on top of the wall.
const FROM_INSIDE: f32 = 0.47;
const ROOM_ECHO_SECS: f32 = 0.55;
const TUNNEL_ECHO_SECS: f32 = 1.2;
/// Tunnel: walls on nearly every side, and a roof this far above her head. Measured: 2.3 and 3.8 m in
/// covered car parks, 6.5 to 7 m in a road tunnel.
const ROOF_M: std::ops::Range<f32> = 4.5..12.0;
const WALLS_M: f32 = 50.0;
const SIDES: usize = 8;
const CLOSED_SIDES: usize = 7;

/// An opening is looked for with this many rays all around her head, then around the camera.
const FAN: usize = 72;
/// Half the distance a voice carries: the opening is this near to one of the two.
const FAN_M: f32 = 15.0;
/// From one ray to the next, the edge of a wall: what lies behind is this much further.
const BEHIND_M: f32 = 0.5;
/// Where the way may turn: past the edge, away from it.
const TURNS_M: [(f32, f32); 3] = [(0.15, 0.0), (0.5, 0.0), (0.15, 0.3)];
/// Ways tried, the shortest first.
const TRIES: usize = 40;
/// Then the turn is moved by these steps as long as the way gets shorter.
const STEPS_M: [f32; 5] = [1.6, 0.8, 0.4, 0.2, 0.1];
/// Her voice goes to the door, or back to her, in three times this (0.45 s, what a door takes in the game).
const SHIFT_SECS: f32 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    wall: f32,
    dim: f32,
    echo_secs: f32,
    /// Hidden, but heard through there.
    door: Option<Vec3>,
    /// No opening was found.
    shut: bool,
}

#[derive(Clone, Copy)]
struct Heard {
    ped: Entity,
    place: Place,
    /// What the door changes to gain, pan and distance.
    shift: [f32; 3],
    /// Positions where `place` was last evaluated (skips 72-ray door fans while stationary).
    last_cam: Vec3,
    last_head: Vec3,
}

#[derive(Default)]
pub struct Acoustics {
    enabled: bool,
    left: f32,
    /// The place is to be looked at again.
    due: Cell<bool>,
    heard: Cell<Option<Heard>>,
    /// Cached `(ped, SKEL_Head bone index)` to avoid per-frame string lookups while speaking.
    head_bone: Cell<Option<(Entity, i32)>>,
    /// Since `through` was last asked for.
    silent: Cell<f32>,
    /// The next fan of rays starts from the camera.
    from_cam: Cell<bool>,
}

impl Acoustics {
    /// Every tick (`enabled`: `[voices] acoustics`).
    pub fn tick(&mut self, enabled: bool, dt: f32) {
        self.enabled = enabled;
        self.left -= dt;
        if self.left <= 0.0 {
            self.left = LOOK_SECS;
            self.due.set(true);
        }
        *self.silent.get_mut() += dt;
        if self.silent.get() > LOOK_SECS {
            // Another line: nothing to glide from.
            self.heard.set(None);
        }
    }

    /// How `listener` hears `ped`, who speaks at `at`, once the place has let her voice through.
    pub fn through(&self, rt: &NativeRuntime, ped: Entity, at: Vec3, listener: &Listener) -> Mix {
        if !self.enabled {
            return listener.mix(ped, at);
        }
        let dt = self.silent.replace(0.0);
        let before = self.heard.get().filter(|h| h.ped == ped);
        let place = match before {
            Some(h) if !self.due.get() => h.place,
            _ => {
                self.due.set(false);
                let from_cam = self.from_cam.replace(!self.from_cam.get());
                let moved = before.is_none_or(|h| {
                    h.last_cam.dist(listener.pos) > 0.75 || h.last_head.dist(head_of(at)) > 0.75
                });
                look(rt, ped, at, listener.pos, before.map(|h| h.place), from_cam, moved)
            }
        };
        let head_pos = self.bone_head_cached(rt, ped, at).unwrap_or(head_of(at));
        let straight = Mix {
            pan: side(listener, head_pos),
            air_m: at.dist(listener.pos),
            ..listener.mix(ped, at)
        };
        let round = place.door.map_or(straight, |door| from_door(listener, ped, at, door));
        let there = [round.gain - straight.gain, round.pan - straight.pan, round.air_m - straight.air_m];
        let shift = before.map_or(there, |h| {
            let k = 1.0 - (-dt / SHIFT_SECS).exp();
            std::array::from_fn(|i| h.shift[i] + (there[i] - h.shift[i]) * k)
        });
        let (last_cam, last_head) = match before {
            Some(h) if !self.due.get() && h.place == place => (h.last_cam, h.last_head),
            _ => (listener.pos, head_of(at)),
        };
        self.heard.set(Some(Heard { ped, place, shift, last_cam, last_head }));
        Mix {
            gain: (straight.gain + shift[0]).max(0.0),
            pan: straight.pan + shift[1],
            air_m: straight.air_m + shift[2],
            wall: place.wall,
            dim: place.dim,
            echo_secs: place.echo_secs,
            ..straight
        }
    }

    fn bone_head_cached(&self, rt: &NativeRuntime, ped: Entity, at: Vec3) -> Option<Vec3> {
        if !rt.has_native(native_id::GET_ENTITY_BONE_INDEX_BY_NAME)
            || !rt.has_native(native_id::GET_WORLD_POSITION_OF_ENTITY_BONE)
        {
            return None;
        }
        let idx = match self.head_bone.get() {
            Some((p, i)) if p == ped => i,
            _ => {
                let i = rt.get_entity_bone_index_by_name(ped, "SKEL_Head");
                self.head_bone.set(Some((ped, i)));
                i
            }
        };
        (idx >= 0)
            .then(|| rt.get_world_position_of_entity_bone(ped, idx))
            .filter(|p| p.is_finite_valid() && p.dist(at) < REACH_M)
    }
}

fn head_of(at: Vec3) -> Vec3 {
    Vec3::new(at.x, at.y, at.z + HEAD_M)
}

/// Pan of a voice at `p` as the game does it: all on one side from 45° on, ahead or behind, however near.
fn side(listener: &Listener, p: Vec3) -> f32 {
    let (c, r) = (listener.pos, listener.right);
    let along = ((p.x - c.x) * r.x + (p.y - c.y) * r.y + (p.z - c.z) * r.z) / p.dist(c).max(1e-4);
    if along.is_finite() { (along.clamp(-1.0, 1.0).asin() / FRAC_PI_4).clamp(-1.0, 1.0) } else { 0.0 }
}

/// `ped`, who speaks at `at`, heard from `door`, as far as the way through it is long.
fn from_door(listener: &Listener, ped: Entity, at: Vec3, door: Vec3) -> Mix {
    let cam = listener.pos;
    let near = cam.dist(door).max(0.01);
    let way_m = near + door.dist(head_of(at));
    let on = |c: f32, d: f32| c + (d - c) * way_m / near;
    let from = Vec3::new(on(cam.x, door.x), on(cam.y, door.y), on(cam.z, door.z));
    Mix { pan: side(listener, from), air_m: way_m, ..listener.mix(ped, from) }
}

/// `before`: what the last look found; `from_cam`: which end an opening is looked for from this time.
fn look(rt: &NativeRuntime, ped: Entity, at: Vec3, cam: Vec3, before: Option<Place>, from_cam: bool, moved: bool) -> Place {
    let head = head_of(at);
    let met = |from, to| rt.ray_meets_map(from, to) == Some(true);
    let (hers, views) = (rt.interior_of(ped), rt.interior_of_view());
    let apart = hers.zip(views).is_some_and(|(h, v)| h != v);
    // A closed door is an object, not the map.
    let shut = |to: Vec3| rt.reach(cam, to).is_some_and(|m| m < cam.dist(to));
    let hidden = hidden_share(cam, head, |to| if apart { shut(to) } else { met(cam, to) });
    let next_room = || hers.is_some_and(|h| h != 0) && rt.room_of(ped) != rt.room_of(rt.player_ped_id());
    let behind_a_wall = hidden > 0.0 && (apart || next_room());
    let door = behind_a_wall
        .then(|| opening_with_motion(cam, head, before, from_cam, moved, |from, to| rt.reach(from, to).unwrap_or(0.0)))
        .flatten();
    Place { door, shut: behind_a_wall && door.is_none(), ..place(if door.is_some() { 0.0 } else { hidden }, hers, views, || is_tunnel(head, |to| met(head, to))) }
}

fn opening_with_motion(
    cam: Vec3,
    head: Vec3,
    before: Option<Place>,
    from_cam: bool,
    moved: bool,
    reach: impl Fn(Vec3, Vec3) -> f32,
) -> Option<Vec3> {
    let clear = |a: Vec3, b: Vec3| reach(a, b) >= a.dist(b) - 0.01;
    let is_way = |p: Vec3| clear(cam, p) && clear(p, head);
    let way_m = |p: Vec3| cam.dist(p) + p.dist(head);
    let toward = |from: Vec3, turn: f32, m: f32| {
        let (s, c) = (turn * TAU / FAN as f32).sin_cos();
        Vec3::new(from.x + c * m, from.y + s * m, from.z)
    };
    // Doors are as high as she is, the camera may be above them.
    let ear = Vec3::new(cam.x, cam.y, head.z);
    // From both ends at once when the way is new or has just been lost, else in turn.
    let known = before.and_then(|b| b.door).filter(|&p| is_way(p));
    let was_shut = before.is_some_and(|b| b.shut);
    // When stationary with a known open door or a confirmed shut room, avoid firing 72+ fan raycasts every 0.2 s.
    let found = if !moved && (known.is_some() || was_shut) {
        None
    } else {
        let in_turn = known.is_some() || was_shut;
        let known_m = known.map(way_m).unwrap_or(f32::INFINITY);
        let mut ways = Vec::new();
        for (from, is_cam) in [(head, false), (ear, true)] {
            if in_turn && is_cam != from_cam {
                continue;
            }
            let free: [f32; FAN] = std::array::from_fn(|k| reach(from, toward(from, k as f32, FAN_M)));
            for k in 0..FAN {
                let next = (k + 1) % FAN;
                // The wall ends at ray `near`, the way is free from the other one on.
                for (near, far, side) in [(k, next, 1.0), (next, k, -1.0)] {
                    if free[far] < free[near] + BEHIND_M {
                        continue;
                    }
                    for (past_m, aside_m) in TURNS_M {
                        let m = free[near] + past_m;
                        let turn = far as f32 + side * aside_m / m * FAN as f32 / TAU;
                        let p = toward(from, turn, m);
                        let wm = way_m(p);
                        if wm < known_m {
                            ways.push((wm, p));
                        }
                    }
                }
            }
        }
        ways.sort_by(|a, b| a.0.total_cmp(&b.0));
        ways.iter().take(TRIES).map(|w| w.1).find(|&p| is_way(p))
    };
    let mut turn = known.into_iter().chain(found).min_by(|&a, &b| way_m(a).total_cmp(&way_m(b)))?;
    for step in STEPS_M {
        // Toward both of them, or along one of the two legs.
        for (to_cam, to_head) in [(0.5, 0.5), (1.0, 0.0), (0.0, 1.0)] {
            let along = |e: Vec3, k: f32| {
                let k = k * step / turn.dist(e).max(step);
                ((e.x - turn.x) * k, (e.y - turn.y) * k)
            };
            let ((ax, ay), (bx, by)) = (along(ear, to_cam), along(head, to_head));
            let p = Vec3::new(turn.x + ax + bx, turn.y + ay + by, turn.z);
            if way_m(p) < way_m(turn) && is_way(p) {
                turn = p;
            }
        }
    }
    Some(turn)
}

/// `0.0` as long as her head is in sight, else the share of what surrounds it that is hidden too.
fn hidden_share(cam: Vec3, head: Vec3, hidden: impl Fn(Vec3) -> bool) -> f32 {
    if !hidden(head) {
        return 0.0;
    }
    let (dx, dy) = (head.x - cam.x, head.y - cam.y);
    let k = AROUND_M / dx.hypot(dy).max(0.01);
    let around = [(-dy * k, dx * k, 0.0), (dy * k, -dx * k, 0.0), (0.0, 0.0, AROUND_M), (0.0, 0.0, -AROUND_M)];
    around.iter().filter(|(x, y, z)| hidden(Vec3::new(head.x + x, head.y + y, head.z + z))).count() as f32 / 4.0
}

/// A roof and walls all around `head` (`meets`: something stands between it and there).
fn is_tunnel(head: Vec3, meets: impl Fn(Vec3) -> bool) -> bool {
    let roof_within = |m: f32| meets(Vec3::new(head.x, head.y, head.z + m));
    roof_within(ROOF_M.end)
        && !roof_within(ROOF_M.start)
        && (0..SIDES)
            .filter(|&i| {
                let (s, c) = (i as f32 * std::f32::consts::TAU / SIDES as f32).sin_cos();
                meets(Vec3::new(head.x + c * WALLS_M, head.y + s * WALLS_M, head.z))
            })
            .count()
            >= CLOSED_SIDES
}

/// `hers`, `views`: interior she is in, interior of the camera (`Some(0)`: outside, `None`: unknown).
fn place(hidden: f32, hers: Option<u32>, views: Option<u32>, is_tunnel: impl Fn() -> bool) -> Place {
    let wall = match hers.zip(views) {
        Some((h, v)) if h != v => 1.0,
        Some((h, _)) if h != 0 => 0.0,
        _ => OUTDOOR_WALL,
    };
    let from_inside = hers == Some(0) && views.is_some_and(|v| v != 0);
    Place {
        wall: hidden * wall,
        dim: if from_inside { 1.0 - hidden * (1.0 - FROM_INSIDE) } else { 1.0 },
        echo_secs: if hers.is_some_and(|h| h != 0) {
            ROOM_ECHO_SECS
        } else if is_tunnel() {
            TUNNEL_ECHO_SECS
        } else {
            0.0
        },
        door: None,
        shut: false,
    }
}

