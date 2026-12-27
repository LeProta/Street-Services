// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Animation import/conversion bridge (source -> game skeleton & clip mapping)
//! and native seated-vehicle playback controller.
//!
//! Design:
//! 1. **Retargeting metadata (`SKELETON_RETARGET_MAP`)**: maps original skeleton bone IDs
//!    (`SKEL_Pelvis`, `SKEL_Spine0..3`, `SKEL_Neck_1`, `SKEL_Head`, clavicles/arms/legs)
//!    to the game's bone names & runtime bone index lookups.
//! 2. **External clip manifest (`play\mods\street_services_anims.ini`)**: allows plugging
//!    in converted source -> game `.zcd` clip dictionaries per service tier & phase
//!    (`enter`, `loop`, `exit`) for both driver and passenger without recompiling the DLL.
//! 3. **Safe native playback & decoded `PLAY_ENTITY_SCRIPTED_ANIM` bridge**:
//!    - Probes dictionary presence via `DOES_ANIM_DICT_EXIST` (`+0x4468BB0`) ->
//!      `REQUEST_ANIM_DICT` (`+0x4469DE0`) -> `HAS_ANIM_DICT_LOADED` (`+0x4469400`).
//!    - Synchronizes seat offset via `SET_SCRIPTED_ANIM_SEAT_OFFSET` (`+0x4BDB910`) and
//!      maintains natural head gaze via `SET_PED_CAN_HEAD_IK` (`+0x4BD8170`) +
//!      `SET_IK_TARGET` (`+0x4BD7220`).
//!    - `ScriptedAnimDesc` matches the exact offsets decoded from `sub_1444F2930` +
//!      `sub_144A4E870` (`CTaskScriptedAnimation` ctor), using secondary task
//!      mode (`+0x40 = 1` -> task `0x98`) for seated compatibility when custom `.zcd` clips
//!      are enabled via `experimental_scripted_anim = true`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::bootstrap::{Entity, NativeRuntime, Vec3, joaat, native_id};
use crate::config::{Config, POLL_INTERVAL, modified_time, read_text};
use crate::economy::ServiceTier;
use crate::log_line;

/// Source -> game canonical bone retargeting entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneRetargetEntry {
    pub source_bone_id: i32,
    pub source_name: &'static str,
    pub game_name: &'static str,
    /// Axis correction degrees `(pitch, roll, yaw)` for offline `.ycd` -> `.zcd` converters.
    pub axis_delta_deg: [f32; 3],
}

/// Core skeleton retarget table for offline clip conversion pipelines (source `skel` -> game).
pub const SKELETON_RETARGET_MAP: &[BoneRetargetEntry] = &[
    BoneRetargetEntry { source_bone_id: 11816, source_name: "SKEL_Pelvis",      game_name: "SKEL_PELVIS",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 23553, source_name: "SKEL_Spine0",      game_name: "SKEL_SPINE0",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 24816, source_name: "SKEL_Spine1",      game_name: "SKEL_SPINE1",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 24817, source_name: "SKEL_Spine2",      game_name: "SKEL_SPINE2",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 24818, source_name: "SKEL_Spine3",      game_name: "SKEL_SPINE3",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 39317, source_name: "SKEL_Neck_1",      game_name: "SKEL_NECK_1",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 31086, source_name: "SKEL_Head",        game_name: "SKEL_HEAD",        axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 45509, source_name: "SKEL_L_UpperArm",  game_name: "SKEL_L_UPPERARM",  axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 61163, source_name: "SKEL_L_Forearm",   game_name: "SKEL_L_FOREARM",   axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 18905, source_name: "SKEL_L_Hand",      game_name: "SKEL_L_HAND",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 40269, source_name: "SKEL_R_UpperArm",  game_name: "SKEL_R_UPPERARM",  axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 28252, source_name: "SKEL_R_Forearm",   game_name: "SKEL_R_FOREARM",   axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 57005, source_name: "SKEL_R_Hand",      game_name: "SKEL_R_HAND",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 14201, source_name: "SKEL_L_Foot",      game_name: "SKEL_L_FOOT",      axis_delta_deg: [0.0, 0.0, 0.0] },
    BoneRetargetEntry { source_bone_id: 52301, source_name: "SKEL_R_Foot",      game_name: "SKEL_R_FOOT",      axis_delta_deg: [0.0, 0.0, 0.0] },
];

pub fn head_bone_id() -> i32 {
    SKELETON_RETARGET_MAP
        .iter()
        .find(|b| b.game_name == "SKEL_HEAD")
        .map_or(31086, |b| b.source_bone_id)
}

pub fn retarget_entry_count() -> usize {
    SKELETON_RETARGET_MAP.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimPhase {
    Idle,
    Enter,
    Loop,
    Exit,
}

#[derive(Debug, Clone)]
pub struct ClipSpec {
    pub dict: String,
    /// Dictionary of the enter / exit clip when it is not `dict` (empty: `dict`).
    pub enter_dict: String,
    pub exit_dict: String,
    pub enter_clip: String,
    pub loop_clip: String,
    pub exit_clip: String,
    /// Optional driver-side (`player_ped`) paired clips (e.g. the original game's `_male` retargeted to `front_left`).
    pub player_dict: String,
    pub player_enter_dict: String,
    pub player_exit_dict: String,
    pub player_enter_clip: String,
    pub player_loop_clip: String,
    pub player_exit_clip: String,
    /// Playback rates so donor durations match the original real-time pacing (`donor_dur / source_dur`).
    pub enter_rate: f32,
    pub loop_rate: f32,
    pub exit_rate: f32,
    pub player_enter_rate: f32,
    pub player_loop_rate: f32,
    pub player_exit_rate: f32,
    pub seat_offset: f32,
    /// Enter / exit phase length in seconds (0: 15% of the service, 1.2-2.5 s).
    pub enter_secs: f32,
    pub exit_secs: f32,
}

impl ClipSpec {
    /// Dictionary holding the passenger clip of `phase`.
    pub fn dict_for(&self, phase: AnimPhase) -> &str {
        let d = match phase {
            AnimPhase::Enter => &self.enter_dict,
            AnimPhase::Exit => &self.exit_dict,
            AnimPhase::Loop | AnimPhase::Idle => &self.dict,
        };
        if d.is_empty() { &self.dict } else { d }
    }

    /// Dictionary holding the driver clip of `phase`.
    pub fn player_dict_for(&self, phase: AnimPhase) -> &str {
        let d = match phase {
            AnimPhase::Enter => &self.player_enter_dict,
            AnimPhase::Exit => &self.player_exit_dict,
            AnimPhase::Loop | AnimPhase::Idle => &self.player_dict,
        };
        if d.is_empty() { &self.player_dict } else { d }
    }

    /// Playback rate for the passenger clip of `phase`.
    pub fn rate_for(&self, phase: AnimPhase) -> f32 {
        match phase {
            AnimPhase::Enter => self.enter_rate,
            AnimPhase::Loop => self.loop_rate,
            AnimPhase::Exit => self.exit_rate,
            AnimPhase::Idle => 1.0,
        }
    }

    /// Playback rate for the driver clip of `phase`.
    pub fn player_rate_for(&self, phase: AnimPhase) -> f32 {
        match phase {
            AnimPhase::Enter => self.player_enter_rate,
            AnimPhase::Loop => self.player_loop_rate,
            AnimPhase::Exit => self.player_exit_rate,
            AnimPhase::Idle => 1.0,
        }
    }

    /// Returns true if this spec defines a full driver-side clip set.
    pub fn has_player_clips(&self) -> bool {
        !self.player_dict.is_empty() && !self.player_loop_clip.is_empty()
    }

    /// Distinct hashes of the passenger dictionaries this spec plays from.
    pub fn dict_hashes(&self) -> Vec<u32> {
        let mut v = Vec::with_capacity(3);
        for p in [AnimPhase::Enter, AnimPhase::Loop, AnimPhase::Exit] {
            let h = joaat(self.dict_for(p));
            if !v.contains(&h) {
                v.push(h);
            }
        }
        v
    }

    /// Distinct hashes of the driver dictionaries this spec plays from.
    pub fn player_dict_hashes(&self) -> Vec<u32> {
        if !self.has_player_clips() {
            return Vec::new();
        }
        let mut v = Vec::with_capacity(3);
        for p in [AnimPhase::Enter, AnimPhase::Loop, AnimPhase::Exit] {
            let d = self.player_dict_for(p);
            if d.is_empty() {
                continue;
            }
            let h = joaat(d);
            if !v.contains(&h) {
                v.push(h);
            }
        }
        v
    }
}

/// Optional manifest profile: `[tierN.low_veh]` (low roof) and `[tierN.fps]` (first-person
/// camera active) override the base `[tierN]` keys; a missing profile falls back to the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimProfile {
    Norm,
    LowVeh,
    Fps,
}

/// FPS first, then low vehicle, else the base profile.
pub fn choose_profile(fps_active: bool, roof_height: Option<f32>, low_max_roof: f32) -> AnimProfile {
    if fps_active {
        AnimProfile::Fps
    } else if roof_height.is_some_and(|h| h.is_finite() && h <= low_max_roof) {
        AnimProfile::LowVeh
    } else {
        AnimProfile::Norm
    }
}

/// One clip of the original scene around the acts (`[scene]` section of the manifest).
#[derive(Debug, Clone, Default)]
pub struct SceneClip {
    pub dict: String,
    pub clip: String,
    /// `donor / source` (0: 1.0).
    pub rate: f32,
    /// Original clip length in seconds (real time at `rate`).
    pub secs: f32,
}

impl SceneClip {
    pub fn is_set(&self) -> bool {
        !self.dict.is_empty() && !self.clip.is_empty()
    }

    fn rate_or_one(&self) -> f32 {
        if self.rate > 0.0 { self.rate } else { 1.0 }
    }

    fn secs_or(&self, default: f32) -> f32 {
        if self.secs > 0.0 { self.secs } else { default }
    }
}

/// `[scene]`: the original game's `pb_prostitute` clips around the acts, shared by every tier. Hers: `intro`
/// (`into_proposition`, seated -> wait pose), `wait` (`proposition_loop`, looped from the menu on,
/// between acts and during the reply), `outro` / `outro_alt` (`prop_to_sit` / `prop_to_sit_alt`, wait
/// pose -> seated, before she gets out; `_alt` when no act took place). `player_*`: the driver's.
/// `hold` (optional, `seat_hold.py`): her seated pose with the pelvis of any seat, between the game's own
/// seated pose and the scene at both ends.
#[derive(Debug, Clone, Default)]
pub struct SceneSpec {
    pub intro: SceneClip,
    pub wait: SceneClip,
    pub outro: SceneClip,
    pub outro_alt: SceneClip,
    pub hold: SceneClip,
    pub player_intro: SceneClip,
    pub player_wait: SceneClip,
    pub player_outro: SceneClip,
}

impl SceneSpec {
    /// `intro`, `wait` and `outro` are all needed for the scene to play.
    pub fn is_complete(&self) -> bool {
        self.intro.is_set() && self.wait.is_set() && self.outro.is_set()
    }

    fn clips(&self, player: bool) -> [&SceneClip; 5] {
        if player {
            [&self.player_intro, &self.player_wait, &self.player_outro, &self.player_outro, &self.player_outro]
        } else {
            [&self.intro, &self.wait, &self.outro, &self.outro_alt, &self.hold]
        }
    }

    /// Distinct hashes of the scene dictionaries of one actor.
    pub fn dict_hashes(&self, player: bool) -> Vec<u32> {
        let mut v = Vec::new();
        for c in self.clips(player) {
            if c.is_set() {
                let h = joaat(&c.dict);
                if !v.contains(&h) {
                    v.push(h);
                }
            }
        }
        v
    }

    fn apply_key(&mut self, key: &str, val: &str) {
        let (name, field) = match key.rsplit_once('_') {
            Some((n, f @ ("dict" | "rate" | "secs"))) => (n, f),
            _ => (key, "clip"),
        };
        let slot = match name {
            "intro" => &mut self.intro,
            "wait" => &mut self.wait,
            "outro" => &mut self.outro,
            "outro_alt" => &mut self.outro_alt,
            "hold" => &mut self.hold,
            "player_intro" => &mut self.player_intro,
            "player_wait" => &mut self.player_wait,
            "player_outro" => &mut self.player_outro,
            _ => return,
        };
        match field {
            "dict" => slot.dict = val.to_string(),
            "clip" => slot.clip = val.to_string(),
            _ => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    if field == "rate" {
                        slot.rate = f.clamp(0.25, 3.0);
                    } else {
                        slot.secs = f.clamp(0.0, 30.0);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnimManifest {
    pub quick: ClipSpec,
    pub standard: ClipSpec,
    pub deluxe: ClipSpec,
    /// `[tierN.low_veh]` overrides (index = tier).
    pub low_veh: [Option<ClipSpec>; 3],
    /// `[tierN.fps]` overrides (index = tier).
    pub fps: [Option<ClipSpec>; 3],
    pub scene: SceneSpec,
}

impl Default for AnimManifest {
    fn default() -> Self {
        let mk = |dict: &str, seat_offset: f32| ClipSpec {
            dict: dict.to_string(),
            enter_clip: "enter_seat".to_string(),
            loop_clip: "loop_seat".to_string(),
            exit_clip: "exit_seat".to_string(),
            seat_offset,
            enter_dict: String::new(),
            exit_dict: String::new(),
            player_dict: String::new(),
            player_enter_dict: String::new(),
            player_exit_dict: String::new(),
            player_enter_clip: String::new(),
            player_loop_clip: String::new(),
            player_exit_clip: String::new(),
            enter_rate: 1.0,
            loop_rate: 1.0,
            exit_rate: 1.0,
            player_enter_rate: 1.0,
            player_loop_rate: 1.0,
            player_exit_rate: 1.0,
            enter_secs: 0.0,
            exit_secs: 0.0,
        };
        Self {
            quick: mk("street_services@veh_tier1", 0.06),
            standard: mk("street_services@veh_tier2", 0.10),
            deluxe: mk("street_services@veh_tier3", 0.12),
            low_veh: [None, None, None],
            fps: [None, None, None],
            scene: SceneSpec::default(),
        }
    }
}

fn tier_index_of_section(sec: &str) -> Option<usize> {
    match sec {
        "tier1" | "quick" => Some(0),
        "tier2" | "standard" => Some(1),
        "tier3" | "deluxe" => Some(2),
        _ => None,
    }
}

fn apply_manifest_key(spec: &mut ClipSpec, key: &str, val: &str) {
    match key {
        "dict" if !val.is_empty() => spec.dict = val.to_string(),
        "enter" if !val.is_empty() => spec.enter_clip = val.to_string(),
        "loop" if !val.is_empty() => spec.loop_clip = val.to_string(),
        "exit" if !val.is_empty() => spec.exit_clip = val.to_string(),
        "enter_dict" => spec.enter_dict = val.to_string(),
        "exit_dict" => spec.exit_dict = val.to_string(),
        "player_dict" => spec.player_dict = val.to_string(),
        "player_enter_dict" => spec.player_enter_dict = val.to_string(),
        "player_exit_dict" => spec.player_exit_dict = val.to_string(),
        "player_enter" => spec.player_enter_clip = val.to_string(),
        "player_loop" => spec.player_loop_clip = val.to_string(),
        "player_exit" => spec.player_exit_clip = val.to_string(),
        "enter_rate" | "loop_rate" | "exit_rate" | "player_enter_rate" | "player_loop_rate"
        | "player_exit_rate" => {
            if let Ok(f) = val.parse::<f32>()
                && f.is_finite()
            {
                let f = f.clamp(0.25, 3.0);
                match key {
                    "enter_rate" => spec.enter_rate = f,
                    "loop_rate" => spec.loop_rate = f,
                    "exit_rate" => spec.exit_rate = f,
                    "player_enter_rate" => spec.player_enter_rate = f,
                    "player_loop_rate" => spec.player_loop_rate = f,
                    _ => spec.player_exit_rate = f,
                }
            }
        }
        "enter_secs" | "exit_secs" => {
            if let Ok(f) = val.parse::<f32>()
                && f.is_finite()
            {
                let f = f.clamp(0.0, 30.0);
                if key == "enter_secs" {
                    spec.enter_secs = f
                } else {
                    spec.exit_secs = f
                }
            }
        }
        "seat_offset" => {
            if let Ok(f) = val.parse::<f32>()
                && f.is_finite()
            {
                spec.seat_offset = f.clamp(-0.35, 0.35);
            }
        }
        _ => {}
    }
}

impl AnimManifest {
    /// Defaults without a file; `None` when it is there but unreadable, or empty (editor mid-save).
    pub fn load_from_ini(path: &Path) -> Option<Self> {
        match read_text(path) {
            Ok(text) if !text.trim().is_empty() => Some(Self::parse(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Self::default()),
            _ => None,
        }
    }

    /// Two passes: base `[tierN]` sections first, then `[tierN.low_veh]` / `[tierN.fps]` profiles
    /// cloned from the finished base (section order in the file does not matter).
    pub fn parse(text: &str) -> Self {
        let mut m = Self::default();
        let mut lines: Vec<(String, String, String)> = Vec::new();
        let mut sec = String::new();
        for line in text.lines() {
            let line = line.trim_start_matches('\u{FEFF}').split(['#', ';']).next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                sec = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                lines.push((sec.clone(), k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        for (sec, key, val) in &lines {
            if sec == "scene" {
                m.scene.apply_key(key, val);
                continue;
            }
            let spec = match tier_index_of_section(sec) {
                Some(0) => &mut m.quick,
                Some(1) => &mut m.standard,
                Some(_) => &mut m.deluxe,
                None => continue,
            };
            apply_manifest_key(spec, key, val);
        }
        for (sec, key, val) in &lines {
            let Some((base, profile)) = sec.split_once('.') else {
                continue;
            };
            let Some(i) = tier_index_of_section(base) else {
                continue;
            };
            let base_spec = m.spec_for(ServiceTier::from_index(i)).clone();
            let slot = match profile {
                "low_veh" => &mut m.low_veh[i],
                "fps" => &mut m.fps[i],
                _ => continue,
            };
            apply_manifest_key(slot.get_or_insert(base_spec), key, val);
        }
        m
    }

    pub fn spec_for_profile(&self, tier: ServiceTier, profile: AnimProfile) -> &ClipSpec {
        let over = match profile {
            AnimProfile::Norm => None,
            AnimProfile::LowVeh => self.low_veh[tier.index()].as_ref(),
            AnimProfile::Fps => self.fps[tier.index()].as_ref(),
        };
        over.unwrap_or_else(|| self.spec_for(tier))
    }

    pub fn spec_for(&self, tier: ServiceTier) -> &ClipSpec {
        match tier {
            ServiceTier::Quick => &self.quick,
            ServiceTier::Standard => &self.standard,
            ServiceTier::Deluxe => &self.deluxe,
        }
    }
}

/// Shipped `[tierN] enter_secs + exit_secs` and `loop_rate` (`default_anims.ini`):
/// a manifest without clip lengths (native seated pose) lasts as long as the shipped clips.
const SHIPPED_ENDS_SECS: [f32; 3] = [2.57 + 7.63, 5.20 + 12.53, 5.20 + 12.53];
const SHIPPED_LOOP_RATE: [f32; 3] = [0.910, 1.006, 1.006];

/// Her bone Jason's right hand rests over in the Quick loop (mid back).
const DRIVER_HAND_BONE: &str = "SKEL_Spine2";
/// IK point from that bone, car frame. Aimed 10 cm above it, his hand bone landed 11 to 15 cm toward her legs,
/// 7 to 15 cm forward and 10 to 17 cm higher (Windsor and Emperor): the mean is taken off.
const DRIVER_HAND_IK_FROM_BONE: Vec3 = Vec3 { x: -0.13, y: -0.11, z: -0.03, _w: 0.0 };

/// Whole turns of the Loop clip for `scale` (`[session] service_duration_scale`), at least one.
/// His right hand rests on her back while she lies across his lap (Quick loop, attached).
/// Quick: his right hand above her `DRIVER_HAND_BONE` (car z) where it rests on her back (Coquette,
/// Mesa, Minivan, Sandking: 9 to 11 cm). In the Infernus her back is level with his shoulder and the IK left
/// his fist 19 cm above it, in the air: the target is lowered until the hand is there, `HAND_IK_TRIM_RATE` at most.
pub const DRIVER_HAND_ABOVE_BONE_Z: f32 = 0.10;
pub const HAND_IK_TRIM_RATE: f32 = 0.10;
pub const HAND_IK_TRIM_MIN: f32 = -0.05;
pub const HAND_IK_TRIM_MAX: f32 = 0.25;

/// Step of the Quick hand trim (target lowered by it) for his hand `above` her bone: half a second to close the
/// gap, `HAND_IK_TRIM_RATE` at most, nothing under 1 cm.
fn hand_ik_trim_step(trim: f32, above: f32, dt: f32) -> f32 {
    let err = above - DRIVER_HAND_ABOVE_BONE_Z;
    if !err.is_finite() || err.abs() < 0.01 {
        return trim;
    }
    (trim + (err * dt / 0.5).clamp(-HAND_IK_TRIM_RATE * dt, HAND_IK_TRIM_RATE * dt)).clamp(HAND_IK_TRIM_MIN, HAND_IK_TRIM_MAX)
}

fn driver_hand_on_her_back(tier: ServiceTier, phase: AnimPhase, attached: bool) -> bool {
    tier == ServiceTier::Quick && phase == AnimPhase::Loop && attached
}

pub fn loop_turns(tier: ServiceTier, scale: f32) -> u32 {
    let scale = if scale.is_finite() { scale.clamp(0.5, 3.0) } else { 1.0 };
    ((tier.loop_turns() as f32 * scale).round() as u32).max(1)
}

/// Seconds of one turn of the Loop clip played at `loop_rate`.
pub fn loop_turn_secs(tier: ServiceTier, loop_rate: f32) -> f32 {
    let donor = if tier == ServiceTier::Quick { T1_LOOP_DONOR_SECS } else { T2_LOOP_DONOR_SECS };
    let rate = if loop_rate.is_finite() && loop_rate > 0.0 { loop_rate } else { 1.0 };
    donor / rate
}

/// Total service duration: `Enter` and `Exit` at their clips' full length, and a Loop clip that plays
/// whole turns (the original game counts loop cycles): it starts and ends [`CLIP_HANDOFF_SECS`] beyond the Loop
/// phase, so the Exit clip takes over at the end of a turn.
pub fn compute_effective_service_duration(tier: ServiceTier, spec: &ClipSpec, scale: f32) -> f32 {
    let i = tier.index();
    let (ends, rate) = if spec.enter_secs > 0.0 || spec.exit_secs > 0.0 {
        (spec.enter_secs + spec.exit_secs, spec.loop_rate)
    } else {
        (SHIPPED_ENDS_SECS[i], SHIPPED_LOOP_RATE[i])
    };
    ends + loop_turns(tier, scale) as f32 * loop_turn_secs(tier, rate) - 2.0 * CLIP_HANDOFF_SECS
}

/// Service duration before the turns (`max(14 / 22 / 32 s, enter + 6.5 / 7 / 13.5 s + exit)`).
fn legacy_service_duration(tier: ServiceTier, spec: &ClipSpec) -> f32 {
    let (secs, min_loop) = match tier {
        ServiceTier::Quick => (14.0, 6.5),
        ServiceTier::Standard => (22.0, 7.0),
        ServiceTier::Deluxe => (32.0, 13.5),
    };
    let required = if spec.enter_secs > 0.0 || spec.exit_secs > 0.0 {
        spec.enter_secs + min_loop + spec.exit_secs
    } else {
        0.0
    };
    f32::max(secs, required)
}

/// `(duration, witness pace)` of a service: the pace (legacy / new duration) makes a witness who
/// watches it all see as much as before the longer services.
pub fn service_timing(tier: ServiceTier, spec: &ClipSpec, scale: f32) -> (f32, f32) {
    let dur = compute_effective_service_duration(tier, spec, scale);
    (dur, legacy_service_duration(tier, spec) / dur.max(1.0))
}

/// `(enter_len, loop_end)` of a service of `total_duration` seconds (see [`evaluate_phase`]).
pub fn phase_bounds(total_duration: f32, enter_secs: f32, exit_secs: f32) -> (f32, f32) {
    let default_len = (total_duration * 0.15).clamp(1.2, 2.5);
    let mut enter_len = if enter_secs > 0.0 { enter_secs } else { default_len };
    let mut exit_len = if exit_secs > 0.0 { exit_secs } else { default_len };
    let max_ends = total_duration * 0.75;
    if enter_len + exit_len > max_ends {
        let k = max_ends / (enter_len + exit_len);
        enter_len *= k;
        exit_len *= k;
    }
    (enter_len, (total_duration - exit_len).max(enter_len))
}

/// Computes phase and normalized progress `(AnimPhase, phase_t)` given elapsed time and total duration.
/// Enter / Exit last `enter_secs` / `exit_secs` (the transition clips' lengths) when set, else 15% of the
/// service (1.2-2.5 s); together they take at most 75% of it (both shortened alike), the Loop the rest.
pub fn evaluate_phase(elapsed: f32, total_duration: f32, enter_secs: f32, exit_secs: f32) -> (AnimPhase, f32) {
    if total_duration <= 0.0 || elapsed < 0.0 {
        return (AnimPhase::Idle, 0.0);
    }
    let (enter_len, loop_end) = phase_bounds(total_duration, enter_secs, exit_secs);

    if elapsed < enter_len {
        (AnimPhase::Enter, (elapsed / enter_len).clamp(0.0, 1.0))
    } else if elapsed < loop_end {
        let span = (loop_end - enter_len).max(0.1);
        (AnimPhase::Loop, ((elapsed - enter_len) / span).clamp(0.0, 1.0))
    } else if elapsed < total_duration {
        let span = (total_duration - loop_end).max(0.1);
        (AnimPhase::Exit, ((elapsed - loop_end) / span).clamp(0.0, 1.0))
    } else {
        (AnimPhase::Idle, 1.0)
    }
}

/// Lead / lag of clip hand-offs. A non-looped Enter / Exit clip stops and blends out to the default
/// pose 0.32-0.43 s before its phase ends (all tiers, NPC and driver).
pub const CLIP_HANDOFF_SECS: f32 = 0.5;
/// Blend-in and blend-out of every clip (`ScriptedAnimDesc`).
const CLIP_BLEND_SECS: f32 = 0.35;

/// Phase whose clip should be playing at `elapsed`: the Loop clip starts [`CLIP_HANDOFF_SECS`] before
/// the end of Enter, and the Exit clip as much after the end of Loop, so each new clip blends in over
/// a clip still playing (never over the default pose) and Exit still runs until the service ends.
pub fn clip_dispatch_phase(elapsed: f32, total_duration: f32, enter_secs: f32, exit_secs: f32) -> AnimPhase {
    let (phase, _) = evaluate_phase(elapsed, total_duration, enter_secs, exit_secs);
    let (_, loop_end) = phase_bounds(total_duration, enter_secs, exit_secs);
    match phase {
        AnimPhase::Enter
            if evaluate_phase(elapsed + CLIP_HANDOFF_SECS, total_duration, enter_secs, exit_secs).0
                == AnimPhase::Loop =>
        {
            AnimPhase::Loop
        }
        AnimPhase::Exit if elapsed < loop_end + CLIP_HANDOFF_SECS => AnimPhase::Loop,
        p => p,
    }
}

/// Sampled original `SKEL_ROOT` `(x, y, z, yaw_deg)` keyframe in `seat_pside_f` space
/// extracted directly from `mini@prostitutes@sexnorm_veh`.
#[derive(Debug, Clone, Copy)]
pub struct RootKeyframe {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw_deg: f32,
}

/// Shortest-arc degree interpolation (handles `173 deg -> -165 deg` cleanly as `+22 deg`).
#[inline]
pub fn lerp_angle_deg(a: f32, b: f32, t: f32) -> f32 {
    let mut delta = (b - a) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta < -180.0 {
        delta += 360.0;
    }
    a + delta * t.clamp(0.0, 1.0)
}

fn eval_keyframes(keys: &[RootKeyframe], t: f32) -> RootKeyframe {
    debug_assert!(!keys.is_empty());
    if keys.len() == 1 {
        return keys[0];
    }
    let u = t.clamp(0.0, 1.0) * (keys.len() - 1) as f32;
    let i = (u.floor() as usize).min(keys.len() - 2);
    let f = smoothstep(u - i as f32);
    let a = keys[i];
    let b = keys[i + 1];
    RootKeyframe {
        x: a.x + (b.x - a.x) * f,
        y: a.y + (b.y - a.y) * f,
        z: a.z + (b.z - a.z) * f,
        yaw_deg: lerp_angle_deg(a.yaw_deg, b.yaw_deg, f),
    }
}

// Tier 1 (Express): enter `proposition_to_bj_p1+p2` (2.57 s), loop `bj_loop` (14.50 s), exit
// `bj_to_proposition_p1+p2` (7.63 s); Tier 2/3: `proposition_to_sex_p1+p2` (5.20 s), `sex_loop`,
// `sex_to_proposition_p1+p2` (12.53 s): the original `pb_prostitute` chain (`chain_dump.py`).
// Exact original SKEL_Pelvis trajectories in `seat_pside_f` space (`yaw_deg = 0.0`: retarget.py
// maps clips natively into the game's `-Y` clip frame so no 180-deg entity attach yaw is needed).
const T1_ENTER_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.058, y: -0.100, z: -0.028, yaw_deg: 0.0 },
    RootKeyframe { x: -0.037, y: -0.082, z: -0.025, yaw_deg: 0.0 },
    RootKeyframe { x: -0.014, y: -0.052, z: -0.021, yaw_deg: 0.0 },
    RootKeyframe { x: 0.003, y: -0.018, z: -0.017, yaw_deg: 0.0 },
    RootKeyframe { x: 0.015, y: 0.013, z: -0.011, yaw_deg: 0.0 },
    RootKeyframe { x: 0.017, y: 0.038, z: -0.001, yaw_deg: 0.0 },
    RootKeyframe { x: 0.011, y: 0.065, z: 0.027, yaw_deg: 0.0 },
    RootKeyframe { x: 0.005, y: 0.102, z: 0.080, yaw_deg: 0.0 },
    RootKeyframe { x: -0.002, y: 0.135, z: 0.164, yaw_deg: 0.0 },
    RootKeyframe { x: -0.024, y: 0.178, z: 0.265, yaw_deg: 0.0 },
    RootKeyframe { x: -0.079, y: 0.230, z: 0.340, yaw_deg: 0.0 },
    RootKeyframe { x: -0.131, y: 0.269, z: 0.375, yaw_deg: 0.0 },
    RootKeyframe { x: -0.176, y: 0.294, z: 0.386, yaw_deg: 0.0 },
    RootKeyframe { x: -0.214, y: 0.298, z: 0.388, yaw_deg: 0.0 },
    RootKeyframe { x: -0.245, y: 0.278, z: 0.381, yaw_deg: 0.0 },
    RootKeyframe { x: -0.272, y: 0.259, z: 0.353, yaw_deg: 0.0 },
    RootKeyframe { x: -0.283, y: 0.232, z: 0.323, yaw_deg: 0.0 },
    RootKeyframe { x: -0.277, y: 0.165, z: 0.303, yaw_deg: 0.0 },
    RootKeyframe { x: -0.274, y: 0.116, z: 0.300, yaw_deg: 0.0 },
    RootKeyframe { x: -0.277, y: 0.108, z: 0.299, yaw_deg: 0.0 },
];

const T1_LOOP_ROOT: [RootKeyframe; 11] = [
    RootKeyframe { x: -0.277, y: 0.109, z: 0.299, yaw_deg: 0.0 },
    RootKeyframe { x: -0.255, y: 0.086, z: 0.279, yaw_deg: 0.0 },
    RootKeyframe { x: -0.272, y: 0.087, z: 0.291, yaw_deg: 0.0 },
    RootKeyframe { x: -0.252, y: 0.080, z: 0.275, yaw_deg: 0.0 },
    RootKeyframe { x: -0.286, y: 0.090, z: 0.301, yaw_deg: 0.0 },
    RootKeyframe { x: -0.279, y: 0.091, z: 0.294, yaw_deg: 0.0 },
    RootKeyframe { x: -0.234, y: 0.077, z: 0.264, yaw_deg: 0.0 },
    RootKeyframe { x: -0.252, y: 0.091, z: 0.280, yaw_deg: 0.0 },
    RootKeyframe { x: -0.272, y: 0.116, z: 0.295, yaw_deg: 0.0 },
    RootKeyframe { x: -0.228, y: 0.101, z: 0.263, yaw_deg: 0.0 },
    RootKeyframe { x: -0.277, y: 0.109, z: 0.299, yaw_deg: 0.0 },
];

const T1_EXIT_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.276, y: 0.109, z: 0.299, yaw_deg: 0.0 },
    RootKeyframe { x: -0.248, y: 0.091, z: 0.264, yaw_deg: 0.0 },
    RootKeyframe { x: -0.258, y: 0.096, z: 0.251, yaw_deg: 0.0 },
    RootKeyframe { x: -0.264, y: 0.091, z: 0.231, yaw_deg: 0.0 },
    RootKeyframe { x: -0.274, y: 0.075, z: 0.222, yaw_deg: 0.0 },
    RootKeyframe { x: -0.244, y: 0.080, z: 0.218, yaw_deg: 0.0 },
    RootKeyframe { x: -0.191, y: 0.056, z: 0.186, yaw_deg: 0.0 },
    RootKeyframe { x: -0.152, y: 0.040, z: 0.154, yaw_deg: 0.0 },
    RootKeyframe { x: -0.116, y: 0.031, z: 0.164, yaw_deg: 0.0 },
    RootKeyframe { x: -0.040, y: 0.056, z: 0.280, yaw_deg: 0.0 },
    RootKeyframe { x: 0.000, y: 0.090, z: 0.355, yaw_deg: 0.0 },
    RootKeyframe { x: 0.010, y: 0.076, z: 0.230, yaw_deg: 0.0 },
    RootKeyframe { x: 0.023, y: 0.013, z: 0.010, yaw_deg: 0.0 },
    RootKeyframe { x: 0.020, y: -0.022, z: -0.008, yaw_deg: 0.0 },
    RootKeyframe { x: 0.016, y: -0.038, z: -0.016, yaw_deg: 0.0 },
    RootKeyframe { x: 0.017, y: -0.034, z: -0.008, yaw_deg: 0.0 },
    RootKeyframe { x: -0.039, y: -0.072, z: -0.023, yaw_deg: 0.0 },
    RootKeyframe { x: -0.071, y: -0.101, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.067, y: -0.103, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.106, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
];

// Tier 2/3 (Standard/Deluxe): clip[27] enter (5.23 s), clip[9] loop (4.77 s), clip[16] exit (13.27 s)
const T2_ENTER_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.085, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.058, y: -0.051, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.043, y: -0.073, z: -0.027, yaw_deg: 0.0 },
    RootKeyframe { x: -0.004, y: -0.094, z: 0.001, yaw_deg: 0.0 },
    RootKeyframe { x: 0.050, y: -0.058, z: 0.028, yaw_deg: 0.0 },
    RootKeyframe { x: 0.033, y: 0.026, z: 0.052, yaw_deg: 0.0 },
    RootKeyframe { x: -0.010, y: 0.049, z: 0.166, yaw_deg: 0.0 },
    RootKeyframe { x: -0.062, y: 0.085, z: 0.296, yaw_deg: 0.0 },
    RootKeyframe { x: -0.108, y: 0.081, z: 0.433, yaw_deg: 0.0 },
    RootKeyframe { x: -0.162, y: 0.093, z: 0.439, yaw_deg: 0.0 },
    RootKeyframe { x: -0.239, y: 0.153, z: 0.422, yaw_deg: 0.0 },
    RootKeyframe { x: -0.342, y: 0.228, z: 0.381, yaw_deg: 0.0 },
    RootKeyframe { x: -0.457, y: 0.249, z: 0.354, yaw_deg: 0.0 },
    RootKeyframe { x: -0.539, y: 0.211, z: 0.334, yaw_deg: 0.0 },
    RootKeyframe { x: -0.573, y: 0.166, z: 0.307, yaw_deg: 0.0 },
    RootKeyframe { x: -0.666, y: 0.112, z: 0.258, yaw_deg: 0.0 },
    RootKeyframe { x: -0.769, y: 0.105, z: 0.238, yaw_deg: 0.0 },
    RootKeyframe { x: -0.821, y: 0.098, z: 0.191, yaw_deg: 0.0 },
    RootKeyframe { x: -0.833, y: 0.105, z: 0.232, yaw_deg: 0.0 },
    RootKeyframe { x: -0.808, y: 0.143, z: 0.268, yaw_deg: 0.0 },
];

const T2_LOOP_ROOT: [RootKeyframe; 11] = [
    RootKeyframe { x: -0.808, y: 0.143, z: 0.267, yaw_deg: 0.0 },
    RootKeyframe { x: -0.851, y: 0.127, z: 0.215, yaw_deg: 0.0 },
    RootKeyframe { x: -0.818, y: 0.128, z: 0.257, yaw_deg: 0.0 },
    RootKeyframe { x: -0.836, y: 0.100, z: 0.239, yaw_deg: 0.0 },
    RootKeyframe { x: -0.826, y: 0.124, z: 0.216, yaw_deg: 0.0 },
    RootKeyframe { x: -0.816, y: 0.084, z: 0.267, yaw_deg: 0.0 },
    RootKeyframe { x: -0.833, y: 0.112, z: 0.213, yaw_deg: 0.0 },
    RootKeyframe { x: -0.818, y: 0.108, z: 0.231, yaw_deg: 0.0 },
    RootKeyframe { x: -0.820, y: 0.096, z: 0.243, yaw_deg: 0.0 },
    RootKeyframe { x: -0.826, y: 0.128, z: 0.190, yaw_deg: 0.0 },
    RootKeyframe { x: -0.808, y: 0.143, z: 0.267, yaw_deg: 0.0 },
];

const T2_EXIT_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.808, y: 0.143, z: 0.268, yaw_deg: 0.0 },
    RootKeyframe { x: -0.822, y: 0.110, z: 0.241, yaw_deg: 0.0 },
    RootKeyframe { x: -0.850, y: 0.117, z: 0.222, yaw_deg: 0.0 },
    RootKeyframe { x: -0.794, y: 0.121, z: 0.263, yaw_deg: 0.0 },
    RootKeyframe { x: -0.782, y: 0.153, z: 0.289, yaw_deg: 0.0 },
    RootKeyframe { x: -0.775, y: 0.143, z: 0.253, yaw_deg: 0.0 },
    RootKeyframe { x: -0.776, y: 0.120, z: 0.199, yaw_deg: 0.0 },
    RootKeyframe { x: -0.698, y: 0.097, z: 0.184, yaw_deg: 0.0 },
    RootKeyframe { x: -0.508, y: 0.064, z: 0.156, yaw_deg: 0.0 },
    RootKeyframe { x: -0.450, y: 0.101, z: 0.147, yaw_deg: 0.0 },
    RootKeyframe { x: -0.271, y: 0.090, z: 0.125, yaw_deg: 0.0 },
    RootKeyframe { x: -0.176, y: 0.026, z: 0.073, yaw_deg: 0.0 },
    RootKeyframe { x: -0.164, y: 0.030, z: 0.071, yaw_deg: 0.0 },
    RootKeyframe { x: -0.085, y: 0.062, z: 0.104, yaw_deg: 0.0 },
    RootKeyframe { x: 0.069, y: 0.046, z: 0.029, yaw_deg: 0.0 },
    RootKeyframe { x: 0.084, y: 0.006, z: 0.018, yaw_deg: 0.0 },
    RootKeyframe { x: 0.058, y: -0.019, z: 0.000, yaw_deg: 0.0 },
    RootKeyframe { x: 0.005, y: -0.042, z: -0.011, yaw_deg: 0.0 },
    RootKeyframe { x: -0.070, y: -0.100, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.067, y: -0.103, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
];

/// The original game's `pb_prostitute` scene around the act (pelvis, car space): `into_proposition` (seated -> the
/// `proposition_loop` wait pose), then `prop_to_sit` / `prop_to_sit_alt` (wait pose -> seated).
const INTRO_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: 0.026, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.071, z: -0.046, yaw_deg: 0.0 },
    RootKeyframe { x: 0.019, y: 0.062, z: -0.036, yaw_deg: 0.0 },
    RootKeyframe { x: 0.000, y: 0.050, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.020, y: 0.043, z: -0.026, yaw_deg: 0.0 },
    RootKeyframe { x: -0.033, y: 0.035, z: -0.013, yaw_deg: 0.0 },
    RootKeyframe { x: -0.041, y: -0.015, z: -0.016, yaw_deg: 0.0 },
    RootKeyframe { x: -0.047, y: -0.074, z: -0.026, yaw_deg: 0.0 },
    RootKeyframe { x: -0.052, y: -0.088, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.058, y: -0.093, z: -0.025, yaw_deg: 0.0 },
    RootKeyframe { x: -0.063, y: -0.096, z: -0.023, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.099, z: -0.025, yaw_deg: 0.0 },
    RootKeyframe { x: -0.069, y: -0.103, z: -0.028, yaw_deg: 0.0 },
    RootKeyframe { x: -0.070, y: -0.105, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.069, y: -0.104, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.069, y: -0.104, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.069, y: -0.105, z: -0.032, yaw_deg: 0.0 },
    RootKeyframe { x: -0.068, y: -0.106, z: -0.032, yaw_deg: 0.0 },
    RootKeyframe { x: -0.067, y: -0.107, z: -0.031, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
];
const OUTRO_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.108, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.108, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.108, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.061, y: -0.108, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.049, y: -0.105, z: -0.023, yaw_deg: 0.0 },
    RootKeyframe { x: -0.014, y: -0.083, z: -0.017, yaw_deg: 0.0 },
    RootKeyframe { x: 0.012, y: -0.011, z: -0.018, yaw_deg: 0.0 },
    RootKeyframe { x: 0.018, y: 0.049, z: -0.034, yaw_deg: 0.0 },
    RootKeyframe { x: 0.022, y: 0.072, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.075, z: -0.047, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.074, z: -0.047, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
];
const OUTRO_ALT_ROOT: [RootKeyframe; 21] = [
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.108, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.108, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.066, y: -0.108, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.065, y: -0.107, z: -0.030, yaw_deg: 0.0 },
    RootKeyframe { x: -0.061, y: -0.108, z: -0.029, yaw_deg: 0.0 },
    RootKeyframe { x: -0.049, y: -0.105, z: -0.023, yaw_deg: 0.0 },
    RootKeyframe { x: -0.014, y: -0.083, z: -0.017, yaw_deg: 0.0 },
    RootKeyframe { x: 0.013, y: -0.011, z: -0.019, yaw_deg: 0.0 },
    RootKeyframe { x: 0.018, y: 0.049, z: -0.034, yaw_deg: 0.0 },
    RootKeyframe { x: 0.022, y: 0.072, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.075, z: -0.047, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.074, z: -0.047, yaw_deg: 0.0 },
    RootKeyframe { x: 0.026, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
    RootKeyframe { x: 0.025, y: 0.073, z: -0.048, yaw_deg: 0.0 },
];

/// Donor loop clip lengths (s): original loop length x shipped `loop_rate` (`street_services_anims.ini`:
/// `rate = donor / source`, so `donor = rate x source`): Express 14.50 x 0.910, Standard 4.77 x 1.006.
const T1_LOOP_DONOR_SECS: f32 = 14.50 * 0.910;
const T2_LOOP_DONOR_SECS: f32 = 4.77 * 1.006;

/// Loop trajectory phase `0..1` from the time spent **in the Loop phase**, at the clip's live
/// playback rate (a clip of `donor` seconds played at `rate` loops every `donor / rate` s).
pub fn loop_phase_u(tier: ServiceTier, loop_elapsed: f32, loop_rate: f32) -> f32 {
    let donor = if tier == ServiceTier::Quick { T1_LOOP_DONOR_SECS } else { T2_LOOP_DONOR_SECS };
    let rate = if loop_rate.is_finite() && loop_rate > 0.0 { loop_rate } else { 1.0 };
    (loop_elapsed.max(0.0) * rate / donor).rem_euclid(1.0)
}

/// Cabin-space `(dx, dy, dz)` envelope relative to `seat_base_offset` keeping transitions inside
/// the cabin (no dash/glovebox lunge or roof spike) while leaving `T1_LOOP` / `T2_LOOP` intact so
/// `retarget.py`'s baked floor leg IK stays accurate.
pub const T1_ANCHOR_X_BOUNDS: (f32, f32) = (-0.34, 0.06);
pub const T1_ANCHOR_Y_BOUNDS: (f32, f32) = (-0.14, 0.14);
pub const T1_ANCHOR_Z_MAX: f32 = 0.24;
pub const T2_ANCHOR_X_BOUNDS: (f32, f32) = (-0.84, 0.04);
pub const T2_ANCHOR_Y_BOUNDS: (f32, f32) = (-0.14, 0.13);
pub const T2_ANCHOR_Z_MAX: f32 = 0.26;
pub const ANCHOR_Z_MIN: f32 = -0.02;
/// The menu scene keeps her pelvis on the car's own seat: the point where the game seats her (measured
/// just before the attach) plus this share of the original travel since `SCENE_SEAT_KEY`. The full travel put
/// it 22 cm back, inside the backrest, in every car (measured in game). `retarget.py`
/// `SCENE_PELVIS_SCALE` bakes the same travel into her leg IK.
const SCENE_SEAT_KEY: RootKeyframe = INTRO_ROOT[0];
const SCENE_PELVIS_SCALE: Vec3 = Vec3::new(0.5, 0.1, 0.0);
/// Pelvis minus attach offset right after the attach (same run, equal in 6 cars), then measured: each
/// clip carries its own pelvis track (`prop_to_sit` ended 5 cm aside and 4 cm above the seat).
const SCENE_ROOT_TO_PELVIS: Vec3 = Vec3::new(-0.016, -0.092, 0.030);
const SCENE_ROOT_TRACK_HZ: f32 = 6.0;
const SCENE_ROOT_TRACK_MAX: f32 = 0.12;
/// Torso lean (pelvis -> neck, degrees back) of the scene's seated ends. The native one follows the seat
/// (11 to 32 degrees over 6 cars), so she is attached and re-seated at its lean.
const SCENE_SEAT_LEAN_DEG: f32 = 15.5;
/// She leaves the native lean over this fraction of `into_proposition` (`retarget.py`
/// `INTRO_SEATED_CONVERGE`).
const INTRO_GLIDE_END: f32 = 0.20;
/// Abort from the menu: `prop_to_sit` from its sit-back (fraction) at this speed, 0.7 s before she flees.
const FAST_OUTRO_FROM: f32 = 0.50;
const FAST_OUTRO_SPEED: f32 = 1.25;

/// `[scene] hold` clip: its pelvis walks these lines (metres from the seat bone; `seat_hold.py`, same values),
/// so its phase picks the pelvis. The game ignores attach offsets on a seated ped.
const HOLD_PASSES: usize = 6;
const HOLD_X: (f32, f32) = (-0.13, 0.04);
const HOLD_Y: (f32, f32) = (-0.15, 0.07);
const HOLD_Z_AT_0: f32 = 0.047;
const HOLD_Z_PER_X: f32 = 0.64;
/// The hold clip is almost stopped (0.25 cm of path in a second).
const HOLD_RATE: f32 = 0.01;
/// A clip started this long ago is playing: the next one, or a stop, blends from it.
const HOLD_SETTLE_SECS: f32 = 0.05;

/// Phase of the hold clip nearest to `pelvis`, and the pelvis it gives.
fn seat_hold_phase(pelvis: Vec3) -> (f32, Vec3) {
    let corner = |k: usize| {
        let x = HOLD_X.0 + (HOLD_X.1 - HOLD_X.0) * (k / 2) as f32 / (HOLD_PASSES - 1) as f32;
        let y = if matches!(k % 4, 0 | 3) { HOLD_Y.0 } else { HOLD_Y.1 };
        Vec3::new(x, y, HOLD_Z_AT_0 + HOLD_Z_PER_X * x)
    };
    let (mut walked, mut best) = (0.0, (f32::INFINITY, 0.0, corner(0)));
    for k in 1..2 * HOLD_PASSES {
        let (a, b) = (corner(k - 1), corner(k));
        let d = Vec3::new(b.x - a.x, b.y - a.y, b.z - a.z);
        let len = a.dist(b);
        let along = ((pelvis.x - a.x) * d.x + (pelvis.y - a.y) * d.y + (pelvis.z - a.z) * d.z) / (len * len);
        let u = along.clamp(0.0, 1.0);
        let q = Vec3::new(a.x + d.x * u, a.y + d.y * u, a.z + d.z * u);
        if q.dist(pelvis) < best.0 {
            best = (q.dist(pelvis), walked + len * u, q);
        }
        walked += len;
    }
    (best.1 / walked, best.2)
}

/// Exponential anchor tracking rate (Hz) and maximum linear anchor speed (m/s) across frames.
const ANCHOR_SMOOTH_HZ: f32 = 10.0;
const MAX_ANCHOR_SPEED_MPS: f32 = 0.85;

/// Rotation about the car's lateral axis, positive leaning back (the attach's `x` rotation).
fn rotate_x(v: Vec3, deg: f32) -> Vec3 {
    let (s, c) = deg.to_radians().sin_cos();
    Vec3::new(v.x, v.y * c - v.z * s, v.y * s + v.z * c)
}

/// Her pelvis for an original scene key, on the seat of this car.
fn scene_pelvis(seat: Vec3, kf: RootKeyframe) -> Vec3 {
    Vec3::new(
        seat.x + (kf.x - SCENE_SEAT_KEY.x) * SCENE_PELVIS_SCALE.x,
        seat.y + (kf.y - SCENE_SEAT_KEY.y) * SCENE_PELVIS_SCALE.y,
        seat.z + (kf.z - SCENE_SEAT_KEY.z) * SCENE_PELVIS_SCALE.z,
    )
}

/// Original key of the scene's wait pose (`proposition_loop`): the last of `into_proposition`, the first of
/// every act Enter and the last of every act Exit.
const SCENE_WAIT_KEY: RootKeyframe = INTRO_ROOT[INTRO_ROOT.len() - 1];

/// Share of the scene's seat placement in an act's anchor: 1 while the original pelvis is over her own
/// seat (both ends of Enter and Exit), 0 once it has crossed to the driver (Loop, and the Loop end of
/// Enter and Exit), following the lateral travel of the original pelvis.
fn seat_end_weight(tier: ServiceTier, phase: AnimPhase, phase_t: f32) -> f32 {
    let (keys, lap_x): (&[RootKeyframe], f32) = match (tier, phase) {
        (ServiceTier::Quick, AnimPhase::Enter) => (&T1_ENTER_ROOT, T1_LOOP_ROOT[0].x),
        (ServiceTier::Quick, AnimPhase::Exit) => (&T1_EXIT_ROOT, T1_LOOP_ROOT[0].x),
        (_, AnimPhase::Enter) => (&T2_ENTER_ROOT, T2_LOOP_ROOT[0].x),
        (_, AnimPhase::Exit) => (&T2_EXIT_ROOT, T2_LOOP_ROOT[0].x),
        _ => return 0.0,
    };
    let crossed = (SCENE_WAIT_KEY.x - eval_keyframes(keys, phase_t).x) / (SCENE_WAIT_KEY.x - lap_x);
    1.0 - smoothstep(crossed)
}

/// `off` moved by `w` of the way from the act's seated end `end` onto the scene's wait anchor `wait`.
/// Seated, never under the wait height: the scene keeps her pelvis at the native seat height
/// (`SCENE_PELVIS_SCALE.z = 0`), the act's early Tier 2 dip took it 5-6 cm lower.
fn onto_scene_seat(off: Vec3, end: Vec3, wait: Vec3, w: f32) -> Vec3 {
    let w = w.clamp(0.0, 1.0);
    let b = Vec3::new(wait.x - end.x, wait.y - end.y, wait.z - end.z);
    if !b.is_finite_valid() {
        return off;
    }
    let z = off.z + b.z * w;
    Vec3::new(off.x + b.x * w, off.y + b.y * w, z + (wait.z - z).max(0.0) * w)
}

/// Smooths the passenger cabin anchor toward `target`, eliminating phase-boundary snaps and
/// capping single-frame jumps during lag spikes.
pub fn smooth_anchor_step(prev: Option<Vec3>, target: Vec3, dt: f32) -> Vec3 {
    let Some(cur) = prev.filter(|p| p.is_finite_valid()) else {
        return target;
    };
    if !target.is_finite_valid() || dt <= 0.0 {
        return cur;
    }
    let alpha = (1.0 - (-dt.clamp(0.0, 0.25) * ANCHOR_SMOOTH_HZ).exp()).clamp(0.0, 1.0);
    let mut step = Vec3::new(
        (target.x - cur.x) * alpha,
        (target.y - cur.y) * alpha,
        (target.z - cur.z) * alpha,
    );
    let dist = (step.x * step.x + step.y * step.y + step.z * step.z).sqrt();
    let max_step = MAX_ANCHOR_SPEED_MPS * dt.clamp(0.0, 0.25);
    if dist > max_step && dist > 1e-6 {
        let s = max_step / dist;
        step.x *= s;
        step.y *= s;
        step.z *= s;
    }
    Vec3::new(cur.x + step.x, cur.y + step.y, cur.z + step.z)
}

/// Dedicated Z adjustment (m) applied to the passenger cabin anchor under `AnimProfile::LowVeh`
/// so low sports coupes (`cheetah2`, `max.z = 0.65 m`) keep generous roof clearance.
pub const LOW_VEH_ANCHOR_Z_OFFSET: f32 = -0.04;
/// Longitudinal shift (m) ahead of the live driver's pelvis for Tier 2/3 (`Standard`/`Deluxe`) so
/// the straddling passenger sits on the driver's thighs instead of inside the upright torso/seatback.
pub const T2_DRIVER_LAP_FORWARD_Y: f32 = 0.25;
/// Vertical lift (m) above the live driver's pelvis for Tier 2/3 (`Standard`/`Deluxe`). Kept low
/// because `retarget.py` sits her upper body upright (`PASSENGER_SEX_UPRIGHT_DEG`): her head then
/// stays under low roofs; `retarget.py` `SEX_ANCHOR_Z_MAX` bakes the same height into her leg IK.
pub const T2_DRIVER_LAP_LIFT_Z: f32 = 0.20;
/// Forward shift (m) of the Tier 2/3 anchor while she sits in her own seat (blended out onto his lap):
/// the original seated pelvis ends 8 cm behind the game's native seated pelvis, which put her
/// in the seatback until the re-seat snapped her forward.
pub const T2_SEATED_POSE_FORWARD_Y: f32 = 0.08;
/// Driver pelvis relative to `seat_dside_f` (car y) when natively seated, minus her native pelvis relative
/// to `seat_pside_f` (Dominator -0.16 / -0.14, baller8 0.04 / -0.02, bison 0.04 / 0.01, burrito
/// 0.01 / -0.01 m), and the forward offset past that spot after which he is re-seated before a cabin scene.
pub const DRIVER_SEATED_PELVIS_Y: f32 = -0.02;
pub const DRIVER_SEATED_PELVIS_MAX_FWD_Y: f32 = 0.14;
/// His right shoulder ahead of his pelvis (car y) in an upright driver seat: Dominator -0.07, Baller,
/// Bison and Burrito -0.02 m. The Emperor reclines him to -0.15: on his lap she sat 9 cm ahead of his chest
/// (head in the windshield, hands over his shoulders), so Tier 2/3 move back by what he leans past this, up to
/// `DRIVER_RECLINE_MAX_BACK_Y`.
pub const DRIVER_UPRIGHT_SHOULDER_Y: f32 = -0.08;
pub const DRIVER_RECLINE_MAX_BACK_Y: f32 = 0.12;
/// Tier 2/3 loop: her pelvis ahead of the middle of his shoulders (car y) when her hands rest 3 cm past them.
/// 8 cars: 14.3 to 15.6 cm whatever his recline. Measured at the attach,
/// his recline missed the Infernus (shoulders 21 cm behind his pelvis in the act, 17 seated): her hands came
/// 14 cm short, at his mouth. The loop corrects what is left, `LAP_TRIM_RATE` at most.
pub const LAP_HER_PELVIS_AHEAD_OF_SHOULDERS_Y: f32 = 0.153;
pub const LAP_TRIM_RATE: f32 = 0.05;
/// The last `LAP_TRIM_ENTER_S` of Enter already read the loop's spot: 2.2 cm further ahead on average
/// (0.6 to 3.4 cm over the same 8 cars). Corrected there, faster, she reaches the loop in place: corrected in
/// the loop only, the first act of a car started with her hands at his chin and took 2 s to settle
/// (Infernus).
pub const LAP_TRIM_ENTER_S: f32 = 1.0;
pub const LAP_TRIM_ENTER_BIAS_Y: f32 = 0.022;
pub const LAP_TRIM_ENTER_RATE: f32 = 0.16;
pub const LAP_TRIM_MIN: f32 = -0.06;
pub const LAP_TRIM_MAX: f32 = 0.15;

/// Step of the Tier 2/3 trim toward `ahead` (her pelvis ahead of his shoulders). Loop: half a second to close
/// the gap, `LAP_TRIM_RATE` at most, nothing under 1 cm (the loop sways her 1 cm). End of Enter: aimed
/// `LAP_TRIM_ENTER_BIAS_Y` further ahead, a quarter of a second, `LAP_TRIM_ENTER_RATE` at most.
fn lap_trim_step(trim: f32, ahead: f32, dt: f32, entering: bool) -> f32 {
    let (bias, tau, rate) = if entering { (LAP_TRIM_ENTER_BIAS_Y, 0.25, LAP_TRIM_ENTER_RATE) } else { (0.0, 0.5, LAP_TRIM_RATE) };
    let err = ahead - LAP_HER_PELVIS_AHEAD_OF_SHOULDERS_Y - bias;
    if !err.is_finite() || err.abs() < 0.01 {
        return trim;
    }
    (trim + (err * dt / tau).clamp(-rate * dt, rate * dt)).clamp(LAP_TRIM_MIN, LAP_TRIM_MAX)
}

/// Tier 1: his lap (thighs 60 % to the knee) above his pelvis (car z), upright seats
/// (1 to 4 cm; the Emperor raises his knees, 7 cm, and her hands sank 10 to 13 cm into his thighs).
pub const DRIVER_LAP_RISE_REF_Z: f32 = 0.03;
/// Tier 1: his pelvis minus her seat (`seat_base_offset`, car z) in the Dominator, where her hands rest on his
/// thighs (1 to 2 cm); her lift follows the difference elsewhere.
pub const T1_LAP_REF_Z: f32 = -0.023;
/// Highest Tier 1 lift over her seat once it follows his lap (her head on his lap stays 20 cm under the roof).
pub const T1_LAP_LIFT_MAX: f32 = 0.34;

/// Driver pelvis Tier 1 lies on: raised by how far his lap rises above an upright seat's.
fn lap_height_for_quick(drv: Vec3, lap_rise_z: f32) -> Vec3 {
    Vec3::new(drv.x, drv.y, drv.z + (lap_rise_z - DRIVER_LAP_RISE_REF_Z).clamp(-0.08, 0.10))
}

/// Driver pelvis Tier 2/3 sit on: moved back by how far his shoulders lean past an upright seat.
fn lap_pelvis_for_recline(drv: Vec3, shoulder_ahead_y: f32) -> Vec3 {
    let back = (DRIVER_UPRIGHT_SHOULDER_Y - shoulder_ahead_y).clamp(0.0, DRIVER_RECLINE_MAX_BACK_Y);
    Vec3::new(drv.x, drv.y - back, drv.z)
}
/// Local spot beside the passenger door where she is put down when she cannot be re-seated.
const SEAT_CONFLICT_DROP_OFFSET: Vec3 = Vec3::new(1.7, 0.1, 0.0);

/// After detaching the cabin scene: re-seat her on seat 0 only when it is free and the car can
/// still drive; otherwise (seat taken by an intruder, dead car) she is put down beside the car.
pub const fn reseat_after_detach(seat0_free: bool, driveable: bool) -> bool {
    seat0_free && driveable
}

/// Evaluates the passenger's original cabin-space `(offset, yaw_deg)` relative to `seat_pside_f`,
/// anchored to `seat_base_offset` (live-calibrated from the ped's seated `SKEL_Pelvis` before detach),
/// scaled horizontally to match the live vehicle's driver <-> passenger seat span, and vertically
/// capped by `max_lift_z` (derived from the vehicle's live roof clearance) so transitions never clip
/// low sports-coupe roofs.
#[allow(clippy::too_many_arguments)]
pub fn sample_source_root_pose_calibrated(
    tier: ServiceTier,
    phase: AnimPhase,
    phase_t: f32,
    loop_elapsed: f32,
    loop_rate: f32,
    seat_span_scale: f32,
    seat_base_offset: Vec3,
    driver_pelvis_in_pseat: Option<Vec3>,
    max_lift_z: f32,
    seat_offset_y: f32,
    low_veh_z_offset: f32,
) -> (Vec3, f32) {
    let keys: &[RootKeyframe] = match (tier, phase) {
        (ServiceTier::Quick, AnimPhase::Enter) => &T1_ENTER_ROOT,
        (ServiceTier::Quick, AnimPhase::Loop) => &T1_LOOP_ROOT,
        (ServiceTier::Quick, AnimPhase::Exit) => &T1_EXIT_ROOT,
        (_, AnimPhase::Enter) => &T2_ENTER_ROOT,
        (_, AnimPhase::Loop) => &T2_LOOP_ROOT,
        (_, AnimPhase::Exit) => &T2_EXIT_ROOT,
        (_, AnimPhase::Idle) => {
            return (seat_base_offset, 0.0);
        }
    };
    let u = if phase == AnimPhase::Loop {
        loop_phase_u(tier, loop_elapsed, loop_rate)
    } else {
        phase_t
    };
    let kf = eval_keyframes(keys, u);
    let sx = seat_span_scale.clamp(0.75, 1.30);
    let (x_bounds, y_bounds, tier_z_max) = if tier == ServiceTier::Quick {
        (T1_ANCHOR_X_BOUNDS, T1_ANCHOR_Y_BOUNDS, T1_ANCHOR_Z_MAX)
    } else {
        (T2_ANCHOR_X_BOUNDS, T2_ANCHOR_Y_BOUNDS, T2_ANCHOR_Z_MAX)
    };
    // Relative to original seated passenger pelvis rest (`0.014, 0.022, -0.006`), clamped inside the
    // cabin envelope so Enter/Exit never lunge into the dash/roof or past the driver seat center.
    let rel_x = (kf.x - 0.014).clamp(x_bounds.0, x_bounds.1);
    let rel_y = (kf.y - 0.022).clamp(y_bounds.0, y_bounds.1);
    let lift_cap = max_lift_z.clamp(0.14, 0.34).min(tier_z_max);

    if let Some(drv) = driver_pelvis_in_pseat.filter(|p| p.is_finite_valid()) {
        if tier == ServiceTier::Quick {
            // Blend from passenger seat (`w=0`) toward the calibrated BJ hip point (`w=1`),
            // nudged +4 cm right and -4.5 cm lower so her head centers on the driver's lap.
            let w = ((-rel_x) / 0.291).clamp(0.0, 1.0);
            // `max().min()` rather than `clamp()`: the bounds cross on narrow cabins (driver pelvis
            // close to the passenger seat), where `f32::clamp` panics (`panic = "abort"`).
            let target_x = (drv.x + 0.50).max(drv.x + 0.35).min(seat_base_offset.x - 0.22);
            let target_y = drv.y + 0.09 + seat_offset_y;
            // Her head lies on his lap, far under any roof: no `LowVeh` drop. `drv.z` is his lap height
            // (`lap_height_for_quick`): she follows it, not her own seat.
            let raw_lift = (kf.z + 0.006) * 0.72 - 0.045 * w;
            let lap = ((drv.z - seat_base_offset.z) - T1_LAP_REF_Z).clamp(-0.10, 0.12);
            let dx = seat_base_offset.x + (target_x - seat_base_offset.x) * w;
            let dy = seat_base_offset.y + (target_y - seat_base_offset.y) * w + rel_y * (1.0 - w);
            let dz = seat_base_offset.z + (raw_lift.clamp(ANCHOR_Z_MIN, lift_cap) + lap * w).clamp(ANCHOR_Z_MIN, T1_LAP_LIFT_MAX);
            return (Vec3::new(dx, dy, dz), kf.yaw_deg);
        } else {
            // Tier 2/3 (`Standard` / `Deluxe`): align X strictly to the live driver's pelvis
            // (never overshooting into the driver door!) and place Y forward onto the driver's
            // thighs so her pelvis sits cleanly in front of the upright driver's torso/seatback.
            let w = ((-rel_x) / 0.822).clamp(0.0, 1.0);
            let target_x = drv.x;
            let target_y = drv.y + T2_DRIVER_LAP_FORWARD_Y + seat_offset_y;
            let console_arch = (w * (1.0 - w) * 4.0) * 0.08;
            let base_lift = (drv.z - seat_base_offset.z + T2_DRIVER_LAP_LIFT_Z)
                .clamp(ANCHOR_Z_MIN, lift_cap)
                + low_veh_z_offset;
            let dx = seat_base_offset.x + (target_x - seat_base_offset.x) * w;
            // Her own original travel (`proposition_loop` sits 13 cm back) fades out toward his lap.
            let dy = seat_base_offset.y
                + (target_y - seat_base_offset.y) * w
                + (T2_SEATED_POSE_FORWARD_Y + rel_y) * (1.0 - w);
            let dz = seat_base_offset.z + (base_lift * w + console_arch).clamp(ANCHOR_Z_MIN, lift_cap);
            return (Vec3::new(dx, dy, dz), kf.yaw_deg);
        }
    }

    // Fallback when driver pelvis bone was unavailable: clamp `rel_x * sx` inside `x_bounds`
    // so wide vehicles never push past the driver centerline.
    let dx = seat_base_offset.x + (rel_x * sx).clamp(x_bounds.0, x_bounds.1);
    let dy = seat_base_offset.y + rel_y + seat_offset_y;
    let raw_lift = (kf.z + 0.006) * 0.72 + low_veh_z_offset;
    let dz = seat_base_offset.z + raw_lift.clamp(ANCHOR_Z_MIN, lift_cap);
    (Vec3::new(dx, dy, dz), kf.yaw_deg)
}

/// Smoothstep `0..=1` blend curve for seat offset and phase transitions.
#[inline]
pub fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Exact `PLAY_ENTITY_SCRIPTED_ANIM` descriptor decoded from `sub_1444F2930` + `sub_144A4E870`
/// in the game's executable.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ScriptedAnimDesc {
    pub _header: u64,          // +0x00 (unused by sub_1444F2930)
    pub anim_dict_hash: u32,   // +0x08 (rdi+0x00)
    pub anim_clip_hash: u32,   // +0x0C (rdi+0x04)
    pub start_phase: f32,      // +0x10 (rdi+0x08)
    pub rate: f32,             // +0x14 (rdi+0x0C)
    pub weight: f32,           // +0x18 (rdi+0x10)
    pub filter_hash: u32,      // +0x1C (rdi+0x14)
    pub blend_in_delta: f32,   // +0x20 (rdi+0x18)
    pub blend_out_delta: f32,  // +0x24 (rdi+0x1C)
    pub duration_ms: i32,      // +0x28 (rdi+0x20)
    pub extra_slot: [u32; 2],  // +0x2C (rdi+0x24)
    pub playback_flags: u32,   // +0x34 (rdi+0x2C)
    pub anim_flags: u64,       // +0x38 (rdi+0x30) bit 0 = loop/hold
    pub secondary_flags: u64,  // +0x40 (rdi+0x38) bit 0 = secondary/upper-body task (0x98)
    pub extra_anim_flags: u64, // +0x48 (rdi+0x40)
    pub exit_blend: f32,       // +0x50 (rdi+0x48)
    pub clip_set_hash: u32,    // +0x54 (rdi+0x4C)
    pub initial_pos: [f32; 4], // +0x58 (rdi+0x50..0x5F)
    pub initial_rot: [f32; 4], // +0x68 (rdi+0x60..0x6F)
    pub rot_order: u32,        // +0x78 (rdi+0x70)
    pub extra_handle: [u32; 2],// +0x7C (rdi+0x74)
    pub _pad: u32,             // +0x84
    pub invert_flag: u8,       // +0x88 (rdi+0x80)
    pub _tail: [u8; 7],        // +0x89..0x8F
}

impl ScriptedAnimDesc {
    /// Creates a seated secondary animation descriptor with verified
    /// playback parameters (`blend_in/out = 4.0`, `exit_blend = -1.0`).
    pub fn seated_with_flags(
        dict_hash: u32,
        clip_hash: u32,
        rate: f32,
        looped: bool,
        secondary_flags: u64,
        extra_anim_flags: u64,
    ) -> Self {
        Self {
            _header: 0,
            anim_dict_hash: dict_hash,
            anim_clip_hash: clip_hash,
            start_phase: 0.0,
            rate: rate.clamp(0.25, 3.0),
            weight: 1.0,
            filter_hash: 0,
            // Verified in the game's scripts (`7408b51726cf6cc1.zscript`):
            // `+0x18` / `+0x1C` are blend durations in SECONDS (Rockstar passes `0.5f`).
            // Using 0.35 s gives crisp transitions and lets short Enter clips (2.6-3.4 s) play in full.
            blend_in_delta: CLIP_BLEND_SECS,
            blend_out_delta: CLIP_BLEND_SECS,
            duration_ms: -1,
            extra_slot: [0; 2],
            playback_flags: 0,
            anim_flags: u64::from(looped),
            secondary_flags,
            extra_anim_flags,
            exit_blend: -1.0,
            clip_set_hash: 0,
            initial_pos: [0.0; 4],
            initial_rot: [0.0; 4],
            rot_order: 0,
            extra_handle: [0; 2],
            _pad: 0,
            invert_flag: 0,
            _tail: [0; 7],
        }
    }

    pub fn seated_secondary(dict_hash: u32, clip_hash: u32, rate: f32, looped: bool) -> Self {
        // Verified in game: secondary task flags `(1, 0)` activate immediately
        // on seated peds with full bone motion, whereas `(0x20009, 0x8200)` failed activation on Enter.
        Self::seated_with_flags(dict_hash, clip_hash, rate, looped, 1, 0)
    }
}

/// Local `steeringwheel` bone rim grip offsets (10-and-2, verified from `buffalo6.zft`:
/// `steeringwheel` rim lies in its local `(ex, ez)` plane tilted ~20 deg toward driver).
pub const WHEEL_LEFT_RIM_OFFSET: Vec3 = Vec3::new(-0.155, 0.0, 0.055);
pub const WHEEL_RIGHT_RIM_OFFSET: Vec3 = Vec3::new(0.155, 0.0, 0.055);

pub struct AnimController {
    /// Shared: a frame holds it without copying the clip names.
    manifest: Arc<AnimManifest>,
    /// Path and modification time of the manifest in use.
    manifest_file: Option<(PathBuf, Option<SystemTime>)>,
    manifest_check: Instant,
    /// Manifest reloaded during a sequence: used from the next one (the clips in use stay streamed).
    pending_manifest: Option<Arc<AnimManifest>>,
    phase: AnimPhase,
    requested_dicts: Vec<u32>,
    player_requested_dicts: Vec<u32>,
    active_player_ped: Entity,
    active_npc_ped: Entity,
    active_veh: Entity,
    seat_bone_idx: i32,
    driver_seat_bone_idx: i32,
    wheel_bone_idx: i32,
    npc_back_bone_idx: i32,
    npc_pelvis_bone_idx: i32,
    player_r_hand_bone_idx: i32,
    player_l_upper_arm_bone_idx: i32,
    player_r_upper_arm_bone_idx: i32,
    seat_span_scale: f32,
    seat_base_offset: Vec3,
    /// His right shoulder ahead of his pelvis (car y), measured with `driver_pelvis_in_pseat`.
    driver_shoulder_ahead_y: f32,
    /// Tier 2/3: how much further back she sits than `lap_pelvis_for_recline` puts her, learnt in the loop,
    /// kept for the next act in the same car (`lap_trim_veh`).
    lap_trim_y: f32,
    lap_trim_veh: Entity,
    /// Quick: how far his hand's IK target is lowered, learnt from where his hand lands (`hand_ik_trim_step`).
    hand_ik_trim_z: f32,
    /// His lap (thighs 60 % to the knee) above his pelvis (car z), measured with it.
    driver_lap_rise_z: f32,
    driver_pelvis_in_pseat: Option<Vec3>,
    seat_max_lift_z: f32,
    /// `(tier, duration, witness pace)` fixed when the service starts: a scale changed during it
    /// applies to the next one.
    service_timing: Option<(ServiceTier, f32, f32)>,
    smoothed_anchor: Option<Vec3>,
    scene_attached: bool,
    dict_loaded: bool,
    player_dict_loaded: bool,
    allow_player_anim: bool,
    dispatched_phase: AnimPhase,
    player_dispatched_phase: AnimPhase,
    using_native_fallback: bool,
    seat_offset_applied: bool,
    last_npc_clip: Option<(u32, u32, f32, bool)>,
    last_player_clip: Option<(u32, u32, f32, bool)>,
    verify_timer: f32,
    telemetry_timer: f32,
    telemetry_last_phase: AnimPhase,
    debug_telemetry: bool,
    fallback_mode_used: bool,
    profile: AnimProfile,
    /// Seconds spent waiting for dictionaries (the service clock waits at most 4 s).
    stream_wait_secs: f32,
    logged_fallback_reason: bool,
    /// Original scene around the acts (`SceneStage::None` during an act).
    scene_stage: SceneStage,
    /// Seconds in `scene_stage`.
    scene_t: f32,
    /// Playback speed of the current scene stage (`FAST_OUTRO_SPEED` on an abort, else 1.0).
    scene_speed: f32,
    /// The outro plays `prop_to_sit_alt` (no act took place).
    outro_alt: bool,
    /// Native seat (seat-bone frame, car axes), measured at the attach: pelvis, and lean against the scene's.
    seat_pelvis: Vec3,
    seat_tilt_deg: f32,
    /// Pelvis minus attach offset, in her own (untilted) frame.
    root_to_pelvis: Vec3,
    /// Tilt applied by the last attach.
    scene_tilt_deg: f32,
    /// Share of the clip's own attach offset in use: 0 with her root on the seat bone, as the game seats her.
    anchor_blend: f32,
    /// Height of the passenger seat bone in the car while the game seats her: it sinks once she is attached.
    seat_height: f32,
    /// Seconds since the hold clip was last started (negative: not playing).
    hold_t: f32,
    /// She left her seat with the hold clip: the game keeps it for her, and at its height.
    seat_kept: bool,
}

/// Stage of the original `pb_prostitute` scene around the acts (cabin scene attached, no act playing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneStage {
    None,
    /// `into_proposition`: seated -> wait pose (when the menu opens).
    Intro,
    /// `proposition_loop`, looped: menu, between acts, post-service reply.
    Wait,
    /// `prop_to_sit` / `prop_to_sit_alt`: wait pose -> seated, then the re-seat and she gets out.
    Outro,
}

/// Manifest of the shipped clips, written when there is none, brought up to date otherwise.
const DEFAULT_MANIFEST: &str = include_str!("default_anims.ini");

/// Longest wait for streaming before the service clock runs anyway.
const MAX_STREAM_WAIT_SECS: f32 = 4.0;

impl AnimController {
    pub fn new(mods_dir: &Path, cfg: &Config) -> Self {
        let manifest_path = mods_dir.join(&cfg.anim_manifest_path);
        // Only with the clips: they replace the game's own, and without them the manifest would play
        // the game's music clips.
        if mods_dir.join(crate::clips::DIR).is_dir() {
            crate::ini_update::install(&manifest_path, DEFAULT_MANIFEST, crate::ini_update::RELEASED_ANIMS);
        }
        let mtime = modified_time(&manifest_path);
        let manifest = AnimManifest::load_from_ini(&manifest_path);
        Self {
            manifest_file: manifest.is_some().then_some((manifest_path, mtime)),
            manifest_check: Instant::now(),
            manifest: Arc::new(manifest.unwrap_or_default()),
            pending_manifest: None,
            phase: AnimPhase::Idle,
            requested_dicts: Vec::new(),
            player_requested_dicts: Vec::new(),
            active_player_ped: Entity::NONE,
            active_npc_ped: Entity::NONE,
            active_veh: Entity::NONE,
            seat_bone_idx: -1,
            driver_seat_bone_idx: -1,
            wheel_bone_idx: -1,
            npc_back_bone_idx: -1,
            npc_pelvis_bone_idx: -1,
            player_r_hand_bone_idx: -1,
            player_l_upper_arm_bone_idx: -1,
            player_r_upper_arm_bone_idx: -1,
            seat_span_scale: 1.0,
            seat_base_offset: Vec3::new(0.0, -0.14, 0.0),
            driver_pelvis_in_pseat: None,
            driver_shoulder_ahead_y: DRIVER_UPRIGHT_SHOULDER_Y,
            lap_trim_y: 0.0,
            lap_trim_veh: Entity::NONE,
            hand_ik_trim_z: 0.0,
            driver_lap_rise_z: DRIVER_LAP_RISE_REF_Z,
            seat_max_lift_z: 0.19,
            service_timing: None,
            smoothed_anchor: None,
            scene_attached: false,
            dict_loaded: false,
            player_dict_loaded: false,
            allow_player_anim: false,
            dispatched_phase: AnimPhase::Idle,
            player_dispatched_phase: AnimPhase::Idle,
            using_native_fallback: true,
            seat_offset_applied: false,
            last_npc_clip: None,
            last_player_clip: None,
            verify_timer: 0.0,
            telemetry_timer: 0.0,
            telemetry_last_phase: AnimPhase::Idle,
            debug_telemetry: cfg.debug_log,
            fallback_mode_used: false,
            profile: AnimProfile::Norm,
            stream_wait_secs: 0.0,
            logged_fallback_reason: false,
            scene_stage: SceneStage::None,
            scene_t: 0.0,
            scene_speed: 1.0,
            outro_alt: false,
            seat_pelvis: Vec3::default(),
            seat_tilt_deg: 0.0,
            root_to_pelvis: SCENE_ROOT_TO_PELVIS,
            scene_tilt_deg: 0.0,
            anchor_blend: 0.0,
            seat_height: 0.0,
            hold_t: -1.0,
            seat_kept: false,
        }
    }

    /// `true` once the service clock may run: dictionaries streamed (both actors), native
    /// fallback in use, or `MAX_STREAM_WAIT_SECS` elapsed. Keeps `Enter` from being clipped.
    pub fn clock_ready(&self) -> bool {
        self.using_native_fallback
            || (self.dict_loaded && (!self.allow_player_anim || self.player_dict_loaded))
            || self.stream_wait_secs >= MAX_STREAM_WAIT_SECS
    }

    /// Reloads the manifest when its file or its path changed (looked at every `POLL_INTERVAL`).
    pub fn poll_manifest(&mut self, mods_dir: &Path, cfg: &Config) {
        if self.manifest_check.elapsed() < POLL_INTERVAL {
            return;
        }
        self.manifest_check = Instant::now();
        let path = mods_dir.join(&cfg.anim_manifest_path);
        let mtime = modified_time(&path);
        if self.manifest_file.as_ref().is_some_and(|(p, m)| *p == path && *m == mtime) {
            return;
        }
        // Unreadable: the clips in use stay, the next check tries again.
        let Some(manifest) = AnimManifest::load_from_ini(&path) else { return };
        log_line(format_args!("animation manifest reloaded: {}", path.display()));
        self.manifest_file = Some((path, mtime));
        self.swap_manifest(manifest);
    }

    fn swap_manifest(&mut self, manifest: AnimManifest) {
        let manifest = Arc::new(manifest);
        if self.holds_state() {
            self.pending_manifest = Some(manifest);
        } else {
            self.manifest = manifest;
        }
    }

    /// A sequence or scene still holds clips, an attachment or a ped.
    fn holds_state(&self) -> bool {
        self.phase != AnimPhase::Idle
            || self.scene_attached
            || self.seat_offset_applied
            || !self.using_native_fallback
            || !self.requested_dicts.is_empty()
            || !self.player_requested_dicts.is_empty()
            || self.active_npc_ped.is_valid()
    }

    pub fn current_phase(&self) -> AnimPhase {
        self.phase
    }

    /// Duration of the service of `tier` (the one fixed when it started).
    pub fn effective_service_duration(&self, tier: ServiceTier) -> f32 {
        self.timing(tier).0
    }

    /// Witness pace of the service of `tier` (see [`service_timing`]).
    pub fn witness_pace(&self, tier: ServiceTier) -> f32 {
        self.timing(tier).1
    }

    fn timing(&self, tier: ServiceTier) -> (f32, f32) {
        match self.service_timing {
            Some((t, dur, pace)) if t == tier => (dur, pace),
            _ => service_timing(tier, self.manifest.spec_for_profile(tier, self.profile), 1.0),
        }
    }

    fn fix_service_timing(&mut self, tier: ServiceTier, cfg: &Config) {
        let (dur, pace) =
            service_timing(tier, self.manifest.spec_for_profile(tier, self.profile), cfg.service_duration_scale);
        self.service_timing = Some((tier, dur, pace));
    }

    pub fn is_using_native_fallback(&self) -> bool {
        self.using_native_fallback
    }

    /// True while the passenger is attached directly to the vehicle's `seat_pside_f` bone
    /// (the original game's `SYNCHRONIZED_SCENE`-style cabin lock).
    pub fn is_scene_attached(&self) -> bool {
        self.scene_attached
    }

    /// Starts streaming passenger (and optionally male driver) dictionaries and enters `Enter` phase.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_sequence(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        veh: Entity,
        tier: ServiceTier,
        cfg: &Config,
        allow_player_anim: bool,
        fps_active: bool,
    ) {
        let roof = (veh.is_valid() && rt.does_entity_exist(veh))
            .then(|| rt.get_model_dimensions(rt.get_entity_model_key(veh)))
            .flatten()
            .map(|(_, max_d)| max_d.z);
        // The clips of the act may be missing, or the option off since the menu scene began.
        let act = self.manifest.spec_for_profile(tier, choose_profile(fps_active, roof, cfg.low_vehicle_max_roof));
        let playable = cfg.experimental_scripted_anim
            && crate::clips::usable()
            && act.dict_hashes().iter().all(|&h| rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[h as u64]));
        if playable && self.scene_attached && matches!(self.scene_stage, SceneStage::Intro | SceneStage::Wait) {
            // F7 toggled in the menu: update the profile and disable or re-enable the driver's clip
            // accordingly (the menu scene kept the view it opened in).
            self.profile = choose_profile(fps_active, roof, cfg.low_vehicle_max_roof);
            if self.profile == AnimProfile::Fps && self.allow_player_anim {
                self.stop_player_clips(rt, player_ped);
            } else if allow_player_anim
                && self.profile != AnimProfile::Fps
                && !self.allow_player_anim
                && !self.using_native_fallback
            {
                let mut player_dict_hashes = self.manifest.spec_for_profile(tier, self.profile).player_dict_hashes();
                for h in self.manifest.scene.dict_hashes(true) {
                    if !player_dict_hashes.contains(&h) {
                        player_dict_hashes.push(h);
                    }
                }
                let p_exists = !player_dict_hashes.is_empty()
                    && rt.has_native(native_id::DOES_ANIM_DICT_EXIST)
                    && player_dict_hashes
                        .iter()
                        .all(|&h| rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[h as u64]));
                if p_exists {
                    for &h in &player_dict_hashes {
                        rt.call_void(native_id::REQUEST_ANIM_DICT, &[h as u64]);
                    }
                    self.player_requested_dicts = player_dict_hashes;
                    self.player_dict_loaded = false;
                    self.allow_player_anim = true;
                    self.active_player_ped = player_ped;
                }
            }
            self.continue_from_wait(rt, tier, cfg);
            self.fix_service_timing(tier, cfg);
            return;
        }
        self.stop_sequence(rt, player_ped, npc_ped);
        self.profile = choose_profile(fps_active, roof, cfg.low_vehicle_max_roof);
        self.fix_service_timing(tier, cfg);
        self.stream_wait_secs = 0.0;
        let spec = self.manifest.spec_for_profile(tier, self.profile);
        let mut dict_hashes = spec.dict_hashes();
        // Disable `_male` driver clip in `Fps` (1P F7) so framing stays steady and head-look stays free.
        let use_driver_clip = allow_player_anim && self.profile != AnimProfile::Fps;
        let mut player_dict_hashes = if use_driver_clip {
            spec.player_dict_hashes()
        } else {
            Vec::new()
        };
        // The original scene around the acts streams with the tier's clips.
        for h in self.manifest.scene.dict_hashes(false) {
            if !dict_hashes.contains(&h) {
                dict_hashes.push(h);
            }
        }
        if !player_dict_hashes.is_empty() {
            for h in self.manifest.scene.dict_hashes(true) {
                if !player_dict_hashes.contains(&h) {
                    player_dict_hashes.push(h);
                }
            }
        }
        self.phase = AnimPhase::Enter;
        self.using_native_fallback = true;
        self.allow_player_anim = false;
        self.active_npc_ped = npc_ped;
        self.active_player_ped = player_ped;
        self.active_veh = veh;
        if self.lap_trim_veh != veh {
            self.lap_trim_veh = veh;
            self.lap_trim_y = 0.0;
            self.hand_ik_trim_z = 0.0;
        }
        self.debug_telemetry = cfg.debug_log;
        self.telemetry_timer = 0.0;
        self.telemetry_last_phase = AnimPhase::Idle;
        // `-1` = no seat bone: never attach to bone 0 (vehicle root) by accident.
        self.seat_bone_idx = -1;
        self.driver_seat_bone_idx = -1;
        self.wheel_bone_idx = -1;
        self.npc_back_bone_idx = if npc_ped.is_valid() { rt.get_entity_bone_index_by_name(npc_ped, DRIVER_HAND_BONE) } else { -1 };
        self.npc_pelvis_bone_idx = if npc_ped.is_valid() { rt.get_entity_bone_index_by_name(npc_ped, "SKEL_Pelvis") } else { -1 };
        self.player_r_hand_bone_idx = if player_ped.is_valid() { rt.get_entity_bone_index_by_name(player_ped, "SKEL_R_Hand") } else { -1 };
        self.player_l_upper_arm_bone_idx = if player_ped.is_valid() { rt.get_entity_bone_index_by_name(player_ped, "SKEL_L_UpperArm") } else { -1 };
        self.player_r_upper_arm_bone_idx = if player_ped.is_valid() { rt.get_entity_bone_index_by_name(player_ped, "SKEL_R_UpperArm") } else { -1 };
        self.seat_span_scale = 1.0;
        self.seat_base_offset = Vec3::new(0.0, -0.14, 0.0);
        self.driver_pelvis_in_pseat = None;
        self.driver_shoulder_ahead_y = DRIVER_UPRIGHT_SHOULDER_Y;
        self.driver_lap_rise_z = DRIVER_LAP_RISE_REF_Z;
        self.seat_max_lift_z = 0.19;
        self.smoothed_anchor = None;

        if veh.is_valid() && rt.does_entity_exist(veh) {
            let p_idx = rt.get_entity_bone_index_by_name(veh, "seat_pside_f");
            let d_idx = rt.get_entity_bone_index_by_name(veh, "seat_dside_f");
            let w_idx = rt.get_entity_bone_index_by_name(veh, "steeringwheel");
            if p_idx >= 0 {
                self.seat_bone_idx = p_idx;
            }
            if d_idx >= 0 {
                self.driver_seat_bone_idx = d_idx;
            }
            if w_idx >= 0 {
                self.wheel_bone_idx = w_idx;
            }
            // Live-calibrate the seated pelvis offset relative to `seat_pside_f` while both peds
            // are still normally seated by the game's seat solver (before detaching the passenger).
            let veh_pos = rt.get_entity_coords(veh);
            let rx_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(1.0, 0.0, 0.0));
            let fy_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(0.0, 1.0, 0.0));
            let uz_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(0.0, 0.0, 1.0));
            let rx = Vec3::new(rx_w.x - veh_pos.x, rx_w.y - veh_pos.y, rx_w.z - veh_pos.z);
            let fy = Vec3::new(fy_w.x - veh_pos.x, fy_w.y - veh_pos.y, fy_w.z - veh_pos.z);
            let uz = Vec3::new(uz_w.x - veh_pos.x, uz_w.y - veh_pos.y, uz_w.z - veh_pos.z);
            let to_local = |w: Vec3| -> Vec3 {
                Vec3::new(
                    w.x * rx.x + w.y * rx.y + w.z * rx.z,
                    w.x * fy.x + w.y * fy.y + w.z * fy.z,
                    w.x * uz.x + w.y * uz.y + w.z * uz.z,
                )
            };
            let ped_pelvis_world = |ped: Entity| -> Option<Vec3> {
                if !ped.is_valid() || !rt.does_entity_exist(ped) {
                    return None;
                }
                let idx = rt.get_entity_bone_index_by_name(ped, "SKEL_Pelvis");
                let pos = if idx >= 0 {
                    rt.get_world_position_of_entity_bone(ped, idx)
                } else {
                    rt.get_entity_coords(ped)
                };
                pos.is_finite_valid().then_some(pos)
            };
            if p_idx >= 0
                && let Some(npc_pelvis) = ped_pelvis_world(npc_ped)
            {
                let p_pos = rt.get_world_position_of_entity_bone(veh, p_idx);
                if p_pos.is_finite_valid() {
                    let diff = Vec3::new(
                        npc_pelvis.x - p_pos.x,
                        npc_pelvis.y - p_pos.y,
                        npc_pelvis.z - p_pos.z,
                    );
                    let loc = to_local(diff);
                    if loc.is_finite_valid() && loc.x.abs() < 0.45 && loc.y.abs() < 0.65 && loc.z.abs() < 0.55 {
                        self.seat_base_offset = Vec3::new(
                            loc.x.clamp(-0.20, 0.20),
                            loc.y.clamp(-0.45, 0.25),
                            loc.z.clamp(-0.30, 0.22),
                        );
                    }
                    // Compute roof-safe vertical lift cap from the vehicle's live model height
                    // minus seated pelvis height (~0.56 m headroom needed for upright transitions).
                    let vmodel = rt.get_entity_model_key(veh);
                    if let Some((_, max_d)) = rt.get_model_dimensions(vmodel) {
                        let pelvis_veh_z = to_local(Vec3::new(
                            npc_pelvis.x - veh_pos.x,
                            npc_pelvis.y - veh_pos.y,
                            npc_pelvis.z - veh_pos.z,
                        ))
                        .z;
                        if max_d.z.is_finite() && pelvis_veh_z.is_finite() {
                            let headroom = max_d.z - pelvis_veh_z - 0.56;
                            self.seat_max_lift_z = headroom.clamp(0.15, 0.30);
                        }
                    }
                    // Measure live driver pelvis in `seat_pside_f` local frame so Tier 2/3 straddles
                    // directly on the driver's centerline & thighs across sedans, coupes, and SUVs.
                    if let Some(drv_pelvis) = ped_pelvis_world(player_ped) {
                        let mut drv_loc = to_local(Vec3::new(
                            drv_pelvis.x - p_pos.x,
                            drv_pelvis.y - p_pos.y,
                            drv_pelvis.z - p_pos.z,
                        ));
                        // Back-to-back services can leave the whole driver shifted ~0.26 m
                        // forward of his seat (hands through the dash); she would follow him into the
                        // wheel and roof. Re-seat him and calibrate on his normal seated spot, taken from
                        // her native one (`seat_base_offset`): SUVs, pickups and vans seat both peds 15-20 cm
                        // further forward of the seat bones than the Dominator, where a fixed spot re-seated
                        // a normally seated driver and put her 17-20 cm behind his lap.
                        if d_idx >= 0 {
                            let d_pos = rt.get_world_position_of_entity_bone(veh, d_idx);
                            let rel = to_local(Vec3::new(
                                drv_pelvis.x - d_pos.x,
                                drv_pelvis.y - d_pos.y,
                                drv_pelvis.z - d_pos.z,
                            ));
                            let seated_y = self.seat_base_offset.y + DRIVER_SEATED_PELVIS_Y;
                            if rel.is_finite_valid() && rel.y > seated_y + DRIVER_SEATED_PELVIS_MAX_FWD_Y {
                                rt.set_ped_into_vehicle(player_ped, veh, -1);
                                drv_loc.y -= rel.y - seated_y;
                                if self.debug_telemetry {
                                    log_line(format_args!(
                                        "anim_bridge: driver re-seated (pelvis {:.2} m ahead of seat bone)",
                                        rel.y
                                    ));
                                }
                            }
                        }
                        if drv_loc.is_finite_valid()
                            && drv_loc.x < -0.35
                            && drv_loc.x > -1.35
                            && drv_loc.y.abs() < 0.70
                            && drv_loc.z.abs() < 0.55
                        {
                            self.driver_pelvis_in_pseat = Some(drv_loc);
                            let sh_idx = rt.get_entity_bone_index_by_name(player_ped, "SKEL_R_UpperArm");
                            if sh_idx >= 0 {
                                let sh = rt.get_world_position_of_entity_bone(player_ped, sh_idx);
                                let ahead = to_local(Vec3::new(sh.x - drv_pelvis.x, sh.y - drv_pelvis.y, sh.z - drv_pelvis.z)).y;
                                if ahead.is_finite() && ahead.abs() < 0.5 {
                                    self.driver_shoulder_ahead_y = ahead;
                                }
                            }
                            let lap: Vec<f32> = ["L", "R"]
                                .iter()
                                .filter_map(|s| {
                                    let t = rt.get_entity_bone_index_by_name(player_ped, &format!("SKEL_{s}_Thigh"));
                                    let c = rt.get_entity_bone_index_by_name(player_ped, &format!("SKEL_{s}_Calf"));
                                    (t >= 0 && c >= 0).then(|| {
                                        let (t, c) = (rt.get_world_position_of_entity_bone(player_ped, t), rt.get_world_position_of_entity_bone(player_ped, c));
                                        let m = Vec3::new(t.x * 0.4 + c.x * 0.6, t.y * 0.4 + c.y * 0.6, t.z * 0.4 + c.z * 0.6);
                                        to_local(Vec3::new(m.x - drv_pelvis.x, m.y - drv_pelvis.y, m.z - drv_pelvis.z)).z
                                    })
                                })
                                .filter(|z| z.is_finite() && z.abs() < 0.4)
                                .collect();
                            if !lap.is_empty() {
                                self.driver_lap_rise_z = lap.iter().sum::<f32>() / lap.len() as f32;
                            }
                        }
                        let span_loc = to_local(Vec3::new(
                            npc_pelvis.x - drv_pelvis.x,
                            npc_pelvis.y - drv_pelvis.y,
                            npc_pelvis.z - drv_pelvis.z,
                        ));
                        let span = span_loc.x.abs();
                        if span.is_finite() && span > 0.35 && span < 1.60 {
                            self.seat_span_scale = (span / 0.80).clamp(0.75, 1.30);
                        }
                    } else if d_idx >= 0 {
                        let d_pos = rt.get_world_position_of_entity_bone(veh, d_idx);
                        let span = p_pos.dist_2d(d_pos);
                        if span.is_finite() && span > 0.35 && span < 1.60 {
                            self.seat_span_scale = (span / 0.80).clamp(0.75, 1.30);
                        }
                    }
                }
            } else if p_idx >= 0 && d_idx >= 0 {
                let p_pos = rt.get_world_position_of_entity_bone(veh, p_idx);
                let d_pos = rt.get_world_position_of_entity_bone(veh, d_idx);
                let span = p_pos.dist_2d(d_pos);
                if span.is_finite() && span > 0.35 && span < 1.60 {
                    self.seat_span_scale = (span / 0.80).clamp(0.75, 1.30);
                }
            }
        }

        // Probe whether the converted custom `.zcd` dictionaries actually exist in game streaming.
        let has_scripted_native = rt.has_native(native_id::PLAY_ENTITY_SCRIPTED_ANIM);
        let exists = has_scripted_native
            && crate::clips::usable()
            && rt.has_native(native_id::DOES_ANIM_DICT_EXIST)
            && dict_hashes
                .iter()
                .all(|&h| rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[h as u64]));

        if exists && cfg.experimental_scripted_anim {
            for &h in &dict_hashes {
                rt.call_void(native_id::REQUEST_ANIM_DICT, &[h as u64]);
            }
            self.dict_loaded = false;
            self.using_native_fallback = false;
            self.requested_dicts = dict_hashes;

            let p_exists = !player_dict_hashes.is_empty()
                && player_dict_hashes
                    .iter()
                    .all(|&h| rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[h as u64]));
            if p_exists {
                for &h in &player_dict_hashes {
                    rt.call_void(native_id::REQUEST_ANIM_DICT, &[h as u64]);
                }
                self.player_dict_loaded = false;
                self.allow_player_anim = true;
                self.active_player_ped = player_ped;
                self.player_requested_dicts = player_dict_hashes;
            }
            if cfg.debug_log {
                log_line(format_args!(
                    "anim_bridge: requested custom dicts npc={} player_anim={} ({} npc / {} player dicts, retarget_bones={})",
                    spec.dict,
                    self.allow_player_anim,
                    self.requested_dicts.len(),
                    self.player_requested_dicts.len(),
                    retarget_entry_count()
                ));
            }
        } else if !self.logged_fallback_reason || cfg.debug_log {
            // Fallback (no custom clip): she keeps RAGE's native seated pose and only the
            // `SET_SCRIPTED_ANIM_SEAT_OFFSET` rhythm plays; the service timer, recovery and
            // vocals run normally.
            self.logged_fallback_reason = true;
            log_line(format_args!(
                "anim_bridge: native seated fallback={} dict='{}' (scripted_native={}, retarget_bones={}, experimental_scripted_anim={}, dicts_present={exists}, profile={:?})",
                self.is_using_native_fallback(),
                spec.dict,
                has_scripted_native,
                retarget_entry_count(),
                cfg.experimental_scripted_anim,
                self.profile
            ));
        }

        // Keep head IK disabled on the passenger during scripted animation so SKEL_HEAD plays freely.
        // Driver `_male` clips only replace the torso: the donor's own neck, head, arm and finger tracks
        // stay in the dictionary (read back 2026-12-22), so the menu scene plays none on him.
        if npc_ped.is_valid() {
            rt.set_ped_can_head_ik(npc_ped, false);
        }
        self.dispatched_phase = AnimPhase::Idle;
        self.player_dispatched_phase = AnimPhase::Idle;
        self.last_npc_clip = None;
        self.last_player_clip = None;
        self.verify_timer = 0.0;
        self.fallback_mode_used = false;
    }

    /// Detaches her from the seat and attaches her to `seat_pside_f` at `off0` (original
    /// `SYNCHRONIZED_SCENE` equivalent): clears the seated posture lock so full-body motion and the
    /// cabin root travel play freely.
    /// `keep_pose`: her tasks stay, so the first clip blends in from her native pose.
    fn attach_cabin_scene(&mut self, rt: &NativeRuntime, npc_ped: Entity, off0: Vec3, yaw0: f32, keep_pose: bool) {
        let low_z = if self.profile == AnimProfile::LowVeh {
            LOW_VEH_ANCHOR_Z_OFFSET
        } else {
            0.0
        };
        let seat_world =
            rt.get_world_position_of_entity_bone(self.active_veh, self.seat_bone_idx);
        rt.set_entity_collision(npc_ped, false, false);
        // Instant 0-frame warp to the seat bone clears RAGE's internal `IsInVehicle` seat lock
        // without playing a door-exit animation (required before `ATTACH_ENTITY_TO_ENTITY` takes effect).
        if keep_pose && self.hold_t >= 0.0 && seat_world.is_finite_valid() {
            // The hold clip starts again at once in the same pose, so nothing of the reset shows.
            rt.clear_ped_tasks_keep_seat(npc_ped);
            rt.set_entity_coords_no_offset(npc_ped, seat_world);
            self.seat_kept = true;
        } else if keep_pose && seat_world.is_finite_valid() {
            rt.set_entity_coords_keep_tasks(npc_ped, seat_world);
        } else {
            rt.clear_ped_tasks_immediately(npc_ped);
            if seat_world.is_finite_valid() {
                rt.set_entity_coords_no_offset(npc_ped, seat_world);
            }
        }
        self.smoothed_anchor = Some(off0);
        rt.attach_entity_to_entity(
            npc_ped,
            self.active_veh,
            self.seat_bone_idx,
            off0,
            Vec3::new(0.0, 0.0, yaw0.to_radians()),
            false,
            true,
            true,
            2,
        );
        let still_in_veh = rt.is_ped_in_vehicle(npc_ped, self.active_veh);
        let attached_ok = rt.is_entity_attached_to_entity(npc_ped, self.active_veh);
        // Does the game keep seat 0 reserved for her while she is attached? (logged to settle it)
        let seat0_free = rt.is_vehicle_seat_free(self.active_veh, 0);
        self.scene_attached = true;
        log_line(format_args!(
            "anim_bridge: cabin scene attached (veh_bone={}, seat_span_scale={:.2}, max_lift_z={:.2}, base_off=({:.2},{:.2},{:.2}), drv_pelv={:?}, low_z={low_z:.2}, off0=({:.2},{:.2},{:.2}), yaw0={:.1}, in_veh_after={still_in_veh}, seat0_free={seat0_free}, attached={attached_ok})",
            self.seat_bone_idx,
            self.seat_span_scale,
            self.seat_max_lift_z,
            self.seat_base_offset.x,
            self.seat_base_offset.y,
            self.seat_base_offset.z,
            self.driver_pelvis_in_pseat.map(|v| (v.x, v.y, v.z)),
            off0.x,
            off0.y,
            off0.z,
            yaw0
        ));
    }

    /// Per-frame update during `InService`: synchronizes phase, seat offset, head IK,
    /// and decoded `PLAY_ENTITY_SCRIPTED_ANIM` dispatch when custom `.zcd` clips are loaded.
    #[allow(clippy::too_many_arguments)]
    pub fn update_sequence(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        tier: ServiceTier,
        elapsed: f32,
        total_duration: f32,
        dt: f32,
    ) {
        let manifest = Arc::clone(&self.manifest);
        let spec = manifest.spec_for_profile(tier, self.profile);
        let (next_phase, phase_t) =
            evaluate_phase(elapsed, total_duration, spec.enter_secs, spec.exit_secs);
        let clip_phase = clip_dispatch_phase(elapsed, total_duration, spec.enter_secs, spec.exit_secs);
        let (enter_len, _) = phase_bounds(total_duration, spec.enter_secs, spec.exit_secs);
        let loop_elapsed = (elapsed - enter_len).max(0.0);
        let dt = dt.clamp(0.0, 0.25);

        if !self.requested_dicts.is_empty()
            && !self.dict_loaded
            && self
                .requested_dicts
                .iter()
                .all(|&h| rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[h as u64]))
        {
            self.dict_loaded = true;
        }
        if self.allow_player_anim
            && !self.player_requested_dicts.is_empty()
            && !self.player_dict_loaded
            && self
                .player_requested_dicts
                .iter()
                .all(|&h| rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[h as u64]))
        {
            self.player_dict_loaded = true;
        }

        // Wait until both passenger (and optional driver) dicts are ready so both start in lockstep.
        // If only the optional driver dict failed to stream within `MAX_STREAM_WAIT_SECS`, drop it so
        // the already-loaded passenger animation starts cleanly instead of stalling the whole service.
        let mut both_ready = self.dict_loaded && (!self.allow_player_anim || self.player_dict_loaded);
        if !both_ready && !self.using_native_fallback {
            self.stream_wait_secs += dt;
            if self.stream_wait_secs >= MAX_STREAM_WAIT_SECS
                && self.dict_loaded
                && self.allow_player_anim
                && !self.player_dict_loaded
            {
                log_line(format_args!(
                    "anim_bridge: driver dict timed out after {MAX_STREAM_WAIT_SECS:.1} s; starting passenger clips alone"
                ));
                self.stop_player_clips(rt, player_ped);
                both_ready = true;
            }
        }

        // Attach passenger directly to the vehicle's `seat_pside_f` bone (the original game's `SYNCHRONIZED_SCENE`
        // equivalent): clears the idle seated posture lock so full-body motion + cabin root travel play freely.
        if !self.using_native_fallback
            && both_ready
            && !self.scene_attached
            && self.seat_bone_idx >= 0
            && npc_ped.is_valid()
            && self.active_veh.is_valid()
            && rt.does_entity_exist(self.active_veh)
            && rt.has_native(native_id::ATTACH_ENTITY_TO_ENTITY)
        {
            // Not from the menu scene: her seat is measured here, while the game still seats her, for the
            // seated ends of the act and the wait pose after it.
            self.measure_native_seat(rt, npc_ped);
            let (off0, yaw0) = self.act_anchor(tier, spec, next_phase, phase_t, loop_elapsed);
            self.attach_cabin_scene(rt, npc_ped, off0, yaw0, false);
        }

        let mut applied_anchor = self.seat_base_offset;
        if self.scene_attached
            && npc_ped.is_valid()
            && self.active_veh.is_valid()
            && rt.does_entity_exist(self.active_veh)
        {
            // Re-applied every frame (`this_frame_only = true`): nothing persists after detach.
            rt.set_entity_no_collision_entity(npc_ped, self.active_veh, true);
            if player_ped.is_valid() {
                rt.set_entity_no_collision_entity(npc_ped, player_ped, true);
            }
            let (target_off, yaw_deg) = self.act_anchor(tier, spec, next_phase, phase_t, loop_elapsed);
            let off = smooth_anchor_step(self.smoothed_anchor, target_off, dt);
            self.smoothed_anchor = Some(off);
            applied_anchor = off;
            rt.attach_entity_to_entity(
                npc_ped,
                self.active_veh,
                self.seat_bone_idx,
                off,
                Vec3::new(0.0, 0.0, yaw_deg.to_radians()),
                false,
                true,
                true,
                2,
            );
        }

        if !self.using_native_fallback
            && both_ready
            && clip_phase != self.dispatched_phase
            && npc_ped.is_valid()
        {
            let clip_name = match clip_phase {
                AnimPhase::Enter => Some((spec.enter_clip.as_str(), false)),
                AnimPhase::Loop => Some((spec.loop_clip.as_str(), true)),
                AnimPhase::Exit => Some((spec.exit_clip.as_str(), false)),
                AnimPhase::Idle => None,
            };
            if let Some((clip, looped)) = clip_name {
                let dict_name = spec.dict_for(clip_phase);
                let dict_hash = joaat(dict_name);
                let clip_hash = joaat(clip);
                let rate = spec.rate_for(clip_phase);
                // When detached onto the cabin anchor, run full-body primary task (0, 0) so no seat IK
                // clamps hips/spine; otherwise fall back to secondary seated task (1, 0).
                let mut desc = if self.scene_attached {
                    ScriptedAnimDesc::seated_with_flags(dict_hash, clip_hash, rate, looped, 0, 0)
                } else {
                    ScriptedAnimDesc::seated_secondary(dict_hash, clip_hash, rate, looped)
                };
                rt.call_void(
                    native_id::PLAY_ENTITY_SCRIPTED_ANIM,
                    &[npc_ped.a, npc_ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
                );
                let playing = rt.has_native(native_id::IS_ENTITY_PLAYING_ANIM)
                    && rt.call_bool(
                        native_id::IS_ENTITY_PLAYING_ANIM,
                        &[npc_ped.a, npc_ped.b, dict_hash as u64, clip_hash as u64, 3],
                    );
                log_line(format_args!(
                    "anim_bridge: dispatch NPC phase={clip_phase:?} dict={dict_hash:#010x} clip='{clip}' ({clip_hash:#010x}) rate={rate:.3} looped={looped} flags=({:#x},{:#x}) playing_imm={playing}",
                    desc.secondary_flags, desc.extra_anim_flags
                ));
                self.last_npc_clip = Some((dict_hash, clip_hash, rate, looped));
                self.fallback_mode_used = false;
                self.verify_timer = 0.85;
                self.dispatched_phase = clip_phase;
            }
        }

        if self.allow_player_anim
            && both_ready
            && clip_phase != self.player_dispatched_phase
            && player_ped.is_valid()
        {
            let p_clip_name = match clip_phase {
                AnimPhase::Enter if !spec.player_enter_clip.is_empty() => {
                    Some((spec.player_enter_clip.as_str(), false))
                }
                AnimPhase::Loop if !spec.player_loop_clip.is_empty() => {
                    Some((spec.player_loop_clip.as_str(), true))
                }
                AnimPhase::Exit if !spec.player_exit_clip.is_empty() => {
                    Some((spec.player_exit_clip.as_str(), false))
                }
                _ => None,
            };
            if let Some((clip, looped)) = p_clip_name {
                let dict_name = spec.player_dict_for(clip_phase);
                if !dict_name.is_empty() {
                    let dict_hash = joaat(dict_name);
                    let clip_hash = joaat(clip);
                    let rate = spec.player_rate_for(clip_phase);
                    let mut desc =
                        ScriptedAnimDesc::seated_secondary(dict_hash, clip_hash, rate, looped);
                    rt.call_void(
                        native_id::PLAY_ENTITY_SCRIPTED_ANIM,
                        &[player_ped.a, player_ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
                    );
                    let playing = rt.has_native(native_id::IS_ENTITY_PLAYING_ANIM)
                        && rt.call_bool(
                            native_id::IS_ENTITY_PLAYING_ANIM,
                            &[player_ped.a, player_ped.b, dict_hash as u64, clip_hash as u64, 3],
                        );
                    log_line(format_args!(
                        "anim_bridge: dispatch PLAYER phase={clip_phase:?} dict={dict_hash:#010x} clip='{clip}' ({clip_hash:#010x}) rate={rate:.3} looped={looped} flags=({:#x},{:#x}) playing_imm={playing}",
                        desc.secondary_flags, desc.extra_anim_flags
                    ));
                    self.last_player_clip = Some((dict_hash, clip_hash, rate, looped));
                    self.verify_timer = 0.85;
                    self.player_dispatched_phase = clip_phase;
                }
            }
        }

        // Deferred playback verification (~0.85 s after dispatch, once task graph has ticked).
        if self.verify_timer > 0.0 && rt.has_native(native_id::IS_ENTITY_PLAYING_ANIM) {
            self.verify_timer -= dt;
            if self.verify_timer <= 0.0 {
                let npc_playing = self.last_npc_clip.is_some_and(|(d, c, _, _)| {
                    npc_ped.is_valid()
                        && rt.call_bool(
                            native_id::IS_ENTITY_PLAYING_ANIM,
                            &[npc_ped.a, npc_ped.b, d as u64, c as u64, 3],
                        )
                });
                let player_playing = self.last_player_clip.is_some_and(|(d, c, _, _)| {
                    player_ped.is_valid()
                        && rt.call_bool(
                            native_id::IS_ENTITY_PLAYING_ANIM,
                            &[player_ped.a, player_ped.b, d as u64, c as u64, 3],
                        )
                });
                log_line(format_args!(
                    "anim_bridge: verify phase={:?} fallback_mode={} npc_playing_1s={} player_playing_1s={}",
                    self.dispatched_phase, self.fallback_mode_used, npc_playing, player_playing
                ));
                // If secondary task flags (1, 0) did not activate on an unattached seated NPC,
                // retry once with primary task flags (0, 0). Never switch the seated driver to
                // primary (0, 0) as that breaks the driver seat posture / lower-body lock.
                if !npc_playing && !self.scene_attached && !self.fallback_mode_used {
                    self.fallback_mode_used = true;
                    if let Some((d, c, rate, looped)) = self.last_npc_clip
                        && npc_ped.is_valid()
                    {
                        let mut desc =
                            ScriptedAnimDesc::seated_with_flags(d, c, rate, looped, 0, 0);
                        rt.call_void(
                            native_id::PLAY_ENTITY_SCRIPTED_ANIM,
                            &[npc_ped.a, npc_ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
                        );
                    }
                    log_line(format_args!(
                        "anim_bridge: retried NPC seated playback with primary flags=(0x0,0x0)"
                    ));
                    self.verify_timer = 0.85;
                }
            }
        }

        // Smooth seat offset synchronization (`Enter`: ramp up, `Loop`: subtle rhythmic modulation, `Exit`: ramp back to 0).
        let target_offset = match next_phase {
            AnimPhase::Enter => spec.seat_offset * smoothstep(phase_t),
            AnimPhase::Loop => {
                let wave = (elapsed * 3.2).sin() * 0.015;
                spec.seat_offset + wave
            }
            AnimPhase::Exit => spec.seat_offset * (1.0 - smoothstep(phase_t)),
            AnimPhase::Idle => 0.0,
        };

        if !self.scene_attached
            && npc_ped.is_valid()
            && rt.has_native(native_id::SET_SCRIPTED_ANIM_SEAT_OFFSET)
        {
            rt.call_void(
                native_id::SET_SCRIPTED_ANIM_SEAT_OFFSET,
                &[npc_ped.a, npc_ped.b, target_offset.to_bits() as u64],
            );
            self.seat_offset_applied = true;
        }

        // Torso-only driver clips leave clavicles/arms/hands/head to the game's native seated solver:
        // left hand on the rim, right hand resting on his thigh (native idle driving pose, Dominator).
        // In Quick she lies across his lap: his right hand goes on her back instead.
        let veh_alive = self.active_veh.is_valid() && rt.does_entity_exist(self.active_veh);
        if driver_hand_on_her_back(tier, next_phase, self.scene_attached) && veh_alive && player_ped.is_valid() && npc_ped.is_valid() {
            // World target: with her entity and a bone, his hand stayed at the same place whatever the bone.
            let bone = if self.npc_back_bone_idx >= 0 {
                self.npc_back_bone_idx
            } else {
                rt.get_entity_bone_index_by_name(npc_ped, DRIVER_HAND_BONE)
            };
            if bone >= 0 {
                let p = rt.get_world_position_of_entity_bone(npc_ped, bone);
                let o = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::default());
                let from = Vec3 { z: DRIVER_HAND_IK_FROM_BONE.z - self.hand_ik_trim_z, ..DRIVER_HAND_IK_FROM_BONE };
                let d = rt.get_offset_from_entity_in_world_coords(self.active_veh, from);
                let target = Vec3::new(p.x + d.x - o.x, p.y + d.y - o.y, p.z + d.z - o.z);
                if target.is_finite_valid() {
                    rt.set_arm_ik_target_world(player_ped, true, target);
                }
                let hand = if self.player_r_hand_bone_idx >= 0 {
                    self.player_r_hand_bone_idx
                } else {
                    rt.get_entity_bone_index_by_name(player_ped, "SKEL_R_Hand")
                };
                if hand >= 0 {
                    let h = rt.get_world_position_of_entity_bone(player_ped, hand);
                    let u = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(0.0, 0.0, 1.0));
                    let above = (h.x - p.x) * (u.x - o.x) + (h.y - p.y) * (u.y - o.y) + (h.z - p.z) * (u.z - o.z);
                    if above.is_finite() && above.abs() < 0.6 {
                        self.hand_ik_trim_z = hand_ik_trim_step(self.hand_ik_trim_z, above, dt);
                    }
                }
            }
        }

        // Tier 2/3: her hands on his shoulders, however far his seat leans him back.
        let entering = next_phase == AnimPhase::Enter && elapsed >= enter_len - LAP_TRIM_ENTER_S;
        if tier != ServiceTier::Quick
            && (next_phase == AnimPhase::Loop || entering)
            && self.scene_attached
            && veh_alive
            && player_ped.is_valid()
            && npc_ped.is_valid()
        {
            let her = if self.npc_pelvis_bone_idx >= 0 {
                self.npc_pelvis_bone_idx
            } else {
                rt.get_entity_bone_index_by_name(npc_ped, "SKEL_Pelvis")
            };
            let l = if self.player_l_upper_arm_bone_idx >= 0 {
                self.player_l_upper_arm_bone_idx
            } else {
                rt.get_entity_bone_index_by_name(player_ped, "SKEL_L_UpperArm")
            };
            let r = if self.player_r_upper_arm_bone_idx >= 0 {
                self.player_r_upper_arm_bone_idx
            } else {
                rt.get_entity_bone_index_by_name(player_ped, "SKEL_R_UpperArm")
            };
            if her >= 0 && l >= 0 && r >= 0 {
                let p = rt.get_world_position_of_entity_bone(npc_ped, her);
                let (a, b) = (rt.get_world_position_of_entity_bone(player_ped, l), rt.get_world_position_of_entity_bone(player_ped, r));
                let o = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::default());
                let f = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(0.0, 1.0, 0.0));
                let ahead = (p.x - (a.x + b.x) * 0.5) * (f.x - o.x) + (p.y - (a.y + b.y) * 0.5) * (f.y - o.y) + (p.z - (a.z + b.z) * 0.5) * (f.z - o.z);
                if ahead.is_finite() && ahead.abs() < 0.6 {
                    self.lap_trim_y = lap_trim_step(self.lap_trim_y, ahead, dt, entering);
                }
            }
        }

        // Objective placement & steering-wheel telemetry (`debug_log`): logs exact hand-to-wheel,
        // pelvis-to-seat, and smoothed cabin anchor on every phase change and every 0.5 s.
        if self.debug_telemetry
            && self.active_veh.is_valid()
            && rt.does_entity_exist(self.active_veh)
            && player_ped.is_valid()
        {
            self.telemetry_timer -= dt;
            let phase_changed = next_phase != self.telemetry_last_phase && next_phase != AnimPhase::Idle;
            if phase_changed || (next_phase != AnimPhase::Idle && self.telemetry_timer <= 0.0) {
                self.telemetry_last_phase = next_phase;
                self.telemetry_timer = 0.5;
                self.log_scene_telemetry(rt, player_ped, npc_ped, next_phase, phase_t, applied_anchor);
            }
        }

        if next_phase != self.phase {
            self.phase = next_phase;
        }
    }

    fn log_scene_telemetry(
        &self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        phase: AnimPhase,
        phase_t: f32,
        anchor: Vec3,
    ) {
        let bone_world = |e: Entity, name: &str| -> Option<Vec3> {
            if !e.is_valid() || !rt.does_entity_exist(e) {
                return None;
            }
            let idx = rt.get_entity_bone_index_by_name(e, name);
            if idx < 0 {
                return None;
            }
            let p = rt.get_world_position_of_entity_bone(e, idx);
            p.is_finite_valid().then_some(p)
        };
        let veh = self.active_veh;
        let wheel_hub = (self.wheel_bone_idx >= 0)
            .then(|| rt.get_world_position_of_entity_bone(veh, self.wheel_bone_idx))
            .filter(|p| p.is_finite_valid());
        let d_seat = (self.driver_seat_bone_idx >= 0)
            .then(|| rt.get_world_position_of_entity_bone(veh, self.driver_seat_bone_idx))
            .filter(|p| p.is_finite_valid());
        let p_seat = (self.seat_bone_idx >= 0)
            .then(|| rt.get_world_position_of_entity_bone(veh, self.seat_bone_idx))
            .filter(|p| p.is_finite_valid());
        let l_hand = bone_world(player_ped, "SKEL_L_Hand");
        let r_hand = bone_world(player_ped, "SKEL_R_Hand");
        let drv_pelv = bone_world(player_ped, "SKEL_Pelvis");
        let npc_pelv = bone_world(npc_ped, "SKEL_Pelvis");
        let npc_head = bone_world(npc_ped, "SKEL_Head");

        // Estimate world rim grip points from vehicle right/up axes around `steeringwheel` hub.
        let (d_l_rim_cm, d_r_rim_cm, d_l_hub_cm, d_r_hub_cm) = if let Some(hub) = wheel_hub {
            let vpos = rt.get_entity_coords(veh);
            let rx_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(1.0, 0.0, 0.0));
            let uz_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(0.0, 0.0, 1.0));
            let rx = Vec3::new(rx_w.x - vpos.x, rx_w.y - vpos.y, rx_w.z - vpos.z);
            let uz = Vec3::new(uz_w.x - vpos.x, uz_w.y - vpos.y, uz_w.z - vpos.z);
            let rim = |off: Vec3| Vec3::new(
                hub.x + rx.x * off.x + uz.x * off.z,
                hub.y + rx.y * off.x + uz.y * off.z,
                hub.z + rx.z * off.x + uz.z * off.z,
            );
            let l_rim = rim(WHEEL_LEFT_RIM_OFFSET);
            let r_rim = rim(WHEEL_RIGHT_RIM_OFFSET);
            (
                l_hand.map_or(-1.0, |p| p.dist(l_rim) * 100.0),
                r_hand.map_or(-1.0, |p| p.dist(r_rim) * 100.0),
                l_hand.map_or(-1.0, |p| p.dist(hub) * 100.0),
                r_hand.map_or(-1.0, |p| p.dist(hub) * 100.0),
            )
        } else {
            (-1.0, -1.0, -1.0, -1.0)
        };
        let drv_pelv_seat_cm = drv_pelv
            .zip(d_seat)
            .map_or(-1.0, |(a, b)| a.dist(b) * 100.0);
        let npc_pelv_pseat_cm = npc_pelv
            .zip(p_seat)
            .map_or(-1.0, |(a, b)| a.dist(b) * 100.0);
        let npc_pelv_drv_cm = npc_pelv
            .zip(drv_pelv)
            .map_or(-1.0, |(a, b)| a.dist(b) * 100.0);
        let npc_head_drv_cm = npc_head
            .zip(drv_pelv)
            .map_or(-1.0, |(a, b)| a.dist(b) * 100.0);

        log_line(format_args!(
            "anim_telemetry: phase={phase:?} t={phase_t:.2} profile={:?} attached={} anchor=({:.3},{:.3},{:.3}) wheel_idx={} L_hand_rim={d_l_rim_cm:.1}cm R_hand_rim={d_r_rim_cm:.1}cm L_hub={d_l_hub_cm:.1}cm R_hub={d_r_hub_cm:.1}cm drv_pelvis_seat={drv_pelv_seat_cm:.1}cm npc_pelv_pseat={npc_pelv_pseat_cm:.1}cm npc_pelvis_drv={npc_pelv_drv_cm:.1}cm npc_head_drv={npc_head_drv_cm:.1}cm",
            self.profile, self.scene_attached, anchor.x, anchor.y, anchor.z, self.wheel_bone_idx
        ));
    }

    /// The original scene around the acts is running (menu, between acts, reply, outro).
    pub fn scene_active(&self) -> bool {
        self.scene_stage != SceneStage::None
    }

    pub fn scene_stage(&self) -> SceneStage {
        self.scene_stage
    }

    /// When the menu opens (the original game's `pb_prostitute`): she leaves her native seated pose with
    /// `into_proposition`, then loops `proposition_loop` until a service starts (`begin_sequence`
    /// carries on from it) or she leaves (`begin_outro`). `false`: no scene (native fallback or an
    /// incomplete `[scene]` section), nothing left running.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_scene(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        veh: Entity,
        tier: ServiceTier,
        cfg: &Config,
        allow_player_anim: bool,
        fps_active: bool,
    ) -> bool {
        if !self.manifest.scene.is_complete() {
            return false;
        }
        self.begin_sequence(rt, player_ped, npc_ped, veh, tier, cfg, allow_player_anim, fps_active);
        if self.using_native_fallback || self.seat_bone_idx < 0 {
            self.stop_sequence(rt, player_ped, npc_ped);
            return false;
        }
        self.phase = AnimPhase::Idle;
        self.scene_stage = SceneStage::Intro;
        self.scene_t = 0.0;
        self.hold_t = -1.0;
        log_line(format_args!("anim_bridge: scene intro requested (menu)"));
        true
    }

    /// Position of one of her bones from the passenger seat bone, in car axes (with seat bone height).
    fn bone_from_seat_idx(&self, rt: &NativeRuntime, npc_ped: Entity, idx: i32) -> Option<(Vec3, f32)> {
        if idx < 0 {
            return None;
        }
        let b = rt.get_world_position_of_entity_bone(npc_ped, idx);
        let seat = rt.get_world_position_of_entity_bone(self.active_veh, self.seat_bone_idx);
        let o = rt.get_entity_coords(self.active_veh);
        let d = Vec3::new(b.x - seat.x, b.y - seat.y, b.z - seat.z);
        let wx = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(1.0, 0.0, 0.0));
        let wy = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(0.0, 1.0, 0.0));
        let wz = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(0.0, 0.0, 1.0));
        let v = Vec3::new(
            d.x * (wx.x - o.x) + d.y * (wx.y - o.y) + d.z * (wx.z - o.z),
            d.x * (wy.x - o.x) + d.y * (wy.y - o.y) + d.z * (wy.z - o.z),
            d.x * (wz.x - o.x) + d.y * (wz.y - o.y) + d.z * (wz.z - o.z),
        );
        let seat_h = (seat.x - o.x) * (wz.x - o.x) + (seat.y - o.y) * (wz.y - o.y) + (seat.z - o.z) * (wz.z - o.z);
        (v.is_finite_valid() && v.x.abs() < 1.0 && v.y.abs() < 1.0 && v.z.abs() < 1.2).then_some((v, seat_h))
    }

    /// Position of one of her bones from the passenger seat bone, in car axes.
    fn bone_from_seat(&self, rt: &NativeRuntime, npc_ped: Entity, bone: &str) -> Option<Vec3> {
        let idx = rt.get_entity_bone_index_by_name(npc_ped, bone);
        self.bone_from_seat_idx(rt, npc_ped, idx).map(|(v, _)| v)
    }

    /// Height of the passenger seat bone above the car's origin, along the car's own up axis.
    fn seat_bone_height(&self, rt: &NativeRuntime) -> f32 {
        let s = rt.get_world_position_of_entity_bone(self.active_veh, self.seat_bone_idx);
        let o = rt.get_entity_coords(self.active_veh);
        let up = rt.get_offset_from_entity_in_world_coords(self.active_veh, Vec3::new(0.0, 0.0, 1.0));
        (s.x - o.x) * (up.x - o.x) + (s.y - o.y) * (up.y - o.y) + (s.z - o.z) * (up.z - o.z)
    }

    /// Where and how this car seats her, read while the game still does.
    fn measure_native_seat(&mut self, rt: &NativeRuntime, npc_ped: Entity) {
        let pelvis = self.bone_from_seat(rt, npc_ped, "SKEL_Pelvis");
        self.seat_pelvis = pelvis.unwrap_or(self.seat_base_offset);
        self.seat_tilt_deg = match (pelvis, self.bone_from_seat(rt, npc_ped, "SKEL_Neck0")) {
            (Some(p), Some(n)) => {
                ((p.y - n.y).atan2(n.z - p.z).to_degrees() - SCENE_SEAT_LEAN_DEG).clamp(-20.0, 25.0)
            }
            _ => 0.0,
        };
        self.root_to_pelvis = SCENE_ROOT_TO_PELVIS;
        self.seat_height = self.seat_bone_height(rt);
        log_line(format_args!(
            "anim_bridge: native seat pelvis=({:.3},{:.3},{:.3}) measured={} tilt={:.1}deg",
            self.seat_pelvis.x,
            self.seat_pelvis.y,
            self.seat_pelvis.z,
            pelvis.is_some(),
            self.seat_tilt_deg
        ));
    }

    /// Follows the pelvis track of the playing clip (car at rest: bones lag a moving car).
    /// Returns the measured seat-bone height when available so `Outro` does not re-query the vehicle basis.
    fn track_scene_root(&mut self, rt: &NativeRuntime, npc_ped: Entity, dt: f32) -> Option<f32> {
        let off = self.smoothed_anchor?;
        if rt.get_entity_speed(self.active_veh) > 0.3 {
            return None;
        }
        let idx = if self.npc_pelvis_bone_idx >= 0 {
            self.npc_pelvis_bone_idx
        } else {
            let i = rt.get_entity_bone_index_by_name(npc_ped, "SKEL_Pelvis");
            self.npc_pelvis_bone_idx = i;
            i
        };
        let (p, seat_h) = self.bone_from_seat_idx(rt, npc_ped, idx)?;
        let m = rotate_x(Vec3::new(p.x - off.x, p.y - off.y, p.z - off.z), -self.scene_tilt_deg);
        let k = 1.0 - (-dt * SCENE_ROOT_TRACK_HZ).exp();
        let step = |cur: f32, m: f32, r: f32| cur + (m.clamp(r - SCENE_ROOT_TRACK_MAX, r + SCENE_ROOT_TRACK_MAX) - cur) * k;
        self.root_to_pelvis = Vec3::new(
            step(self.root_to_pelvis.x, m.x, SCENE_ROOT_TO_PELVIS.x),
            step(self.root_to_pelvis.y, m.y, SCENE_ROOT_TO_PELVIS.y),
            step(self.root_to_pelvis.z, m.z, SCENE_ROOT_TO_PELVIS.z),
        );
        Some(seat_h)
    }

    /// Stops the driver's clip and drops his dictionaries: the rest of the scene plays without them.
    /// The driver's own clip may play: only then does his view matter during an act.
    pub fn moves_the_driver(&self) -> bool {
        self.allow_player_anim
    }

    /// F7 to first person during an act: his clip stops until the next act, hers and the length of the act stay.
    pub fn stop_the_driver(&mut self, rt: &NativeRuntime, player_ped: Entity) {
        if self.allow_player_anim {
            self.stop_player_clips(rt, player_ped);
        }
    }

    fn stop_player_clips(&mut self, rt: &NativeRuntime, player_ped: Entity) {
        let target = if self.active_player_ped.is_valid() { self.active_player_ped } else { player_ped };
        if target.is_valid() && rt.does_entity_exist(target) {
            rt.call_void(native_id::STOP_ANIM_PLAYBACK, &[target.a, target.b, 0, 1]);
        }
        for dict_hash in std::mem::take(&mut self.player_requested_dicts) {
            rt.call_void(native_id::REMOVE_ANIM_DICT, &[dict_hash as u64]);
        }
        self.player_dict_loaded = false;
        self.allow_player_anim = false;
        self.player_dispatched_phase = AnimPhase::Idle;
        self.last_player_clip = None;
        log_line(format_args!("anim_bridge: first person: the driver's clip stops for the act"));
    }

    /// A service starts from the wait loop: keeps the cabin scene, its calibration and anchor, and
    /// streams the tier's clips; `update_sequence` then dispatches the Enter over the wait loop.
    fn continue_from_wait(&mut self, rt: &NativeRuntime, tier: ServiceTier, cfg: &Config) {
        let spec = self.manifest.spec_for_profile(tier, self.profile).clone();
        for h in spec.dict_hashes() {
            if !self.requested_dicts.contains(&h) {
                rt.call_void(native_id::REQUEST_ANIM_DICT, &[h as u64]);
                self.requested_dicts.push(h);
                self.dict_loaded = false;
            }
        }
        if self.allow_player_anim {
            let p_hashes = spec.player_dict_hashes();
            let p_exists = !p_hashes.is_empty()
                && rt.has_native(native_id::DOES_ANIM_DICT_EXIST)
                && p_hashes.iter().all(|&h| rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[h as u64]));
            if p_exists {
                for h in p_hashes {
                    if !self.player_requested_dicts.contains(&h) {
                        rt.call_void(native_id::REQUEST_ANIM_DICT, &[h as u64]);
                        self.player_requested_dicts.push(h);
                        self.player_dict_loaded = false;
                    }
                }
            } else {
                self.stop_player_clips(rt, self.active_player_ped);
            }
        }
        // Over the intro her offset is the anchor times its blend (0 in the hold clip): the act's anchor
        // glides from there (Tier 1: 7 cm in one frame).
        if let Some(a) = self.smoothed_anchor {
            let b = self.anchor_blend.clamp(0.0, 1.0);
            self.smoothed_anchor = Some(Vec3::new(a.x * b, a.y * b, a.z * b));
        }
        self.phase = AnimPhase::Enter;
        self.scene_stage = SceneStage::None;
        self.scene_t = 0.0;
        self.hold_t = -1.0;
        self.dispatched_phase = AnimPhase::Idle;
        self.player_dispatched_phase = AnimPhase::Idle;
        self.last_npc_clip = None;
        self.last_player_clip = None;
        self.verify_timer = 0.0;
        self.fallback_mode_used = false;
        self.stream_wait_secs = 0.0;
        self.debug_telemetry = cfg.debug_log;
        self.telemetry_timer = 0.0;
        self.telemetry_last_phase = AnimPhase::Idle;
        log_line(format_args!("anim_bridge: service {tier:?} starts from the wait loop"));
    }

    /// Plays one scene clip: her on the cabin anchor (full-body primary task), the driver seated
    /// (secondary task, torso-only clips).
    #[allow(clippy::too_many_arguments)]
    fn play_scene_clip(&self, rt: &NativeRuntime, ped: Entity, clip: &SceneClip, looped: bool, driver: bool, from: f32, blend_in: f32) {
        if !clip.is_set() || !ped.is_valid() || !rt.does_entity_exist(ped) {
            return;
        }
        let (d, c, rate) = (joaat(&clip.dict), joaat(&clip.clip), clip.rate_or_one() * self.scene_speed);
        let mut desc = if driver {
            ScriptedAnimDesc::seated_secondary(d, c, rate, looped)
        } else {
            ScriptedAnimDesc::seated_with_flags(d, c, rate, looped, 0, 0)
        };
        desc.start_phase = from;
        desc.blend_in_delta = blend_in;
        rt.call_void(
            native_id::PLAY_ENTITY_SCRIPTED_ANIM,
            &[ped.a, ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
        );
    }

    /// Starts the hold clip where its pelvis is the one measured in this car.
    fn play_hold(&mut self, rt: &NativeRuntime, npc_ped: Entity, blend_in: f32) {
        let hold = &self.manifest.scene.hold;
        let mut desc = ScriptedAnimDesc::seated_with_flags(joaat(&hold.dict), joaat(&hold.clip), 1.0, false, 0, 0);
        desc.rate = HOLD_RATE;
        desc.start_phase = seat_hold_phase(self.seat_pelvis).0;
        desc.blend_in_delta = blend_in;
        rt.call_void(
            native_id::PLAY_ENTITY_SCRIPTED_ANIM,
            &[npc_ped.a, npc_ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
        );
        self.hold_t = 0.0;
    }

    #[allow(clippy::too_many_arguments)]
    fn play_scene_pair(
        &self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        npc_clip: &SceneClip,
        player_clip: &SceneClip,
        looped: bool,
        from: f32,
    ) {
        self.play_scene_clip(rt, npc_ped, npc_clip, looped, false, from, CLIP_BLEND_SECS);
        if self.allow_player_anim {
            self.play_scene_clip(rt, player_ped, player_clip, looped, true, from, CLIP_BLEND_SECS);
        }
    }

    /// After the Exit (the original game's `pb_prostitute` state 5): both actors loop `proposition_loop`, still in
    /// the cabin scene, until the next service, the post-service reply or the outro.
    /// `false` (nothing changed) when the cabin scene or the Exit clip is not playing.
    pub fn hold_end_pose(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        _tier: ServiceTier,
    ) -> bool {
        let scene = self.manifest.scene.clone();
        if !self.scene_attached
            || self.using_native_fallback
            || self.dispatched_phase != AnimPhase::Exit
            || !scene.wait.is_set()
            || !npc_ped.is_valid()
            || !rt.does_entity_exist(npc_ped)
        {
            return false;
        }
        self.play_scene_pair(rt, player_ped, npc_ped, &scene.wait, &scene.player_wait, true, 0.0);
        self.phase = AnimPhase::Idle;
        self.scene_stage = SceneStage::Wait;
        self.scene_t = 0.0;
        log_line(format_args!(
            "anim_bridge: holding the Exit end pose until the post-service reply (wait_clip='{}' rate={:.3})",
            scene.wait.clip,
            scene.wait.rate_or_one()
        ));
        true
    }

    /// Before she gets out (the original game's `func_107`): `prop_to_sit` (`prop_to_sit_alt` when `no_act`) from
    /// the wait pose; `tick_scene` returns `true` once she is seated again. `false`: no outro.
    /// `fast` (abort): only the sit-back, sped up.
    pub fn begin_outro(&mut self, rt: &NativeRuntime, player_ped: Entity, npc_ped: Entity, no_act: bool, fast: bool) -> bool {
        let scene = self.manifest.scene.clone();
        let clip = if no_act && scene.outro_alt.is_set() { &scene.outro_alt } else { &scene.outro };
        if !self.scene_attached
            || !matches!(self.scene_stage, SceneStage::Intro | SceneStage::Wait)
            || !clip.is_set()
        {
            return false;
        }
        let from = if fast { FAST_OUTRO_FROM } else { 0.0 };
        self.scene_speed = if fast { FAST_OUTRO_SPEED } else { 1.0 };
        self.play_scene_pair(rt, player_ped, npc_ped, clip, &scene.player_outro, false, from);
        self.outro_alt = no_act && scene.outro_alt.is_set();
        self.scene_stage = SceneStage::Outro;
        self.scene_t = from * clip.secs_or(2.93);
        self.hold_t = -1.0;
        log_line(format_args!("anim_bridge: scene outro '{}' (no_act={no_act}, fast={fast})", clip.clip));
        true
    }

    /// Attach offset that puts her pelvis on the seat for an original scene pelvis key, leaned by `tilt_deg`.
    fn scene_anchor(&self, kf: RootKeyframe, tilt_deg: f32) -> Vec3 {
        let p = scene_pelvis(self.seat_pelvis, kf);
        let r = rotate_x(self.root_to_pelvis, tilt_deg);
        Vec3::new(p.x - r.x, p.y - r.y, p.z - r.z)
    }

    /// Cabin anchor of an act (`sample_source_root_pose_calibrated`) with both seated ends moved onto the
    /// scene's wait anchor: Enter starts and Exit ends where the scene holds her. Alone, the act mapping
    /// put her pelvis 10-28 cm behind it (in the backrest), and the anchor slid between the two in 0.4 s
    /// when an act started from, or ended into, the wait loop.
    fn act_anchor(&self, tier: ServiceTier, spec: &ClipSpec, phase: AnimPhase, phase_t: f32, loop_elapsed: f32) -> (Vec3, f32) {
        let low_z = if self.profile == AnimProfile::LowVeh {
            LOW_VEH_ANCHOR_Z_OFFSET
        } else {
            0.0
        };
        let sample = |phase: AnimPhase, phase_t: f32| {
            sample_source_root_pose_calibrated(
                tier,
                phase,
                phase_t,
                loop_elapsed,
                spec.loop_rate,
                self.seat_span_scale,
                self.seat_base_offset,
                if tier == ServiceTier::Quick {
                    self.driver_pelvis_in_pseat.map(|p| lap_height_for_quick(p, self.driver_lap_rise_z))
                } else {
                    self.driver_pelvis_in_pseat.map(|p| {
                        let q = lap_pelvis_for_recline(p, self.driver_shoulder_ahead_y);
                        Vec3::new(q.x, q.y - self.lap_trim_y, q.z)
                    })
                },
                self.seat_max_lift_z,
                spec.seat_offset,
                low_z,
            )
        };
        let (off, yaw) = sample(phase, phase_t);
        let w = seat_end_weight(tier, phase, phase_t);
        if w <= 0.0 {
            return (off, yaw);
        }
        let end = sample(phase, if phase == AnimPhase::Exit { 1.0 } else { 0.0 }).0;
        (onto_scene_seat(off, end, self.scene_anchor(SCENE_WAIT_KEY, 0.0), w), yaw)
    }

    /// Per frame while `scene_active` outside an act: streams, attaches (intro), steps the stages
    /// and moves the cabin anchor. `true` once the outro is over: the caller ends the scene
    /// (`stop_sequence` re-seats her).
    pub fn tick_scene(&mut self, rt: &NativeRuntime, player_ped: Entity, npc_ped: Entity, dt: f32) -> bool {
        if self.scene_stage == SceneStage::None {
            return false;
        }
        // Car or passenger gone: over, never an attachment to a dead handle nor an exit that waits for it.
        if !rt.does_entity_exist(npc_ped) || !rt.does_entity_exist(self.active_veh) {
            return true;
        }
        let dt = dt.clamp(0.0, 0.25);
        let manifest = Arc::clone(&self.manifest);
        let scene = &manifest.scene;
        if !self.dict_loaded
            && self
                .requested_dicts
                .iter()
                .all(|&h| rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[h as u64]))
        {
            self.dict_loaded = true;
        }
        if self.allow_player_anim
            && !self.player_dict_loaded
            && self
                .player_requested_dicts
                .iter()
                .all(|&h| rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[h as u64]))
        {
            self.player_dict_loaded = true;
        }
        if self.scene_stage == SceneStage::Outro && !self.scene_attached {
            // Back on her seat in the hold clip: it blends out to the native pose, then she may get out.
            let before = self.hold_t;
            self.hold_t += dt;
            if before < HOLD_SETTLE_SECS && self.hold_t >= HOLD_SETTLE_SECS {
                rt.call_void(native_id::STOP_ANIM_PLAYBACK, &[npc_ped.a, npc_ped.b, 0, 0]);
            }
            return self.hold_t >= HOLD_SETTLE_SECS + CLIP_BLEND_SECS;
        }
        if !self.scene_attached {
            let ready = self.dict_loaded && (!self.allow_player_anim || self.player_dict_loaded);
            if !ready || !rt.does_entity_exist(self.active_veh) {
                return false;
            }
            if self.hold_t < 0.0 {
                self.measure_native_seat(rt, npc_ped);
                if scene.hold.is_set() {
                    self.play_hold(rt, npc_ped, CLIP_BLEND_SECS);
                    return false;
                }
            } else {
                self.hold_t += dt;
                if self.hold_t < CLIP_BLEND_SECS + HOLD_SETTLE_SECS {
                    return false;
                }
                let (phase, at) = seat_hold_phase(self.seat_pelvis);
                let got = self.bone_from_seat(rt, npc_ped, "SKEL_Pelvis").unwrap_or_default();
                log_line(format_args!(
                    "anim_bridge: seat hold phase={phase:.3} pelvis=({:.3},{:.3},{:.3}) expected=({:.3},{:.3},{:.3})",
                    got.x, got.y, got.z, at.x, at.y, at.z
                ));
            }
            self.scene_tilt_deg = self.seat_tilt_deg;
            // Her native pose has its root on the seat bone: the clip's own offset comes in with its blend.
            self.attach_cabin_scene(rt, npc_ped, Vec3::default(), 0.0, true);
            self.smoothed_anchor = Some(self.scene_anchor(SCENE_SEAT_KEY, self.seat_tilt_deg));
            self.scene_t = 0.0;
            self.anchor_blend = 0.0;
            if self.hold_t >= 0.0 {
                self.play_hold(rt, npc_ped, 0.0);
            } else {
                self.play_scene_pair(rt, player_ped, npc_ped, &scene.intro, &scene.player_intro, false, 0.0);
            }
            return false;
        }
        if self.scene_stage == SceneStage::Intro && self.hold_t >= 0.0 {
            self.hold_t += dt;
            if self.hold_t >= HOLD_SETTLE_SECS {
                self.play_scene_pair(rt, player_ped, npc_ped, &scene.intro, &scene.player_intro, false, 0.0);
                self.hold_t = -1.0;
            }
            return false;
        }
        let tracked_seat_h = if self.anchor_blend >= 1.0 && (self.scene_stage != SceneStage::Intro || self.scene_t > CLIP_BLEND_SECS + 0.1) {
            self.track_scene_root(rt, npc_ped, dt)
        } else {
            None
        };
        self.scene_t += dt * self.scene_speed;
        let intro_secs = scene.intro.secs_or(3.30);
        let outro_secs = if self.outro_alt { &scene.outro_alt } else { &scene.outro }.secs_or(2.93);
        // A finished one-shot falls back to the default pose about 0.4 s before its end.
        let outro_end = outro_secs - CLIP_HANDOFF_SECS * self.scene_speed;
        match self.scene_stage {
            SceneStage::Intro if self.scene_t >= intro_secs - CLIP_HANDOFF_SECS => {
                self.play_scene_pair(rt, player_ped, npc_ped, &scene.wait, &scene.player_wait, true, 0.0);
                self.scene_stage = SceneStage::Wait;
                self.scene_t = 0.0;
            }
            SceneStage::Outro if self.scene_t >= outro_end => {
                // Out of the hold clip's pose only: without it, `stop_sequence` re-seats her.
                if self.hold_t < 0.0 || !self.reseat(rt, player_ped, npc_ped) {
                    return true;
                }
                self.play_hold(rt, npc_ped, 0.0);
                return false;
            }
            SceneStage::Outro if scene.hold.is_set() && self.hold_t < 0.0 && self.scene_t >= outro_end - CLIP_BLEND_SECS * self.scene_speed => {
                self.play_hold(rt, npc_ped, CLIP_BLEND_SECS);
            }
            _ => {}
        }
        let kf = match self.scene_stage {
            SceneStage::Intro => eval_keyframes(&INTRO_ROOT, self.scene_t / intro_secs),
            SceneStage::Outro if self.outro_alt => eval_keyframes(&OUTRO_ALT_ROOT, self.scene_t / outro_secs),
            SceneStage::Outro => eval_keyframes(&OUTRO_ROOT, self.scene_t / outro_secs),
            _ => INTRO_ROOT[INTRO_ROOT.len() - 1],
        };
        // Seated start: the native lean.
        let w = match self.scene_stage {
            SceneStage::Intro => 1.0 - smoothstep(self.scene_t / intro_secs / INTRO_GLIDE_END),
            _ => 0.0,
        };
        self.scene_tilt_deg = self.seat_tilt_deg * w;
        let target = self.scene_anchor(kf, self.scene_tilt_deg);
        rt.set_entity_no_collision_entity(npc_ped, self.active_veh, true);
        if player_ped.is_valid() {
            rt.set_entity_no_collision_entity(npc_ped, player_ped, true);
        }
        let off = smooth_anchor_step(self.smoothed_anchor, target, dt);
        self.smoothed_anchor = Some(off);
        // Both ends meet the native seat, whose root is the seat bone: the clip's own offset comes in with
        // its blend, and is gone when `stop_sequence` re-seats her.
        let blend = match self.scene_stage {
            SceneStage::Intro => (self.scene_t / CLIP_BLEND_SECS).min(1.0),
            SceneStage::Outro => ((outro_end - self.scene_t) / (CLIP_BLEND_SECS * self.scene_speed)).clamp(0.0, 1.0),
            _ => 1.0,
        };
        self.anchor_blend = blend;
        // The re-seat lifts the sunken seat at once: she gets up to its native height beforehand.
        let rise = if self.scene_stage == SceneStage::Outro {
            let cur_h = tracked_seat_h.unwrap_or_else(|| self.seat_bone_height(rt));
            (self.seat_height - cur_h).clamp(0.0, 0.10) * (1.0 - blend)
        } else {
            0.0
        };
        rt.attach_entity_to_entity(
            npc_ped,
            self.active_veh,
            self.seat_bone_idx,
            Vec3::new(off.x * blend, off.y * blend, off.z * blend + rise),
            Vec3::new(self.scene_tilt_deg.to_radians() * blend, 0.0, 0.0),
            false,
            true,
            true,
            2,
        );
        false
    }

    /// Detaches her from the cabin scene, back on her seat; `false` when she was not attached, or could not be.
    fn reseat(&mut self, rt: &NativeRuntime, player_ped: Entity, target_npc: Entity) -> bool {
        let mut reseated = false;
        if self.scene_attached {
            if target_npc.is_valid() && rt.does_entity_exist(target_npc) {
                rt.detach_entity(target_npc, false, true);
                let veh = self.active_veh;
                if veh.is_valid() && rt.does_entity_exist(veh) && !rt.is_entity_dead(target_npc) {
                    // Her own seat flag may survive the attachment: "free" also when she holds it.
                    let sitting = rt.get_ped_in_vehicle_seat(veh, 0);
                    let seat0_free = rt.is_vehicle_seat_free(veh, 0)
                        || sitting == target_npc
                        || (self.seat_kept && !sitting.is_valid());
                    if reseat_after_detach(seat0_free, rt.is_vehicle_driveable(veh)) {
                        // Re-seat only; the exit task is issued by the machine on a later frame.
                        rt.set_ped_into_vehicle(target_npc, veh, 0);
                        reseated = true;
                        rt.set_entity_collision(target_npc, true, true);
                        if self.debug_telemetry {
                            log_line(format_args!("anim_bridge: passenger re-seated (cabin scene detached)"));
                        }
                    } else {
                        // Seat 0 taken (surprise passenger, carjacker) or dead car: put her down
                        // beside the passenger door, collision back on, and she runs from the threat.
                        let side = rt.get_offset_from_entity_in_world_coords(veh, SEAT_CONFLICT_DROP_OFFSET);
                        let spot = rt
                            .get_safe_coord_for_ped(side, false)
                            .filter(|p| p.dist_2d(side) <= 3.0)
                            .unwrap_or(side);
                        rt.clear_ped_tasks_immediately(target_npc);
                        rt.set_entity_coords_no_offset(target_npc, spot);
                        rt.set_entity_collision(target_npc, true, true);
                        let intruder = rt.get_ped_in_vehicle_seat(veh, 0);
                        let threat = if intruder.is_valid() && intruder != target_npc {
                            intruder
                        } else {
                            player_ped
                        };
                        rt.task_flee_ped(target_npc, threat, true);
                        log_line(format_args!(
                            "anim_bridge: seat 0 unavailable (intruder={}) -> passenger put down beside the car and fleeing",
                            intruder.is_valid() && intruder != target_npc
                        ));
                    }
                } else {
                    rt.set_entity_collision(target_npc, true, true);
                }
            }
            self.scene_attached = false;
        }
        reseated
    }

    /// Cleanly terminates playback, detaches cabin anchor, restores collision/seat, and releases dicts.
    pub fn stop_sequence(&mut self, rt: &NativeRuntime, player_ped: Entity, npc_ped: Entity) {
        // Idempotent: a second call (e.g. `teardown_engaged` after `CancelCalmly`) must not
        // send `STOP_ANIM_PLAYBACK` / re-seat again.
        if !self.holds_state() {
            return;
        }
        let target_npc = if npc_ped.is_valid() {
            npc_ped
        } else {
            self.active_npc_ped
        };
        if self.seat_offset_applied && target_npc.is_valid() {
            rt.call_void(
                native_id::SET_SCRIPTED_ANIM_SEAT_OFFSET,
                &[target_npc.a, target_npc.b, 0.0f32.to_bits() as u64],
            );
            self.seat_offset_applied = false;
        }
        if target_npc.is_valid() && rt.does_entity_exist(target_npc) {
            rt.set_ped_can_head_ik(target_npc, true);
        }
        // Re-seat the passenger BEFORE stopping her clip: stopping first left her detached ped in
        // its standing (out-of-vehicle) pose inside the passenger seat until the seat task took over.
        let in_hold = self.hold_t >= 0.0 && !self.scene_attached;
        let reseated = self.reseat(rt, player_ped, target_npc);
        if !self.using_native_fallback {
            if target_npc.is_valid() && rt.does_entity_exist(target_npc) {
                let outro = if self.outro_alt { &self.manifest.scene.outro_alt } else { &self.manifest.scene.outro };
                // Cut before its end, it stops like any other clip.
                let ends = self.scene_t >= outro.secs_or(2.93) - CLIP_HANDOFF_SECS * self.scene_speed;
                if reseated && self.scene_stage == SceneStage::Outro && ends {
                    // The re-seat drops her clip in one frame: the same one again from the same point, at
                    // once. It is about to end, and its own blend-out brings the native seat pose.
                    let scene = &self.manifest.scene;
                    let clip = if self.outro_alt { &scene.outro_alt } else { &scene.outro };
                    let from = (self.scene_t / clip.secs_or(2.93)).clamp(0.0, 1.0);
                    self.play_scene_clip(rt, target_npc, clip, false, false, from, 0.0);
                } else if in_hold {
                    rt.call_void(native_id::STOP_ANIM_PLAYBACK, &[target_npc.a, target_npc.b, 0, 0]);
                } else {
                    rt.call_void(native_id::STOP_ANIM_PLAYBACK, &[target_npc.a, target_npc.b, 0, 1]);
                    if reseated {
                        // Native seat pose now: the clip's pose showed on the seat origin for one frame.
                        rt.force_ped_ai_and_animation_update(target_npc);
                    }
                }
            }
            let target_player = if self.active_player_ped.is_valid() {
                self.active_player_ped
            } else {
                player_ped
            };
            if self.allow_player_anim
                && target_player.is_valid()
                && rt.does_entity_exist(target_player)
            {
                rt.call_void(
                    native_id::STOP_ANIM_PLAYBACK,
                    &[target_player.a, target_player.b, 0, 1],
                );
            }
        }
        for dict_hash in std::mem::take(&mut self.requested_dicts) {
            rt.call_void(native_id::REMOVE_ANIM_DICT, &[dict_hash as u64]);
        }
        for dict_hash in std::mem::take(&mut self.player_requested_dicts) {
            rt.call_void(native_id::REMOVE_ANIM_DICT, &[dict_hash as u64]);
        }
        self.dict_loaded = false;
        self.player_dict_loaded = false;
        self.allow_player_anim = false;
        self.active_player_ped = Entity::NONE;
        self.active_npc_ped = Entity::NONE;
        self.active_veh = Entity::NONE;
        self.seat_bone_idx = -1;
        self.driver_seat_bone_idx = -1;
        self.wheel_bone_idx = -1;
        self.npc_back_bone_idx = -1;
        self.npc_pelvis_bone_idx = -1;
        self.player_r_hand_bone_idx = -1;
        self.player_l_upper_arm_bone_idx = -1;
        self.player_r_upper_arm_bone_idx = -1;
        self.seat_span_scale = 1.0;
        self.seat_base_offset = Vec3::new(0.0, -0.14, 0.0);
        self.driver_pelvis_in_pseat = None;
        self.driver_shoulder_ahead_y = DRIVER_UPRIGHT_SHOULDER_Y;
        self.driver_lap_rise_z = DRIVER_LAP_RISE_REF_Z;
        self.seat_max_lift_z = 0.19;
        self.smoothed_anchor = None;
        self.dispatched_phase = AnimPhase::Idle;
        self.player_dispatched_phase = AnimPhase::Idle;
        self.last_npc_clip = None;
        self.last_player_clip = None;
        self.verify_timer = 0.0;
        self.telemetry_timer = 0.0;
        self.telemetry_last_phase = AnimPhase::Idle;
        self.fallback_mode_used = false;
        self.stream_wait_secs = 0.0;
        self.phase = AnimPhase::Idle;
        self.using_native_fallback = true;
        self.hold_t = -1.0;
        self.seat_kept = false;
        self.scene_stage = SceneStage::None;
        self.outro_alt = false;
        self.scene_t = 0.0;
        self.scene_speed = 1.0;
        if let Some(m) = self.pending_manifest.take() {
            self.manifest = m;
        }
    }
}

