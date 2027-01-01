// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Non-blocking async NPC spawning pipeline for the game (`CREATE_PED_ASYNC`),
//! using verified zone-specific ambient female ped models and street-corner scenarios.
//!
//! Verified RVAs & constants (checked directly against the game's executable):
//! - `pin` strong-handle helper:   `+0x0381_A110`
//! - `unpin` strong-handle helper: `+0x0205_D410`
//! - `CREATE_PED_ASYNC` native:    `0x84FA_C91E_D5FE_7B56`
//! - `PED_TASK_TYPE_HASH`:         `0x50C4_00F3_3D4A_0D55`
//!
//! Zero blocking fibers: a pending async create task is pinned once and polled every frame
//! until its status byte at `+0x12` reaches `5` (done), then unpinned and extracted.

use std::cell::Cell;
use std::collections::HashSet;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::bootstrap::{
    Entity, MIN_USER_ADDR, NativeRuntime, TITLE_SIZE_OF_IMAGE, Vec3, check_prologue, is_callable_fn, is_committed_exec, is_readable,
    native_id, read_mem, scan_nearby_peds, scan_nearby_peds_matching, scan_nearby_vehicles_matching,
};
use crate::config::Config;
use crate::vehicle_interaction::is_police_vehicle_model;
use crate::world_watch::is_police_ped;
use crate::log_line;
use crate::spots::{self, Spot};
use crate::street_watch::{Alarm, DamageWatch};
use crate::voice_pack::VoicePool;
use crate::zones::{WeatherSeverity, ZoneDef, ZoneTier, classify_weather, effective_spawn_factor, is_hour_in_window, resolve_zone};

pub const RVA_TASK_PIN: usize = 0x0381_A110;
pub const RVA_TASK_UNPIN: usize = 0x0205_D410;

const PIN_PROLOGUE: [u8; 17] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x89,
    0xD7, 0x8B,
];
const UNPIN_PROLOGUE: [u8; 18] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x39,
    0x00, 0x48, 0x89,
];

/// The whole of the method that gives the program of a script thread (RVA 0x3DD2E0, read in the game).
const PROGRAM_GETTER: [u8; 24] = [
    0x48, 0x8B, 0x41, 0x48, 0x48, 0x83, 0xC0, 0x38, 0x48, 0x83, 0x78, 0xE0, 0x00, 0x48, 0x8D,
    0x40, 0xC8, 0x74, 0xF5, 0x48, 0x8B, 0x40, 0x08, 0xC3,
];

const PED_TASK_TYPE_HASH: u64 = 0x50C4_00F3_3D4A_0D55;
const OBJECT_TASK_TYPE_HASH: u64 = 0x5A67_CA80_1EB4_3EC7;
const GIVE_TASK_TYPE_HASH: u64 = 0x8DD8_5191_8FCD_CCA4;
const MAX_TASK_WAIT: f64 = 5.0;
/// A timed-out task is followed this long: a handle that never resolves would cost memory reads every
/// frame for the rest of the session.
const MAX_ABANDONED_WAIT: f64 = 120.0;

/// Female models of the street, motels and docks, adults only, seen on daylight portraits; list chosen by the user.
pub const LOW_TIER_MODELS: &[u64] = &[LOCAL_NIGHTLIFE_SEXY, HIPHOP_NIGHTLIFE, STREET_GLAM];

pub const NIGHTLIFE_MID_MODELS: &[u64] = &[LOCAL_NIGHTLIFE_SEXY, SUGARBABY_CASUAL, HIPHOP_NIGHTLIFE, STREET_GLAM];

pub const UPSCALE_VIP_MODELS: &[u64] = &[
    0x46F6_AEB3_1BF1_C3B7, // a_f_y_aa_sugarbaby_nightlife_mixed_mid_00
    0x2511_F824_A75A_F21E, // a_f_x_aa_promotergirl_nightlife_mixed_mid_00
    0x42F8_BE65_6D5B_90EA, // a_f_y_aa_nightlife_sexy_mixed_mid_00
];

const LOCAL_NIGHTLIFE_SEXY: u64 = 0x8050_969B_EB47_098F; // a_f_y_aa_localnightlife_sexy_mixed_mid_00
const SUGARBABY_CASUAL: u64 = 0x1048_F469_DBFD_C103; // a_f_y_aa_sugarbaby_casual_mixed_mid_00
const HIPHOP_NIGHTLIFE: u64 = 0xD7BE_F0BF_9AED_C957; // a_f_x_aa_hiphop_nightlife_mixed_mid_00
const STREET_GLAM: u64 = 0x5937_DFEB_3631_FAB4; // a_f_y_aa_touriststreetglamrefined_mixed_mixed_mid_00

/// Voice pool (skin tone) of every spawn model, so her `s_f_y_hooker_*` bank matches her look.
/// "seen" = light skin seen at night; the others come from daylight portraits.
///
/// Limit: `*_mixed_*` models draw their look per spawn (same key, light or dark skin on the
/// portraits) and no native of the table reads the skin of a spawned ped, so their pool is
/// the majority tone of the portraits and stays wrong for the minority looks.
pub const MODEL_VOICE_POOLS: &[(u64, VoicePool)] = &[
    (0xD4FA_421C_0848_E9BF, VoicePool::White), // s_f_x_pg_stripclubbarstaff_00 (seen: Port VC Docks)
    (0xA143_D8FB_75A6_9473, VoicePool::Black), // s_f_x_aa_barstaffthevault_00
    (0xFCEB_0D55_B80D_CC92, VoicePool::White), // s_f_y_aa_dancernine1nine_00
    (0xE40E_6405_A4E8_DE3C, VoicePool::White), // s_f_y_aa_dancernine1ninecuban_00
    (0x97E7_DFC2_839B_9C16, VoicePool::Black), // s_f_y_aa_bartendernine1nine_00
    (0xCEE5_DA99_4D27_1F5E, VoicePool::White), // s_f_x_aa_bartendergeneralsexy_00
    (0x8050_969B_EB47_098F, VoicePool::White), // a_f_y_aa_localnightlife_sexy_mixed_mid_00 (seen: Ocean Beach)
    (HIPHOP_NIGHTLIFE, VoicePool::Black), // two portraits
    (STREET_GLAM, VoicePool::Black), // two portraits
    (0x1048_F469_DBFD_C103, VoicePool::White), // a_f_y_aa_sugarbaby_casual_mixed_mid_00
    (0xCC48_5E52_9641_17DD, VoicePool::White), // a_f_y_aa_localbeachpop_sexy_mixed_mid_00
    (0x46F6_AEB3_1BF1_C3B7, VoicePool::White), // a_f_y_aa_sugarbaby_nightlife_mixed_mid_00
    (0x2511_F824_A75A_F21E, VoicePool::White), // a_f_x_aa_promotergirl_nightlife_mixed_mid_00
    (0x42F8_BE65_6D5B_90EA, VoicePool::White), // a_f_y_aa_nightlife_sexy_mixed_mid_00
];

/// Voice pool of `model_key`; `None` for a model outside `MODEL_VOICE_POOLS` (the caller logs it
/// and she stays silent: a voice is never guessed).
pub fn voice_pool_for_model(model_key: u64) -> Option<VoicePool> {
    MODEL_VOICE_POOLS.iter().find(|(k, _)| *k == model_key).map(|&(_, pool)| pool)
}

/// What a waiting scenario does with her phone (it conditions every phone line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhonePose {
    #[default]
    None,
    /// `stand@cellphone@camera@selfie@*`: phone in hand but no call.
    Screen,
    /// `stand@cellphone@female_a`, `stand@drink@cellphone@female_a`.
    Call,
}

pub fn phone_pose(scenario: u32) -> PhonePose {
    match scenario {
        0xA987_83F1 | 0xF65E_45FB | LEAN_PHONE => PhonePose::Call,
        0x966B_6182 => PhonePose::Screen,
        _ => PhonePose::None,
    }
}

/// The bar staff of the Delights, nowhere else.
const DELIGHTS_CABARET_MODELS: &[u64] = &[
    LOCAL_NIGHTLIFE_SEXY,
    HIPHOP_NIGHTLIFE,
    STREET_GLAM,
    0xD4FA_421C_0848_E9BF, // s_f_x_pg_stripclubbarstaff_00
];

/// Stage and bar outfits of these two clubs, by their doors only.
const NINE1NINE_VAULT_MODELS: &[u64] = &[
    0xFCEB_0D55_B80D_CC92, // s_f_y_aa_dancernine1nine_00
    0xE40E_6405_A4E8_DE3C, // s_f_y_aa_dancernine1ninecuban_00
    0x97E7_DFC2_839B_9C16, // s_f_y_aa_bartendernine1nine_00
    0xA143_D8FB_75A6_9473, // s_f_x_aa_barstaffthevault_00
];

const JACK_OF_HEARTS_MODELS: &[u64] = &[
    LOCAL_NIGHTLIFE_SEXY,
    SUGARBABY_CASUAL,
    HIPHOP_NIGHTLIFE,
    STREET_GLAM,
    0xCEE5_DA99_4D27_1F5E, // s_f_x_aa_bartendergeneralsexy_00
];

/// By the beach: a bikini top as well.
const BEACH_MODELS: &[u64] = &[
    LOCAL_NIGHTLIFE_SEXY,
    SUGARBABY_CASUAL,
    HIPHOP_NIGHTLIFE,
    STREET_GLAM,
    0xCC48_5E52_9641_17DD, // a_f_y_aa_localbeachpop_sexy_mixed_mid_00
];

/// Verified standing no-support waiting scenario pools per zone tier (`data.rpf` `stand`).
/// Zero wall-lean, bar-lean, curb-sit, or invisible-chair scenarios remain.
pub const LOW_TIER_WAITING_SCENARIOS: &[u32] = &[
    0x53C5_566F, // stand@smoke@female_a
    0xE6A2_2895, // stand@smoke@blunt@hiphop@female_a
    0x5C70_82E0, // stand@generic@gangvibe@female_a
    0x2409_64F6, // stand@armscrossed@female_a
    0xC631_5488, // stand@wait@female_a
    0xA987_83F1, // stand@cellphone@female_a
];

pub const NIGHTLIFE_MID_WAITING_SCENARIOS: &[u32] = &[
    0x08F5_2994, // stand@flirty@female_a
    0x2C16_D55C, // stand@dance@sexy@waiting@dancer@female_a
    0xEB18_4842, // stand dance techno sexy high female average
    0xF65E_45FB, // stand@drink@cellphone@female_a
    0xA987_83F1, // stand@cellphone@female_a
    0x219B_88D6, // stand@generic@female_a
];

pub const UPSCALE_VIP_WAITING_SCENARIOS: &[u32] = &[
    0x08F5_2994, // stand@flirty@female_a
    0x966B_6182, // stand@cellphone@camera@selfie@female_a
    0xF65E_45FB, // stand@drink@cellphone@female_a
    0x6559_1ABB, // stand stretch female average
    0xA987_83F1, // stand@cellphone@female_a
    0xC631_5488, // stand@wait@female_a
];

/// Which side of the vehicle the NPC approaches and stands at before boarding seat 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSide {
    /// Driver side (`-X` in vehicle local space, front-left window `0`, `window_lf`).
    Left,
    /// Passenger side (`+X` in vehicle local space, front-right window `1`, `window_rf`).
    Right,
}

impl WindowSide {
    /// Local vehicle X sign (`-1.0` left/driver side, `+1.0` right/passenger side).
    pub const fn sign_x(self) -> f32 {
        match self {
            Self::Left => -1.0,
            Self::Right => 1.0,
        }
    }

    /// The game's `ROLL_DOWN_WINDOW` / `ROLL_UP_WINDOW` index (`0` = FL, `1` = FR).
    pub const fn window_index(self) -> i32 {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }

    /// Priority list of vehicle bones to align the NPC's longitudinal Y coordinate with the front window.
    /// Verified in `levels.rpf/levels/americas/vehicles/vehicles_cars_sedan.rpf/buffalo6.zft`.
    pub const fn bone_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Left => &["window_lf", "seat_dside_f", "door_dside_f"],
            Self::Right => &["window_rf", "seat_pside_f", "door_pside_f"],
        }
    }
}

/// Model for a zone: the list of its tier, or its own when it has one. By the NINE1NINE and the Vault, the outfits of
/// these clubs six times out of ten.
pub fn pick_model_for_zone(zone: &ZoneDef, seed: u64) -> u64 {
    let pool = match zone.name.as_str() {
        "Delights Cabaret" => DELIGHTS_CABARET_MODELS,
        "NINE1NINE & The Vault" if (seed >> 32) % 10 < 6 => NINE1NINE_VAULT_MODELS,
        "Jack of Hearts" => JACK_OF_HEARTS_MODELS,
        "Ocean Beach" | "Vice Beach Boardwalk" | "Washington Beach" => BEACH_MODELS,
        _ => match zone.tier {
            ZoneTier::LowTier => LOW_TIER_MODELS,
            ZoneTier::NightlifeMid => NIGHTLIFE_MID_MODELS,
            ZoneTier::UpscaleVip => UPSCALE_VIP_MODELS,
        },
    };
    pool[(seed as usize) % pool.len()]
}

/// `lean wall back cellphone female average`.
pub const LEAN_PHONE: u32 = 0x289A_69E5;
/// Leaning poses, only at the game's own points for them (all but the phone: with `lean_poses`): back to the wall, same looking around, same on the
/// phone, against a post on the left, on the right.
const LEAN_POSES: [u32; 5] = [0xC5B2_C76A, 0xBCCE_7A16, LEAN_PHONE, 0xA6E5_EC27, 0xF9AB_6F11];
/// Farther than this from her point, or turned away, there is nothing to lean on.
const LEAN_REACH_M: f32 = 0.3;

/// `true` when `pose` leans against a wall or pole (she should not spin around on the spot).
pub fn is_lean_pose(pose: u32) -> bool {
    LEAN_POSES.contains(&pose)
}

/// The game's own heading there, when she may lean at a point of that kind: on the phone, or `all` the list, and her face to the road.
fn lean_heading(all: bool, kind: u32, point: Option<f32>, to_road: f32) -> Option<f32> {
    point.filter(|h| (kind == LEAN_PHONE || all && LEAN_POSES.contains(&kind)) && (h - to_road).cos() > 0.0)
}

/// Back at her place: the same pose, on her feet when the wall or the post is out of reach.
pub fn pose_at_home(pose: u32, dist: f32, turned: bool) -> u32 {
    if !LEAN_POSES.contains(&pose) || (turned && dist <= LEAN_REACH_M) {
        pose
    } else if pose == LEAN_PHONE {
        0xA987_83F1
    } else {
        0xC631_5488
    }
}

pub fn waiting_scenarios_for_tier(tier: ZoneTier) -> &'static [u32] {
    match tier {
        ZoneTier::LowTier => LOW_TIER_WAITING_SCENARIOS,
        ZoneTier::NightlifeMid => NIGHTLIFE_MID_WAITING_SCENARIOS,
        ZoneTier::UpscaleVip => UPSCALE_VIP_WAITING_SCENARIOS,
    }
}

/// Picks a waiting scenario for `tier`, preferring a pose not already used by another active NPC
/// so simultaneous street NPCs display visibly varied waiting animations.
pub fn pick_waiting_scenario(tier: ZoneTier, seed: u64, used_scenarios: &[u32]) -> u32 {
    let pool = waiting_scenarios_for_tier(tier);
    let start = (seed as usize) % pool.len();
    for off in 0..pool.len() {
        let cand = pool[(start + off) % pool.len()];
        if !used_scenarios.contains(&cand) {
            return cand;
        }
    }
    pool[start]
}

/// Computes the exact RAGE heading (radians) for an NPC standing at `side` of a vehicle
/// facing `veh_heading_rad` so she faces inward toward the open front window.
pub fn window_lean_heading(veh_heading_rad: f32, side: WindowSide) -> f32 {
    let delta = match side {
        WindowSide::Right => std::f32::consts::FRAC_PI_2,
        WindowSide::Left => -std::f32::consts::FRAC_PI_2,
    };
    (veh_heading_rad + delta).rem_euclid(std::f32::consts::TAU)
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_teb_tls_array() -> usize {
    let ptr: u64;
    unsafe {
        std::arch::asm!(
            "mov {}, gs:[0x58]",
            out(reg) ptr,
            options(nostack, readonly, preserves_flags)
        );
    }
    ptr as usize
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
unsafe fn read_teb_tls_array() -> usize {
    0
}

fn in_title_image(base: usize, ptr: usize) -> bool {
    base >= MIN_USER_ADDR
        && ptr >= base
        && ptr < base.saturating_add(TITLE_SIZE_OF_IMAGE as usize)
}

/// Bytes of a task record.
const RECORD_LEN: usize = 136;

/// Index of the task record of type `hash` among `count` records at `recs`. The whole table is checked
/// once: one `VirtualQuery` per record froze the game when the type is in none of the modules.
fn find_task_record(recs: usize, count: u32, hash: u64) -> Option<u32> {
    let whole = is_readable(recs, count as usize * RECORD_LEN);
    (0..count).find(|&k| {
        let addr = recs + k as usize * RECORD_LEN + 0x10;
        // SAFETY: inside the range checked above.
        (if whole { Some(unsafe { (addr as *const u64).read_unaligned() }) } else { read_mem(addr) }) == Some(hash)
    })
}

#[derive(Default)]
struct TlsScriptLocator {
    /// Which TLS block of the thread is the game's.
    slot: Option<usize>,
    /// Where the ped task was last found.
    ped_token: u32,
}

impl TlsScriptLocator {
    fn tls_block_at(slot: usize) -> Option<usize> {
        let arr = unsafe { read_teb_tls_array() };
        if arr < MIN_USER_ADDR {
            return None;
        }
        let blk = read_mem::<usize>(arr.checked_add(slot * 8)?)?;
        (blk >= MIN_USER_ADDR).then_some(blk)
    }

    fn program_via_slot(base: usize, slot: usize) -> Option<u64> {
        let blk = Self::tls_block_at(slot)?;
        let ctx = read_mem::<usize>(blk.checked_add(0x1478)?)?;
        if ctx < MIN_USER_ADDR {
            return None;
        }
        let vt = read_mem::<usize>(ctx)?;
        if !in_title_image(base, vt) {
            return None;
        }
        let f4 = read_mem::<usize>(vt.checked_add(0x20)?)?;
        if !in_title_image(base, f4) || !is_committed_exec(f4, 16) || !check_prologue(f4, &PROGRAM_GETTER) {
            return None;
        }
        let getter: unsafe extern "C" fn(usize) -> u64 = unsafe { std::mem::transmute(f4) };
        let prog = unsafe { getter(ctx) };
        if prog < MIN_USER_ADDR as u64 {
            return None;
        }
        let count = read_mem::<u32>((prog as usize).checked_add(0x144)?)?;
        let tab = read_mem::<usize>((prog as usize).checked_add(0x148)?)?;
        if count == 0 || !is_readable(tab, 24) {
            return None;
        }
        Some(prog)
    }

    /// The game's block is the one that leads to a script program. Its `_tls_index` does not tell: the loader sets it to 0 and
    /// redirects the game's own reads.
    fn current_program(&mut self, base: usize) -> Option<u64> {
        if let Some(p) = self.slot.and_then(|slot| Self::program_via_slot(base, slot)) {
            return Some(p);
        }
        let (slot, prog) = (0..128).find_map(|slot| Self::program_via_slot(base, slot).map(|p| (slot, p)))?;
        self.slot = Some(slot);
        Some(prog)
    }

    fn game_tls_block(&mut self, base: usize) -> Option<usize> {
        if self.slot.is_none() {
            self.current_program(base)?;
        }
        Self::tls_block_at(self.slot?)
    }

    fn resolve_ped_task_token(&mut self, base: usize) -> Option<u32> {
        self.ped_token = Self::token_in(self.current_program(base)? as usize, self.ped_token, PED_TASK_TYPE_HASH)?;
        Some(self.ped_token)
    }

    /// Token of the task of type `hash` in the script program at `prog`. `last`: where it was last time, looked at first; the record
    /// itself tells whether it still is (another program may have taken the same address).
    fn token_in(prog: usize, last: u32, hash: u64) -> Option<u32> {
        let count = read_mem::<u32>(prog + 0x144)?;
        let tab = read_mem::<usize>(prog + 0x148)?;
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct RangeEntry {
            module: u64,
            _x: u64,
            first: u32,
            end: u32,
        }
        // Records, first token and number of each module.
        let modules: Vec<(usize, u32, u32)> = (0..count.min(64) as usize)
            .filter_map(|i| {
                let e = read_mem::<RangeEntry>(tab + i * 24)?;
                let recs = read_mem::<usize>((e.module as usize).checked_add(0x30)?)?;
                (recs >= MIN_USER_ADDR && e.end > e.first).then(|| (recs, e.first, (e.end - e.first).min(16_384)))
            })
            .collect();
        let still = modules.iter().any(|&(recs, first, n)| {
            last.checked_sub(first)
                .is_some_and(|k| k < n && find_task_record(recs + k as usize * RECORD_LEN, 1, hash).is_some())
        });
        if still {
            return Some(last);
        }
        modules.iter().find_map(|&(recs, first, n)| find_task_record(recs, n, hash).map(|k| first + k))
    }

    fn resolve_strong_handle(&mut self, base: usize, handle: u32) -> Option<usize> {
        let blk = self.game_tls_block(base)?;
        let ctx = read_mem::<usize>(blk.checked_add(0x1470)?)?;
        let slots = read_mem::<usize>(ctx.checked_add(0x1610)?)?;
        let stride = read_mem::<u32>(ctx.checked_add(0x161C)?)? as usize;
        if slots < MIN_USER_ADDR || stride == 0 || stride > 64 {
            return None;
        }
        let idx = ((handle >> 4) & 0x00FF_FFFF) as usize;
        let v = read_mem::<u64>(slots.checked_add(idx.checked_mul(stride)?)?)?;
        let addr = (v & 0x00FF_FFFF_FFFF_FFFF) as usize;
        (addr >= MIN_USER_ADDR).then_some(addr)
    }
}

struct PendingSpawn {
    holder: [u64; 4],
    /// Of `NpcSpawner::clock`.
    since: f64,
    zone: Arc<ZoneDef>,
    model_key: u64,
    spawn_pos: Vec3,
    road: Vec3,
    heading: f32,
    waiting_scenario: u32,
}

pub const RETURN_HOME_ARRIVE_DIST_M: f32 = 0.85;
pub const RETURN_HOME_TIMEOUT_SECS: f32 = 18.0;
pub const POST_RETURN_COOLDOWN_SECS: f32 = 15.0;
/// Longest wait (stop, then turn) for her home heading before her scenario restarts anyway.
/// Half a turn takes 2.8 s at 1.3 rad/s, after up to 1 s to stand still (measured).
pub const HOME_TURN_MAX_SECS: f32 = 5.0;
/// She only turns once nearly stopped: turning while she still glides reads as walking backwards.
pub const TURN_MAX_SPEED_MPS: f32 = 0.3;
/// Turn rate (rad/s) used instead of an instant `SET_ENTITY_HEADING` snap: 180 deg in ~0.9 s.
pub const HEADING_TURN_RATE_RAD_S: f32 = 3.5;

/// One rate-limited turn step from `current` toward `target` (radians): `(new heading, |offset left|)`.
pub fn turn_heading_step(current: f32, target: f32, max_step: f32) -> (f32, f32) {
    use std::f32::consts::{PI, TAU};
    let off = (target - current + PI).rem_euclid(TAU) - PI;
    if !off.is_finite() || off.abs() <= max_step {
        return (target.rem_euclid(TAU), 0.0);
    }
    ((current + max_step * off.signum()).rem_euclid(TAU), off.abs() - max_step)
}
/// Maximum allowed vertical offset between player and spawned street NPC (prevents rooftop spawns).
pub const MAX_SPAWN_DELTA_Z_M: f32 = 3.5;

/// Two women of the mod stand at least this far apart.
pub const WOMEN_APART_M: f32 = 22.0;
/// Where two women sometimes wait together: the only zones with places for two, by the tour of 24/12/2026.
const ZONES_FOR_TWO: [&str; 4] = ["Stockyard", "Jack of Hearts", "NINE1NINE & The Vault", "Tamarro Bar"];
/// One appearance in this many is of two women, when the places around allow it.
const FOR_TWO_IN: u64 = 2;
/// Odds of a draw in a district of weight 1, by a dry night.
const DRAW_ODDS: f32 = 0.75;

/// The woman a second one joins: her place, an already-validated partner spot, model, and district.
#[derive(Clone)]
struct Mate {
    spot: Spot,
    partner: Option<Spot>,
    model_key: u64,
    zone: Arc<ZoneDef>,
}

/// A search for a place. It goes on over several frames: the rays of all the places in one would be felt.
struct Hunt {
    mate: Option<Mate>,
    /// The road ahead of him, empty when he does not drive.
    way: Vec<Vec3>,
    /// Not looked at yet, the most promising first.
    left: std::vec::IntoIter<Spot>,
    good: Vec<Spot>,
    no: Vec<spots::SpotReject>,
    why: String,
    last: Instant,
    /// Its longest frame.
    worst: Duration,
}

impl Hunt {
    /// One frame of it: up to `GROUNDS_A_FRAME` places on the ground (`edge`), the rays of one (`check`). `true`: it is over.
    fn look(&mut self, edge: impl Fn(&Spot) -> Option<f32>, check: impl Fn(&Spot) -> Result<(), spots::SpotReject>) -> bool {
        let mut probed = 0usize;
        for s in self.left.by_ref() {
            // Cheap spatial pre-filter before running ~100 ground probes in `edge(&s)`.
            if let Some(m) = self.mate.as_ref()
                && (!spots::TOGETHER_M.contains(&m.spot.pos.dist_2d(s.pos))
                    || (m.spot.pos.z - s.pos.z).abs() > 1.5)
            {
                continue;
            }
            probed += 1;
            if let Some(edge_m) = edge(&s) {
                let s = Spot { edge: edge_m, ..s };
                if self.mate.as_ref().is_none_or(|m| spots::side_by_side(&m.spot, &s)) {
                    match check(&s) {
                        Ok(()) => self.good.push(s),
                        Err(e) => self.no.push(e),
                    }
                    break;
                }
            }
            if probed >= GROUNDS_A_FRAME {
                break;
            }
        }
        self.left.len() == 0 || self.good.len() + self.no.len() >= spots::RAY_TRIES
    }
}

/// Left alone for longer (an encounter, another zone), a search is dropped.
const HUNT_GAP: Duration = Duration::from_secs(1);
/// Places whose ground is looked at in one frame, until one is worth the rays.
const GROUNDS_A_FRAME: usize = 4;

/// Nobody within 22 m of `p`, but the woman she joins: at her own place, not on her way somewhere.
fn far_from_the_others(others: &[Vec3], p: Vec3, mate: Option<&Mate>) -> bool {
    others.iter().all(|o| o.dist_2d(p) >= WOMEN_APART_M || mate.is_some_and(|m| o.dist_2d(m.spot.pos) < 1.0))
}

/// Both must fit in the limit.
/// The district she belongs to: her friend's, else that of her place, else the player's.
fn zone_of_spot(at: Vec3, mate: Option<&Mate>, his: &ZoneDef, cfg: &Config) -> Arc<ZoneDef> {
    mate.map_or_else(|| Arc::new(resolve_zone(at.x, at.y, cfg).unwrap_or_else(|| his.clone())), |m| m.zone.clone())
}

fn may_be_two(zone: &ZoneDef, room: usize, roll: u64) -> bool {
    room >= 2 && ZONES_FOR_TWO.contains(&zone.name.as_str()) && roll.is_multiple_of(FOR_TWO_IN)
}

/// The first pair of `good` spots that stand side by side.
fn place_pair_for_two(good: &[Spot]) -> Option<(Spot, Spot)> {
    good.iter()
        .find_map(|&a| good.iter().find(|&&b| spots::side_by_side(&a, &b)).map(|&b| (a, b)))
}

/// Another model than hers: another outfit too.
fn another_model(zone: &ZoneDef, hers: Option<u64>, mut seed: impl FnMut() -> u64) -> Option<u64> {
    (0..20).map(|_| pick_model_for_zone(zone, seed())).find(|&m| Some(m) != hers)
}

/// Assumed, not measured: closer than this, somebody is in her place; and on the same level, a body on the ground included
/// (someone on his feet is 1 m above it).
const OCCUPIED_M: f32 = 1.5;
const SAME_LEVEL_M: f32 = 1.5;

/// One of these `people` stands or lies at `p`, whether or not he uses the game's point. `rides`: he is in a vehicle, he does not count.
pub fn someone_at(people: &[Vec3], p: Vec3, rides: impl Fn(Vec3) -> bool) -> bool {
    people.iter().any(|&w| w.dist_2d(p) < OCCUPIED_M && (w.z - p.z - 1.0).abs() < SAME_LEVEL_M && !rides(w))
}

/// Seen from above his head: a vehicle's roof, or someone who sits in one. No answer: he does not ride.
fn rides(rt: &NativeRuntime, at: Vec3) -> bool {
    rt.ray_entity(Vec3::new(at.x, at.y, at.z + 1.8), at).is_some_and(|e| rt.is_entity_a_vehicle(e) || rt.is_ped_in_any_vehicle(e))
}

/// Somebody came to `p` while the hidden `ped` was loading there.
fn place_lost(rt: &NativeRuntime, ped: Entity, p: Vec3) -> bool {
    // The closest one to her is herself.
    let near = scan_nearby_peds(rt.base(), rt.get_entity_coords(ped), 4.0, usize::MAX);
    let mut people: Vec<Vec3> = near.into_iter().skip(1).map(|w| w.pos).collect();
    let him = rt.player_ped_id();
    if !rt.is_ped_in_any_vehicle(him) {
        people.push(rt.get_entity_coords(him));
    }
    someone_at(&people, p, |w| rides(rt, w))
}

/// Pure vertical gate preventing `GET_SAFE_COORD_FOR_PED` rooftop/overpass placements.
pub fn is_valid_spawn_delta_z(spawn_z: f32, player_z: f32) -> bool {
    spawn_z.is_finite() && player_z.is_finite() && (spawn_z - player_z).abs() <= MAX_SPAWN_DELTA_Z_M
}

/// Sidewalk band around the closest vehicle node: closer is the carriageway, farther is a
/// vacant lot / deep parking.
pub const SIDEWALK_MIN_ROAD_DIST_M: f32 = 2.5;
pub const SIDEWALK_MAX_ROAD_DIST_M: f32 = 15.0;
/// Maximum vertical offset between the spawn point and its road node (roofs, bridges, overhangs).
pub const MAX_SPAWN_NODE_DZ_M: f32 = 2.0;
/// Natural yaw toward the side oncoming traffic arrives from (30°, radians).
pub const TRAFFIC_FACING_BIAS_RAD: f32 = 30.0 * std::f32::consts::PI / 180.0;
/// Driving faster than this, he only meets women ahead of him.
const AHEAD_ONLY_MPS: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SidewalkReject {
    NoRoadNode,
    TooCloseToRoad(f32),
    TooFarFromRoad(f32),
    NodeDeltaZ(f32),
    PlayerDeltaZ(f32),
}

/// Pure sidewalk-band gate: returns the 2D distance to the road node when the point lies in a
/// credible kerbside band and on the same level as both the road and the player.
pub fn sidewalk_band_gate(spawn: Vec3, node: Vec3, player_z: f32) -> Result<f32, SidewalkReject> {
    let d = spawn.dist_2d(node);
    if !d.is_finite() {
        return Err(SidewalkReject::NoRoadNode);
    }
    if d < SIDEWALK_MIN_ROAD_DIST_M {
        return Err(SidewalkReject::TooCloseToRoad(d));
    }
    if d > SIDEWALK_MAX_ROAD_DIST_M {
        return Err(SidewalkReject::TooFarFromRoad(d));
    }
    let dz_node = (spawn.z - node.z).abs();
    if dz_node.is_nan() || dz_node > MAX_SPAWN_NODE_DZ_M {
        return Err(SidewalkReject::NodeDeltaZ(dz_node));
    }
    if !is_valid_spawn_delta_z(spawn.z, player_z) {
        return Err(SidewalkReject::PlayerDeltaZ((spawn.z - player_z).abs()));
    }
    Ok(d)
}

/// RAGE heading (radians, `fx = -sin(h)`, `fy = cos(h)`) from `spawn` toward the road node.
pub fn road_facing_heading(spawn: Vec3, node: Vec3) -> f32 {
    (-(node.x - spawn.x))
        .atan2(node.y - spawn.y)
        .rem_euclid(std::f32::consts::TAU)
}

/// `GET_CLOSEST_VEHICLE_NODE_WITH_HEADING` output as radians: values beyond one turn are
/// treated as degrees (original convention), non-finite values are discarded.
pub fn normalize_node_heading(raw: f32) -> Option<f32> {
    if !raw.is_finite() || raw.abs() > 720.0 {
        return None;
    }
    let rad = if raw.abs() > std::f32::consts::TAU + 0.01 {
        raw.to_radians()
    } else {
        raw
    };
    Some(rad.rem_euclid(std::f32::consts::TAU))
}

/// Side oncoming traffic arrives from per the node heading, for an NPC facing `road_heading`:
/// `Some(true)` = from her left, `Some(false)` = from her right, `None` = node heading not
/// tangent to the kerb (corner / junction node), so unusable.
pub fn node_traffic_from_left(road_heading: f32, node_heading_rad: f32) -> Option<bool> {
    let (fx, fy) = (-road_heading.sin(), road_heading.cos());
    let (cx, cy) = (-node_heading_rad.sin(), node_heading_rad.cos());
    // Road tangent must be within 50° of perpendicular to her facing.
    if (fx * cx + fy * cy).abs() > 0.64 {
        return None;
    }
    // Her left is `f` rotated +90° (`(-fy, fx)`); cars arrive from `-c`.
    Some((-fy) * (-cx) + fx * (-cy) > 0.0)
}

/// Waiting heading: facing the road, turned `TRAFFIC_FACING_BIAS_RAD` toward the arriving
/// traffic. Right-hand traffic (Leonida): the kerbside lane arrives from her left (`+bias`).
/// The node heading of a two-way road does not tell which lane it describes and no verified
/// one-way flag exists, so the left bias is kept by default.
pub fn traffic_biased_heading(road_heading: f32) -> f32 {
    (road_heading + TRAFFIC_FACING_BIAS_RAD).rem_euclid(std::f32::consts::TAU)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnHomeStep {
    KeepWalking,
    Arrived,
    TimedOut,
}

/// Pure decision step for an NPC walking back to her initial spawn position after a refusal.
pub fn step_return_home(dist_2d: f32, elapsed: f32, limit: f32) -> ReturnHomeStep {
    if dist_2d.is_finite() && dist_2d <= RETURN_HOME_ARRIVE_DIST_M {
        return ReturnHomeStep::Arrived;
    }
    if elapsed >= limit {
        return ReturnHomeStep::TimedOut;
    }
    ReturnHomeStep::KeepWalking
}

#[derive(Debug, Clone)]
pub struct ActiveStreetNpc {
    pub ped: Entity,
    /// Shared: read every frame while she is the candidate.
    pub zone: Arc<ZoneDef>,
    pub waiting_scenario: u32,
    /// Seconds left before this NPC may refuse the player again (per-NPC, B5).
    pub refusal_cooldown: f32,
    /// Seconds left during which she does not forgive an insult or a shove.
    pub offended_secs: f32,
    /// She has had enough of this one (`true`: Lucia) for good.
    pub had_enough_of: Option<bool>,
    /// He said no or nothing at the window: she does not come again by herself until his car has gone.
    pub waits_for_a_call: bool,
    /// Memorized initial spawn / street-scenario position and heading (radians).
    pub home_pos: Vec3,
    pub home_heading: f32,
    /// `true` while walking back to `(home_pos, home_heading)` after returning to the street.
    pub returning_home: bool,
    pub return_home_elapsed: f32,
    /// Seconds after which she gives up her spot.
    pub return_home_limit: f32,
    pub walk: crate::walk::Walk,
    /// Post-return cooldown during which this NPC ignores approach/honk re-triggers.
    pub post_return_cooldown: f32,
    /// Seconds left of the animated turn to `home_heading` before her scenario restarts (0 = none).
    pub home_turn_secs: f32,
    /// Hits received since she stands there.
    pub damage: DamageWatch,
    pub alarm: Alarm,
    /// Seconds left during which she keeps looking at a player who bothers her.
    pub stare_secs: f32,
    /// The road she faces.
    pub road: Vec3,
    /// The empty car before her, and for how long.
    pub parked: (Entity, f32),
    /// Phone-call animation state while she is in a `PhoneTalk` conversation.
    pub phone_call: crate::held::PhoneCall,
}

impl ActiveStreetNpc {
    /// He may call her: not on her way back to her spot, nor just back from an encounter.
    pub fn open_to_him(&self) -> bool {
        !self.returning_home && self.post_return_cooldown <= 0.0
    }
}

/// Posted officers are common: a wider radius would empty whole districts.
const FOOT_POLICE_SPAWN_RADIUS_M: f32 = 25.0;
/// After this many visible candidate points in a row, spawn anyway (no infinite deferral).
const MAX_VISIBLE_SPAWN_RETRIES: u8 = 3;
/// Maximum extra lead distance (m) added ahead while driving so async streaming finishes before arrival.
const SPEED_LEAD_MAX_M: f32 = 35.0;
/// Streaming lead time (s) multiplied by vehicle speed.
const SPEED_LEAD_SECS: f32 = 1.5;

/// While streaming asynchronously, the player may have driven right up to her point.
/// Never reveal her visibly on screen inside `min_dist`.
pub fn reveal_too_close(visible: Option<bool>, dist_2d: f32, min_dist: f32, prefer_offscreen: bool) -> bool {
    prefer_offscreen && visible == Some(true) && dist_2d.is_finite() && dist_2d < min_dist
}

/// Minimum spawn distance (m), pushed farther ahead while driving so the ped finishes streaming
/// before the player reaches her block.
pub fn effective_spawn_min_dist(spawn_distance_min: f32, despawn_distance: f32, speed_mps: f32) -> f32 {
    let lead = if speed_mps > AHEAD_ONLY_MPS {
        (speed_mps * SPEED_LEAD_SECS).min(SPEED_LEAD_MAX_M)
    } else {
        0.0
    };
    let cap = (despawn_distance * 0.85 - 20.0).max(spawn_distance_min);
    (spawn_distance_min + lead).min(cap)
}

/// Pure spawn-site gate (B5): `Err(cooldown)` when the spawn must be deferred.
pub fn spawn_site_gate(
    police_nearby: bool,
    gunfire_nearby: bool,
    visible: Option<bool>,
    prefer_offscreen: bool,
    visible_retries: u8,
) -> Result<(), f32> {
    if police_nearby {
        return Err(12.0);
    }
    if gunfire_nearby {
        return Err(15.0);
    }
    if prefer_offscreen && visible == Some(true) && visible_retries < MAX_VISIBLE_SPAWN_RETRIES {
        return Err(1.5);
    }
    Ok(())
}

/// By a dry night, a district where nobody waits always gets its first woman: no draw, no wait between two.
pub fn first_always_comes(hour: u8, rain_level: f32, weather_hash: u32, cfg: &Config) -> bool {
    is_hour_in_window(hour, cfg.active_start_hour, cfg.active_end_hour) && classify_weather(rain_level, weather_hash) == WeatherSeverity::Dry
}

/// Another draw at every launch.
pub fn launch_seed() -> u64 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    (nanos ^ 0x9E37_79B9_7F4A_7C15).max(1)
}

/// Delay after a search without a good place; shorter on the move: he passes the places by.
const NO_SPOT_SECS: f32 = 3.0;
const NO_SPOT_MOVING_SECS: f32 = 1.5;

/// From this far, a woman who appears in the view is too small to be noticed (assumed, not measured).
const POP_UNSEEN_M: f32 = 90.0;
/// The road ahead is followed by steps of this length, from one road node to the next.
const WAY_STEP_M: f32 = 15.0;
/// She is on his way this close to it: both pavements of a wide street.
const WAY_SIDE_M: f32 = 20.0;

/// The road he drives on, up to `far` metres ahead; a crossing is passed straight on. `node`: the closest road node and its heading.
fn way_ahead(from: Vec3, heading_rad: f32, far: f32, node: impl Fn(Vec3) -> Option<(Vec3, f32)>) -> Vec<Vec3> {
    let (mut way, mut at, mut dir) = (vec![from], from, heading_rad);
    for _ in 0..(far / WAY_STEP_M).ceil() as usize {
        let to = Vec3::new(at.x - dir.sin() * WAY_STEP_M, at.y + dir.cos() * WAY_STEP_M, at.z);
        let Some((n, h)) = node(to).filter(|(n, _)| n.dist_2d(to) <= WAY_STEP_M && (n.z - at.z).abs() <= MAX_SPAWN_DELTA_Z_M) else { break };
        // A node has the heading of one of the two directions.
        let turn = normalize_node_heading(h).map(|h| (h - dir + FRAC_PI_2).rem_euclid(PI) - FRAC_PI_2);
        let gone = (at.x - n.x) * dir.sin() + (n.y - at.y) * dir.cos();
        match turn {
            Some(t) if t.abs() <= FRAC_PI_4 && gone >= WAY_STEP_M / 3.0 => (at, dir) = (n, dir + t),
            _ => at = to,
        }
        way.push(at);
    }
    way
}

fn on_the_way(way: &[Vec3], p: Vec3) -> bool {
    way.windows(2).any(|w| {
        let (dx, dy) = (w[1].x - w[0].x, w[1].y - w[0].y);
        let t = (((p.x - w[0].x) * dx + (p.y - w[0].y) * dy) / (dx * dx + dy * dy).max(1e-3)).clamp(0.0, 1.0);
        p.dist_2d(Vec3::new(w[0].x + dx * t, w[0].y + dy * t, p.z)) <= WAY_SIDE_M
    })
}

/// A place, to 10 cm.
fn place_key(p: Vec3) -> [i32; 3] {
    [p.x, p.y, p.z].map(|v| (v * 10.0).round() as i32)
}

pub struct NpcSpawner {
    tls: TlsScriptLocator,
    pending: Option<PendingSpawn>,
    cooldown_secs: f32,
    /// What is left of the delay between two women: the first of a district does not wait for it.
    rhythm_secs: f32,
    rng_state: u64,
    pin_verified: Option<bool>,
    visible_retries: u8,
    /// Plain ped in creation: `(task holder, start)`.
    raw_pending: Option<([u64; 4], f64)>,
    /// Game time (s) since the first creation could begin: it stops while the game is paused.
    clock: f64,
    /// Weapons on their way ([`Self::give_weapon`]).
    gifts: Vec<([u64; 4], f64)>,
    /// It only makes objects ([`Self::begin_prop`]).
    props: bool,
    /// Timed-out tasks: the game may still finish them, their hidden ped is then deleted.
    abandoned: Vec<([u64; 4], f64)>,
    /// The game's points women stand on, closed to passers-by meanwhile: `(point, position)`.
    taken: Vec<(u64, Vec3)>,
    /// She waits for a second one.
    mate: Option<Mate>,
    hunt: Option<Hunt>,
    /// Places found at a street corner: the roads do not move, and a search only looks at so many places.
    corners: HashSet<[i32; 3]>,
}

impl NpcSpawner {
    pub fn new() -> Self {
        Self {
            tls: TlsScriptLocator::default(),
            pending: None,
            cooldown_secs: 0.0,
            rhythm_secs: 0.0,
            rng_state: launch_seed(),
            pin_verified: None,
            visible_retries: 0,
            raw_pending: None,
            clock: 0.0,
            gifts: Vec::new(),
            props: false,
            abandoned: Vec::new(),
            taken: Vec::new(),
            mate: None,
            hunt: None,
            corners: HashSet::new(),
        }
    }

    fn next_rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_rand_unit(&mut self) -> f32 {
        ((self.next_rand() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn ensure_pin_helpers(&mut self, base: usize) -> Option<(usize, usize)> {
        let pin_addr = base.checked_add(RVA_TASK_PIN)?;
        let unpin_addr = base.checked_add(RVA_TASK_UNPIN)?;
        let ok = *self.pin_verified.get_or_insert_with(|| {
            let valid = is_callable_fn(pin_addr, &PIN_PROLOGUE)
                && is_callable_fn(unpin_addr, &UNPIN_PROLOGUE);
            if !valid {
                log_line(format_args!(
                    "npc_spawn: pin/unpin prologue mismatch; async ped spawning disabled safely"
                ));
            }
            valid
        });
        ok.then_some((pin_addr, unpin_addr))
    }

    pub fn set_cooldown(&mut self, secs: f32) {
        self.cooldown_secs = secs.max(2.0);
        self.rhythm_secs = 0.0;
    }

    /// Starts a plain ped (no street scenario): see [`Self::poll_plain`].
    pub fn begin_plain(&mut self, rt: &NativeRuntime, model_key: u64, pos: Vec3, heading: f32) -> bool {
        if self.pending.is_some() || self.raw_pending.is_some() {
            return false;
        }
        self.raw_pending = self.create_task(rt, model_key, pos, heading).map(|h| (h, self.clock));
        self.raw_pending.is_some()
    }

    /// Starts an object, with a spawner that makes nothing else: see [`Self::poll_plain`].
    pub fn begin_prop(&mut self, rt: &NativeRuntime, model_key: u64, pos: Vec3) -> bool {
        if self.raw_pending.is_some() || !rt.has_native(native_id::CREATE_OBJECT_ASYNC) {
            return false;
        }
        self.props = true;
        self.raw_pending = self.create_prop_task(rt, model_key, pos).map(|h| (h, self.clock));
        self.raw_pending.is_some()
    }

    /// One weapon (`WEAPONSPEC_*` key), as the game's own cheats give it; there a few frames later.
    pub fn give_weapon(&mut self, rt: &NativeRuntime, ped: Entity, weapon: u32) {
        if rt.has_native(native_id::GIVE_ITEM_TO_PED_ASYNC)
            && let Some(holder) = self.create_gift_task(rt, ped, weapon)
        {
            self.gifts.push((holder, self.clock));
        }
    }

    /// The request (cells 2 to 7): `+0x10` the weapon, `+0x18` 2 (the usual quantity), `+0x1C` -1, `+0x24` joaat("Default").
    fn create_gift_task(&mut self, rt: &NativeRuntime, ped: Entity, weapon: u32) -> Option<[u64; 4]> {
        let base = rt.base();
        let (pin_addr, _) = self.ensure_pin_helpers(base)?;
        let token = TlsScriptLocator::token_in(self.tls.current_program(base)? as usize, 0, GIVE_TASK_TYPE_HASH)?;
        let cells = [ped.a, ped.b, 0, 0, u64::from(weapon), 0xFFFF_FFFF_0000_0002, 0xE4DF_46D5_0000_0000, 0, 0, u64::from(token)];
        pin_task(pin_addr, rt.call_raw(native_id::GIVE_ITEM_TO_PED_ASYNC, &cells)?[0] as usize)
    }

    /// 11 cells of `CREATE_OBJECT_ASYNC`: `[modelKey, pos.xy, pos.z, false, true, 0, false, false, 0, 0, token]`.
    fn create_prop_task(&mut self, rt: &NativeRuntime, model_key: u64, pos: Vec3) -> Option<[u64; 4]> {
        let base = rt.base();
        let (pin_addr, _) = self.ensure_pin_helpers(base)?;
        let token = TlsScriptLocator::token_in(self.tls.current_program(base)? as usize, 0, OBJECT_TASK_TYPE_HASH)?;
        let p = pos.to_cells();
        let cells = [model_key, p[0], p[1], 0, 1, 0, 0, 0, 0, 0, u64::from(token)];
        pin_task(pin_addr, rt.call_raw(native_id::CREATE_OBJECT_ASYNC, &cells)?[0] as usize)
    }

    /// `Some(Ok(ped))` once created and made visible.
    pub fn poll_plain(&mut self, rt: &NativeRuntime) -> Option<Result<Entity, &'static str>> {
        self.raw_pending?;
        let out = self.poll_task(rt.base())?;
        self.raw_pending = None;
        if let Ok(ped) = out {
            rt.set_entity_visible(ped, true);
        }
        Some(out)
    }

    /// Status of the pending create task; `None` while it still streams.
    fn poll_task(&mut self, base: usize) -> Option<Result<Entity, &'static str>> {
        let (mut holder, since) = self.pending.as_ref().map(|p| (p.holder, p.since)).or(self.raw_pending)?;
        let done = self.task_result(base, &mut holder);
        if done.is_none() && self.clock - since >= MAX_TASK_WAIT {
            // Do not unpin an unfinished GC task (would corrupt script heap): `sweep_abandoned` keeps it.
            self.abandoned.push((holder, self.clock));
            return Some(Err("timed out"));
        }
        done
    }

    /// Result of a create task, unpinned once finished; `None` while it runs.
    fn task_result(&mut self, base: usize, holder: &mut [u64; 4]) -> Option<Result<Entity, &'static str>> {
        let (_, unpin_addr) = self.ensure_pin_helpers(base)?;
        let unpin_fn: unsafe extern "C" fn(*mut u64) = unsafe { std::mem::transmute(unpin_addr) };
        let task_addr = self.tls.resolve_strong_handle(base, holder[0] as u32)?;
        let q = read_mem::<[u64; 8]>(task_addr).filter(|q| ((q[2] >> 16) & 0xFF) == 5)?;
        unsafe { unpin_fn(holder.as_mut_ptr()) };
        let ped = Entity { a: q[5], b: q[6] };
        Some(if q[4] != 0 {
            Err("engine returned task error")
        } else if ped.is_valid() {
            Ok(ped)
        } else {
            Err("empty entity handle")
        })
    }

    /// Deletes the ped of a timed-out task that finished after all (else it stays hidden for good). Called every frame:
    /// it runs the clock.
    pub fn sweep_abandoned(&mut self, rt: &NativeRuntime) {
        self.clock += f64::from(rt.frame_time());
        for (mut holder, since) in std::mem::take(&mut self.gifts) {
            if self.task_result(rt.base(), &mut holder).is_none() && self.clock - since < MAX_ABANDONED_WAIT {
                self.gifts.push((holder, since));
            }
        }
        for (mut holder, since) in std::mem::take(&mut self.abandoned) {
            match self.task_result(rt.base(), &mut holder) {
                None if self.clock - since < MAX_ABANDONED_WAIT => self.abandoned.push((holder, since)),
                // Still pinned: unpinning a running task corrupts the script heap.
                None => log_line(format_args!("npc_spawn: timed-out task no longer followed")),
                Some(Ok(prop)) if self.props => rt.delete_prop(prop),
                Some(Ok(ped)) => {
                    log_line(format_args!("npc_spawn: late ped of a timed-out task deleted"));
                    rt.delete_ped(ped);
                }
                Some(Err(_)) => {}
            }
        }
    }

    /// The mod is suspended: the ped still in creation is deleted as soon as it is there, never shown.
    pub fn cancel_pending(&mut self, rt: &NativeRuntime) {
        self.sweep_abandoned(rt);
        if self.pending.is_none() {
            return;
        }
        let Some(outcome) = self.poll_task(rt.base()) else { return };
        self.pending = None;
        if let Ok(ped) = outcome {
            rt.delete_ped(ped);
        }
    }

    /// Polls any in-flight async `CREATE_PED_ASYNC` task. Returns `Some(ActiveStreetNpc)`
    /// once the ped finishes streaming, is made visible, and starts its street idle scenario.
    pub fn poll_pending(&mut self, rt: &NativeRuntime, cfg: &Config) -> Option<ActiveStreetNpc> {
        self.sweep_abandoned(rt);
        let outcome = self.poll_task(rt.base())?;
        let p = self.pending.take()?;
        match outcome {
            Ok(ped) if place_lost(rt, ped, p.spawn_pos) => {
                if cfg.debug_log {
                    log_line(format_args!("spawn dropped: somebody came to her place"));
                }
                rt.delete_ped(ped);
                self.set_cooldown(3.0);
                None
            }
            Ok(ped) if {
                let him = rt.player_ped_id();
                let dist = if him.is_valid() {
                    p.spawn_pos.dist_2d(rt.get_entity_coords(him))
                } else {
                    f32::INFINITY
                };
                let vis = if cfg.prefer_offscreen_spawn && dist < cfg.spawn_distance_min * 0.85 {
                    rt.is_sphere_visible(Vec3::new(p.spawn_pos.x, p.spawn_pos.y, p.spawn_pos.z + 1.0), 1.5)
                } else {
                    None
                };
                reveal_too_close(vis, dist, cfg.spawn_distance_min * 0.85, cfg.prefer_offscreen_spawn)
            } => {
                if cfg.debug_log {
                    log_line(format_args!("spawn dropped: player reached her spot while streaming"));
                }
                rt.delete_ped(ped);
                self.set_cooldown(1.0);
                None
            }
            Ok(ped) => {
                rt.set_entity_visible(ped, true);
                rt.silence_game_voice(ped);
                rt.set_entity_heading(ped, p.heading);
                rt.task_start_scenario_in_place_hash(ped, p.waiting_scenario, p.heading);
                if cfg.debug_log {
                    log_line(format_args!(
                        "spawned {} NPC (model={:#018x}, pose={:#010x}) in {} at ({:.1}, {:.1}, {:.1}) heading={:.1}deg actual_heading={:.1}deg ped=({:#x}, {:#x})",
                        p.zone.tier.outfit_style(),
                        p.model_key,
                        p.waiting_scenario,
                        p.zone.name,
                        p.spawn_pos.x,
                        p.spawn_pos.y,
                        p.spawn_pos.z,
                        p.heading.to_degrees(),
                        rt.get_entity_heading(ped).to_degrees(),
                        ped.a,
                        ped.b
                    ));
                }
                let actual_pos = rt.get_entity_coords(ped);
                let home_pos = if actual_pos.is_finite_valid() {
                    actual_pos
                } else {
                    p.spawn_pos
                };
                Some(ActiveStreetNpc {
                    ped,
                    zone: p.zone,
                    waiting_scenario: p.waiting_scenario,
                    refusal_cooldown: 0.0,
                    offended_secs: 0.0,
                    had_enough_of: None,
                    waits_for_a_call: false,
                    home_pos,
                    home_heading: p.heading,
                    returning_home: false,
                    return_home_elapsed: 0.0,
                    return_home_limit: RETURN_HOME_TIMEOUT_SECS,
                    walk: Default::default(),
                    post_return_cooldown: 0.0,
                    home_turn_secs: 0.0,
                    damage: DamageWatch::default(),
                    alarm: Alarm::default(),
                    stare_secs: 0.0,
                    road: p.road,
                    parked: (Entity::NONE, 0.0),
                    phone_call: crate::held::PhoneCall::None,
                })
            }
            Err(why) => {
                if cfg.debug_log {
                    log_line(format_args!("async NPC spawn failed in {}: {why}", p.zone.name));
                }
                self.set_cooldown(8.0);
                None
            }
        }
    }

    /// Runs the delay between two spawns.
    pub fn wait(&mut self, dt: f32) {
        if self.pending.is_none() {
            self.cooldown_secs -= dt;
            self.rhythm_secs -= dt;
        }
    }

    /// `true` when `try_begin_spawn` may be called. `first`: `first_always_comes` here and nobody waits.
    pub fn is_ready(&self, first: impl FnOnce() -> bool) -> bool {
        self.pending.is_none() && self.cooldown_secs <= 0.0 && (self.rhythm_secs <= 0.0 || first())
    }

    /// Attempts to start an async NPC spawn on a nearby sidewalk when in an active zone and
    /// night/weather window, once `is_ready`; to be called every frame until then: the search takes several (`Hunt`). Enforces minimum spacing from existing
    /// street NPCs (`existing_positions`: where they are and their own places; `room`: how many more may come; `first`: she comes without a draw) and assigns a distinct verified waiting pose for the zone tier.
    #[allow(clippy::too_many_arguments)]
    pub fn try_begin_spawn(
        &mut self,
        rt: &NativeRuntime,
        zone: &ZoneDef,
        player_pos: Vec3,
        player_heading_rad: f32,
        player_veh: Entity,
        existing_positions: &[Vec3],
        room: usize,
        first: bool,
        used_scenarios: &[u32],
        hour: u8,
        rain_level: f32,
        weather_hash: u32,
        cfg: &Config,
    ) -> bool {
        // Tried once: no good place beside the first, she stays alone.
        let begun = Instant::now();
        let hunt = self.hunt.take().filter(|h| h.last.elapsed() < HUNT_GAP);
        let mate = if let Some(h) = &hunt { h.mate.clone() } else { self.mate.take() };
        if mate.as_ref().is_some_and(|m| room == 0 || !existing_positions.iter().any(|o| o.dist_2d(m.spot.pos) < 1.0)) {
            return false;
        }
        let base = rt.base();
        // On the move, only what lies ahead (headings are radians).
        let speed = if player_veh.is_valid() { rt.get_entity_speed(player_veh) } else { 0.0 };
        let (fx, fy) = (-player_heading_rad.sin(), player_heading_rad.cos());
        // Street NPCs stay spread along the block and spawn ahead of fast traffic before arrival.
        // Relax `min_dist` slightly for the partner of a duo so closing distance during async streaming does not break pairs.
        let base_min_dist = effective_spawn_min_dist(cfg.spawn_distance_min, cfg.despawn_distance, speed);
        let min_dist = if mate.is_some() { (base_min_dist - 25.0).max(12.0) } else { base_min_dist };
        let in_reach = |p: Vec3| {
            let ahead = (p.x - player_pos.x) * fx + (p.y - player_pos.y) * fy;
            p.dist_2d(player_pos) >= min_dist
                && (mate.is_some() || speed <= AHEAD_ONLY_MPS || ahead >= 0.0)
                && far_from_the_others(existing_positions, p, mate.as_ref())
        };
        let Some(mut hunt) = hunt else {
            let factor = effective_spawn_factor(zone, hour, rain_level, weather_hash, cfg);
            if factor <= 0.0 {
                self.cooldown_secs = 6.0;
                return false;
            }

            // Probabilistic spawn roll scaled by zone weight, weather, and config frequency.
            let roll = self.next_rand_unit();
            let chance = (DRAW_ODDS * factor).min(0.95);
            if mate.is_none() && !first && roll > chance {
                if cfg.debug_log {
                    log_line(format_args!("spawn not drawn in {}: chance={chance:.2}", zone.name));
                }
                self.rhythm_secs = (cfg.spawn_interval_secs * 0.55).max(4.0);
                return false;
            }

            if self.ensure_pin_helpers(base).is_none() || !spots::available(rt) {
                self.cooldown_secs = 30.0;
                return false;
            }
            let farthest = cfg.despawn_distance * 0.85;
            // Fast path for a duo's partner: reuse the already-validated partner spot when still free.
            if let Some(m) = mate.as_ref()
                && let Some(partner) = m.partner
                && in_reach(partner.pos)
            {
                let mut near_people: Vec<Vec3> = scan_nearby_peds(base, partner.pos, 4.0, usize::MAX)
                    .into_iter()
                    .map(|w| w.pos)
                    .collect();
                if !player_veh.is_valid() {
                    near_people.push(player_pos);
                }
                if !someone_at(&near_people, partner.pos, |w| rides(rt, w))
                    && spots::check(rt, &partner).is_ok()
                {
                    let worst = begun.elapsed();
                    self.hunt = Some(Hunt {
                        mate,
                        way: Vec::new(),
                        left: Vec::new().into_iter(),
                        good: vec![partner],
                        no: Vec::new(),
                        why: "cached partner spot".to_string(),
                        last: Instant::now(),
                        worst,
                    });
                    return false;
                }
            }
            let (search_center, search_r) = match mate.as_ref() {
                Some(m) => (m.spot.pos, *spots::TOGETHER_M.end() + 1.0),
                None => (player_pos, farthest),
            };
            let mut people: Vec<Vec3> = scan_nearby_peds(base, search_center, search_r + 5.0, usize::MAX).into_iter().map(|w| w.pos).collect();
            if !player_veh.is_valid() {
                people.push(player_pos);
            }
            let inside = zone.contains(player_pos.x, player_pos.y);
            let way = if mate.is_none() && speed > AHEAD_ONLY_MPS {
                way_ahead(player_pos, player_heading_rad, farthest, |p| rt.get_closest_vehicle_node(p))
            } else {
                Vec::new()
            };
            let kerbs = spots::along_the_kerbs(&way, in_reach, |p| rt.is_point_on_road(p, player_veh), |p| rt.get_ground_z(p));
            let (mut found, why) = spots::around(rt, search_center, search_r, &kerbs, |p| {
                // A place taken by a passer-by is only passed over this time.
                if let Some(m) = mate.as_ref()
                    && (!spots::TOGETHER_M.contains(&m.spot.pos.dist_2d(p)) || (m.spot.pos.z - p.z).abs() > 1.5)
                {
                    return None;
                }
                if !in_reach(p) || someone_at(&people, p, |w| rides(rt, w)) || rt.is_point_on_road(p, player_veh) {
                    return None;
                }
                let (node, heading) = spots::stop_on_a_car_park(p).or_else(|| rt.get_closest_vehicle_node(p))?;
                sidewalk_band_gate(p, node, player_pos.z).ok()?;
                // Not there yet: only the places of the district he comes to.
                (inside || resolve_zone(p.x, p.y, cfg).is_some_and(|z| z.name == zone.name)).then_some((node, heading))
            });
            found.retain(|s| !self.corners.contains(&place_key(s.pos)));
            // Half of the women at most wait in streets he does not take: the others are for his way.
            if way.len() > 1 && room <= cfg.max_street_npcs / 2 {
                found.retain(|s| on_the_way(&way, s.pos));
            }
            // On his way first, then within the ini's distances.
            found.sort_by_key(|s| (!on_the_way(&way, s.pos), s.pos.dist_2d(player_pos) > cfg.spawn_distance_max));
            let worst = begun.elapsed();
            self.hunt = Some(Hunt { mate, way, left: found.into_iter(), good: Vec::new(), no: Vec::new(), why, last: Instant::now(), worst });
            return false;
        };
        let corner = Cell::new(None);
        let over = hunt.look(
            |s| spots::on_the_edge(rt, s),
            |s| {
                let seen = spots::check(rt, s);
                if s.id != 0 && seen == Err(spots::SpotReject::Crossing) {
                    corner.set(Some(place_key(s.pos)));
                }
                seen
            },
        );
        self.corners.extend(corner.take());
        if !over {
            hunt.worst = hunt.worst.max(begun.elapsed());
            hunt.last = Instant::now();
            self.hunt = Some(hunt);
            return false;
        }
        let Hunt { mut good, no, why, worst, way, .. } = hunt;
        let why = format!("{why}, {} us at most in a frame", worst.max(begun.elapsed()).as_micros());
        // He went on meanwhile.
        good.retain(|s| in_reach(s.pos));
        // In the view counts as seen whatever stands between: only up close, or the street before him would never do.
        let seen_at = |p: Vec3| {
            (cfg.prefer_offscreen_spawn && p.dist_2d(player_pos) < POP_UNSEEN_M)
                .then(|| rt.is_sphere_visible(Vec3::new(p.x, p.y, p.z + 1.0), 1.0))
                .flatten()
        };
        let off_way = |s: &Spot| !on_the_way(&way, s.pos);
        good.sort_by(|a, b| {
            off_way(a).cmp(&off_way(b)).then_with(|| spots::by_choice(a, b, |s| s.pos.dist_2d(player_pos) > cfg.spawn_distance_max))
        });
        let hidden = |s: &&Spot| seen_at(s.pos) != Some(true);
        let for_two = if mate.is_none() && may_be_two(zone, room, self.next_rand()) && !good.is_empty() {
            // The ini's distances come first for them too.
            let far = |s: &Spot| s.pos.dist_2d(player_pos) > cfg.spawn_distance_max;
            let band: Vec<Spot> = good.iter().filter(hidden).filter(|s| (off_way(s), far(s)) == (off_way(&good[0]), far(&good[0]))).copied().collect();
            place_pair_for_two(&band)
        } else {
            None
        };
        if cfg.debug_log && (mate.is_some() || for_two.is_some()) {
            log_line(format_args!("two together: second={} good={} ({why}), by the road: {no:?}", mate.is_some(), good.len()));
        }
        let Some(spot) = for_two.map(|(a, _)| a).or(good.iter().find(hidden).or(good.first()).copied()) else {
            if cfg.debug_log {
                log_line(format_args!("spawn deferred: no good spot ({why}), by the road: {no:?}"));
            }
            self.cooldown_secs = if speed > AHEAD_ONLY_MPS { NO_SPOT_MOVING_SECS } else { NO_SPOT_SECS };
            return false;
        };
        let (mut spawn_pos, node_pos, node_heading_raw) = (spot.pos, spot.node, spot.node_heading);
        if let Some(gz) = rt.get_ground_z(Vec3::new(spawn_pos.x, spawn_pos.y, spawn_pos.z + 1.0)) {
            spawn_pos.z = gz;
        }
        let dist_road = spawn_pos.dist_2d(node_pos);

        // B5: no spawn with police around or gunfire, and prefer points the camera cannot see.
        let police_nearby = !scan_nearby_vehicles_matching(
            base,
            spawn_pos,
            cfg.police_alert_radius,
            1,
            &is_police_vehicle_model,
        )
        .is_empty()
            || !scan_nearby_peds_matching(
                base,
                spawn_pos,
                cfg.police_alert_radius.min(FOOT_POLICE_SPAWN_RADIUS_M),
                1,
                &|k| is_police_ped(k, &cfg.police_ped_models),
            )
            .is_empty();
        let gunfire_nearby = rt.is_gunfire_near(spawn_pos, 45.0);
        let visible = seen_at(spawn_pos);
        if let Err(cd) = spawn_site_gate(
            police_nearby,
            gunfire_nearby,
            visible,
            cfg.prefer_offscreen_spawn,
            self.visible_retries,
        ) {
            if visible == Some(true) && !police_nearby && !gunfire_nearby {
                self.visible_retries = self.visible_retries.saturating_add(1);
            }
            self.cooldown_secs = cd;
            if cfg.debug_log {
                log_line(format_args!("spawn deferred: site gate (police={police_nearby}, gunfire={gunfire_nearby}, visible={visible:?})"));
            }
            return false;
        }
        self.visible_retries = 0;

        // Face the road, turned toward the side the kerbside traffic arrives from (radians).
        let road_heading = road_facing_heading(spawn_pos, node_pos);
        let lean = lean_heading(cfg.lean_poses, spot.kind, spots::heading(rt, &spot), road_heading);
        let heading = lean.unwrap_or_else(|| traffic_biased_heading(road_heading));
        if cfg.debug_log {
            let node_heading = normalize_node_heading(node_heading_raw);
            let node_side = node_heading.and_then(|nh| node_traffic_from_left(road_heading, nh));
            log_line(format_args!(
                "spawn site: mark={:.0} on_way={} kerb={} ({why}) spawn_pos=({:.1}, {:.1}, {:.1}) node_pos=({:.1}, {:.1}, {:.1}) dist_road={dist_road:.2} road_heading={:.1}deg heading={:.1}deg node_heading_raw={node_heading_raw:.3} node_traffic_from_left={node_side:?} on_road_veh={}",
                spot.mark,
                !off_way(&spot),
                spot.id == 0,
                spawn_pos.x,
                spawn_pos.y,
                spawn_pos.z,
                node_pos.x,
                node_pos.y,
                node_pos.z,
                road_heading.to_degrees(),
                heading.to_degrees(),
                player_veh.is_valid()
            ));
        }
        let zone = zone_of_spot(spawn_pos, mate.as_ref(), zone, cfg);
        let Some(model_key) = another_model(&zone, mate.as_ref().map(|m| m.model_key), || self.next_rand()) else {
            return false;
        };
        let waiting_scenario =
            if lean.is_some() { spot.kind } else { pick_waiting_scenario(zone.tier, self.next_rand(), used_scenarios) };
        let Some(holder) = self.create_task(rt, model_key, spawn_pos, heading) else {
            if cfg.debug_log {
                log_line(format_args!("spawn failed: the game did not take the ped task"));
            }
            self.cooldown_secs = 8.0;
            return false;
        };
        spots::set_open(rt, spot.id, false);
        self.taken.push((spot.id, spawn_pos));

        self.pending = Some(PendingSpawn {
            holder,
            since: self.clock,
            zone: zone.clone(),
            model_key,
            spawn_pos,
            road: node_pos,
            heading,
            waiting_scenario,
        });
        self.mate = for_two.map(|(spot, partner)| Mate { spot, partner: Some(partner), model_key, zone });
        // The second one comes as soon as the first is there.
        self.cooldown_secs = 0.0;
        self.rhythm_secs = if self.mate.is_some() { 0.0 } else { (cfg.spawn_interval_secs * 0.65).max(5.0) };
        true
    }

    /// Reopens to passers-by the points whose woman is gone for good (`homes`: the points still held).
    pub fn give_back(&mut self, rt: &NativeRuntime, homes: &[Vec3]) {
        if self.pending.is_some() || self.taken.is_empty() {
            return;
        }
        // Compute kept flags without allocating a `Vec` clone on every tick.
        let mut keep = [false; 32];
        let n = self.taken.len().min(keep.len());
        for i in 0..n {
            let at = self.taken[i].1;
            keep[i] = homes.iter().any(|h| {
                let d = h.dist_2d(at);
                d < 3.0 && self.taken[..n].iter().all(|o| d <= h.dist_2d(o.1))
            });
        }
        let mut idx = 0usize;
        self.taken.retain(|&(id, _)| {
            let held = if idx < n { keep[idx] } else { false };
            idx += 1;
            if !held {
                spots::set_open(rt, id, true);
            }
            held
        });
    }

    /// Calls `CREATE_PED_ASYNC` and pins its task (`None`: refused, nothing to poll).
    fn create_task(&mut self, rt: &NativeRuntime, model_key: u64, pos: Vec3, heading: f32) -> Option<[u64; 4]> {
        let base = rt.base();
        let (pin_addr, _) = self.ensure_pin_helpers(base)?;
        let token = self.tls.resolve_ped_task_token(base)?;
        let pos_cells = pos.to_cells();

        // Exact 14-cell calling convention of `CREATE_PED_ASYNC`:
        // [modelKey, pos.xy, pos.z, heading, true, false, true, 0, 0, -15793149, true, 0, 0, token]
        let cells: [u64; 14] = [
            model_key,
            pos_cells[0],
            pos_cells[1],
            heading.to_bits() as u64,
            1,
            0,
            1,
            0,
            0,
            (-15_793_149i32) as u32 as u64,
            1,
            0,
            0,
            token as u64,
        ];
        pin_task(pin_addr, rt.call_raw(native_id::CREATE_PED_ASYNC, &cells)?[0] as usize)
    }
}

fn pin_task(pin_addr: usize, task_ptr: usize) -> Option<[u64; 4]> {
    if !is_readable(task_ptr, 0x40) {
        return None;
    }
    let mut holder = [0u64; 4];
    let pin_fn: unsafe extern "C" fn(*mut u64, usize) = unsafe { std::mem::transmute(pin_addr) };
    unsafe { pin_fn(holder.as_mut_ptr(), task_ptr) };
    ((holder[0] as u32) != 0).then_some(holder)
}

/// Safely releases a managed NPC back to the game (or deletes if far/unseen).
pub fn release_npc(rt: &NativeRuntime, npc: Entity, delete_if_far: bool, player_pos: Vec3) {
    if !npc.is_valid() || !rt.does_entity_exist(npc) {
        return;
    }
    rt.set_blocking_non_temp_events(npc, false);
    // Seen from afar (a scope), she stays: the game removes her once out of sight.
    if delete_if_far && rt.get_entity_coords(npc).dist(player_pos) > 75.0 && !rt.is_entity_on_screen(npc) {
        rt.delete_ped(npc);
    } else {
        rt.set_ped_as_no_longer_needed(npc);
    }
}

