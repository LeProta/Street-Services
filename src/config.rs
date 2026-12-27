// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Hot-reloadable INI configuration (`play\mods\street_services.ini`).
//!
//! Zero external crate dependencies: clean hand-written INI parser supporting
//! `[section]` headers, `#` / `;` comments, key/VK parsing, custom `[zone.<id>]`
//! definitions, and non-blocking `mtime` hot-reload every 2 seconds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::log_line;
use crate::zones::{RestrictedZone, ZoneDef, ZoneTier};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoliceMode {
    Off,
    Realistic,
}

/// Source of the spoken lines of Jason & Lucia (strictly game recordings only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerVoiceSource {
    /// Native game `PLAY_PED_AMBIENT_SPEECH_NATIVE` on `player_ped`. In game it refuses most contexts
    /// and the accepted ones are not heard (`IS_AMBIENT_SPEECH_PLAYING` stays false).
    Native,
    /// Default: spoken game lines extracted to PCM16 WAV (`player_jason` / `player_lucia`),
    /// played via the `voice_pack.rs` worker.
    Pack,
    /// Disabled: the protagonist never speaks.
    Off,
}

/// Unit expected by the scripted camera rotation natives (`CREATE_CAMERA_WITH_PARAMS`,
/// `SET_CAM_ROT`). `Auto` probes the live build once (`SET_CAM_ROT` + `GET_CAM_ROT` readback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CamRotUnitsCfg {
    Auto,
    Degrees,
    Radians,
}

/// X / square and Y / triangle, live in a car. The game stacks prompts by its own list of actions
/// (`data/control/common.rpf`), not by priority: from the bottom, cancel (6th), this Y (24th), this X (55th),
/// then the actions it does not list, such as `INPUT_GAME_MENU_ACCEPT`. Hence Quick, Standard, Deluxe, Decline.
const MENU_STANDARD_ACTION: u32 = 0x26A1_8F47;
const MENU_DELUXE_ACTION: u32 = 0xF2BB_78BB;

#[derive(Debug, Clone)]
pub struct Config {
    pub enabled: bool,
    pub debug_log: bool,
    /// `"auto"` follows the game's `GET_CURRENT_LANGUAGE()` live, or force one of `GameLang::GAME_CODES`
    /// for native bottom-right prompt labels.
    pub subtitle_language: String,
    /// Female avatar (Lucia) policy. `true` (default): street encounters pause while playing Lucia.
    /// `false`: encounters run for Lucia, but the original `_male` driver clips are never played on her
    /// (only the passenger clips play; the driver keeps the native seated pose).
    pub jason_only: bool,

    // Schedule & weather
    pub active_start_hour: u8,
    pub active_end_hour: u8,
    pub allow_daytime_spawns: bool,
    pub rain_spawn_scale: f32,
    pub storm_blocks_spawn: bool,

    // Pricing
    pub price_multiplier: f32,

    // Spawning & interaction
    pub spawn_interval_secs: f32,
    pub spawn_chance_scale: f32,
    pub spawn_distance_min: f32,
    pub spawn_distance_max: f32,
    pub despawn_distance: f32,
    pub hail_distance: f32,
    pub seclusion_min_road_dist: f32,
    pub seclusion_max_witnesses: usize,

    // Controls (Win32 VK codes + optional RAGE native PAD controls)
    pub hail_key_vk: u8,
    pub horn_key_vk: u8,
    pub cancel_key_vk: u8,
    pub use_gamepad_controls: bool,
    /// Configurable RAGE control action hashes (verified in `data.rpf/data/control/common.rpf`).
    pub pad_horn_hash: u32,
    pub pad_accept_hash: u32,
    /// The two `option` actions are not live in a car (their prompts are never drawn there): still read
    /// from installed files, no longer used.
    #[allow(dead_code)]
    pub pad_option_hash: u32,
    #[allow(dead_code)]
    pub pad_extra_option_hash: u32,
    pub pad_cancel_hash: u32,
    /// Second and third service of the menu.
    pub menu_standard_hash: u32,
    pub menu_deluxe_hash: u32,
    /// Control actions blocked during the menu / service (`DISABLE_CONTROL_ACTION`, verified-high).
    pub disabled_controls: Vec<u32>,
    /// Minimum delay between two accepted honks / hail presses.
    pub horn_debounce_secs: f32,

    // Session (chained services, post-service chat, anti-stall timers)
    pub max_services_per_session: u8,
    /// Multiplies the turns of the central clip (0.5-3.0, rounded to a whole turn, at least one); the
    /// enter and exit clips keep their length. Read when a service starts.
    pub service_duration_scale: f32,
    pub post_chat_probability: f32,
    pub post_chat_reply_timeout: f32,
    pub find_spot_timeout_secs: f32,
    pub menu_idle_timeout_secs: f32,

    // Post-exit loot (cash she carries after leaving)
    pub loot_base_cash_min: i64,
    pub loot_base_cash_max: i64,

    // Vehicle validation
    pub max_tilt_angle_deg: f32,
    pub allow_rear_passengers: bool,
    pub refusal_cooldown_secs: f32,

    // Seclusion extras
    pub traffic_scan_radius: f32,
    pub max_nearby_moving_vehicles: usize,
    /// Extra 64-bit model keys of police peds on foot, on top of `world_watch::POLICE_PED_KEYS`
    /// (spot scan and spawn filter).
    pub police_ped_models: Vec<u64>,
    /// `IS_SHOCKING_EVENT_IN_SPHERE` event types she remarks on (empty = detector off).
    /// Default: [`DEFAULT_SHOCKING_EVENT_TYPES`].
    pub shocking_event_types: Vec<i32>,
    pub shocking_event_radius: f32,
    /// Dangerous animal (alligator, panther, tiger, bear, boar) attacking this close (m).
    pub hostile_animal_radius: f32,
    pub restricted_zones: Vec<RestrictedZone>,
    pub prefer_offscreen_spawn: bool,
    /// On trial, off unless the ini says so: the leaning poses other than the phone against a wall.
    pub lean_poses: bool,

    // Cabin ambience
    pub suspension_enabled: bool,
    pub suspension_strength: f32,
    pub pad_rumble: bool,
    pub lights_off_in_service: bool,

    // Unit of the scripted camera rotation natives (`[advanced] camera_rot_units`)
    pub fp_rot_units: CamRotUnitsCfg,

    // Police realism
    pub police_mode: PoliceMode,
    pub police_alert_radius: f32,
    pub police_tension_rate: f32,
    /// Witnesses and police only count when they really see the car.
    pub los_checks: bool,
    /// A witness who watches a service for `witness_report_secs` calls the police (`police_mode` on).
    pub witness_reports: bool,
    pub witness_report_secs: f32,

    // Street life
    pub client_memory: bool,
    pub ambush_chance: f32,
    /// Share of the ambushes in which she is the mugger's accomplice.
    pub accomplice_chance: f32,
    pub pickpocket_chance: f32,
    pub cabin_light_in_menu: bool,
    pub unlock_doors_for_boarding: bool,
    pub window_shot: bool,

    // Animation bridge
    pub anim_manifest_path: String,
    pub experimental_scripted_anim: bool,
    /// Vehicles whose model roof height (`GET_MODEL_DIMENSIONS` max z) is at or below this use
    /// the optional `[tierN.low_veh]` manifest profile.
    pub low_vehicle_max_roof: f32,

    // External GTA-style voice pack (`play\mods\<voice_pack_dir>\<bank>\<context>_NN.wav`)
    pub external_voice_pack: bool,
    /// Her lips follow her lines, and the player's theirs (`lips.bin` in the voice folder).
    pub lip_sync: bool,
    pub voice_pack_dir: String,
    pub voice_volume: f32,
    /// Low-pass the external pack when the camera is outside the car (muffled cabin voice).
    pub muffle_when_exterior: bool,
    /// Walls, echo and distance change her voice as they do for the passers-by of the game.
    pub acoustics: bool,
    /// Play NPC moans during `InService` (from `s_f_y_hooker_*` banks).
    pub npc_moans_enabled: bool,
    /// Source of the spoken lines of Jason & Lucia (`native` | `pack` | `off`).
    pub player_voice_source: PlayerVoiceSource,
    /// Track B folder for extracted game Jason lines (relative to `[voices] dir` or absolute).
    pub player_jason_dir: String,
    /// Track B folder for extracted game Lucia lines (relative to `[voices] dir` or absolute).
    pub player_lucia_dir: String,
    /// Optional whitelist of allowed protagonist context names or file stems (empty = allow all curated).
    pub player_voice_whitelist: Vec<String>,
    /// Optional blacklist of excluded protagonist context names or file stems (no recompile needed).
    pub player_voice_blacklist: Vec<String>,

    // Custom user zones parsed from `[zone.<name>]` sections
    pub custom_zones: Vec<ZoneDef>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            debug_log: false,
            subtitle_language: "auto".to_string(),
            jason_only: true,

            active_start_hour: 21,
            active_end_hour: 5,
            allow_daytime_spawns: false,
            rain_spawn_scale: 0.35,
            storm_blocks_spawn: true,

            price_multiplier: 1.0,

            spawn_interval_secs: 18.0,
            spawn_chance_scale: 1.0,
            spawn_distance_min: 22.0,
            spawn_distance_max: 48.0,
            despawn_distance: 115.0,
            hail_distance: 10.5,
            seclusion_min_road_dist: 14.0,
            seclusion_max_witnesses: 1,

            hail_key_vk: b'E',
            horn_key_vk: b'N',
            cancel_key_vk: 0x08, // VK_BACK (Backspace)
            use_gamepad_controls: true,
            pad_horn_hash: crate::bootstrap::joaat("INPUT_VEH_HORN"),
            pad_accept_hash: crate::bootstrap::joaat("INPUT_GAME_MENU_ACCEPT"),
            pad_option_hash: crate::bootstrap::joaat("INPUT_VEH_HORN"),
            pad_extra_option_hash: crate::bootstrap::joaat("INPUT_GAME_MENU_EXTRA_OPTION"),
            pad_cancel_hash: crate::bootstrap::joaat("INPUT_GAME_MENU_CANCEL"),
            menu_standard_hash: MENU_STANDARD_ACTION,
            menu_deluxe_hash: MENU_DELUXE_ACTION,
            disabled_controls: vec![crate::bootstrap::joaat("INPUT_PHONE")],
            horn_debounce_secs: 0.6,

            max_services_per_session: 3,
            service_duration_scale: 1.0,
            post_chat_probability: 0.6,
            post_chat_reply_timeout: 8.0,
            find_spot_timeout_secs: 120.0,
            menu_idle_timeout_secs: 45.0,

            loot_base_cash_min: 10,
            loot_base_cash_max: 40,

            max_tilt_angle_deg: 35.0,
            allow_rear_passengers: false,
            refusal_cooldown_secs: 20.0,

            traffic_scan_radius: 30.0,
            max_nearby_moving_vehicles: 2,
            police_ped_models: Vec::new(),
            shocking_event_types: DEFAULT_SHOCKING_EVENT_TYPES.to_vec(),
            shocking_event_radius: 25.0,
            hostile_animal_radius: 15.0,
            restricted_zones: Vec::new(),
            prefer_offscreen_spawn: true,
            lean_poses: false,

            suspension_enabled: true,
            suspension_strength: 1.0,
            pad_rumble: true,
            lights_off_in_service: false,

            fp_rot_units: CamRotUnitsCfg::Auto,

            police_mode: PoliceMode::Realistic,
            police_alert_radius: 45.0,
            police_tension_rate: 1.0,
            los_checks: true,
            witness_reports: true,
            witness_report_secs: 25.0,

            client_memory: true,
            ambush_chance: 0.06,
            accomplice_chance: 0.25,
            pickpocket_chance: 0.06,
            cabin_light_in_menu: true,
            unlock_doors_for_boarding: true,
            window_shot: true,

            anim_manifest_path: "street_services_anims.ini".to_string(),
            experimental_scripted_anim: true,
            low_vehicle_max_roof: 0.95,

            external_voice_pack: true,
            lip_sync: true,
            voice_pack_dir: VOICES_DIR.to_string(),
            voice_volume: 1.0,
            muffle_when_exterior: true,
            acoustics: true,
            npc_moans_enabled: true,
            player_voice_source: PlayerVoiceSource::Pack,
            player_jason_dir: "player_jason".to_string(),
            player_lucia_dir: "player_lucia".to_string(),
            player_voice_whitelist: Vec::new(),
            player_voice_blacklist: Vec::new(),

            custom_zones: Vec::new(),
        }
    }
}

impl Config {
    /// Returns `disabled_controls` filtered so no active native prompt control action is ever blocked.
    pub fn effective_disabled_controls(&self, active_prompt_actions: &[u32]) -> Vec<u32> {
        self.disabled_controls
            .iter()
            .copied()
            .filter(|h| *h != 0 && !active_prompt_actions.contains(h))
            .collect()
    }
}

#[derive(Default)]
struct CustomZoneDraft {
    name: String,
    tier: Option<ZoneTier>,
    x: Option<f32>,
    y: Option<f32>,
    radius: Option<f32>,
    spawn_weight: Option<f32>,
    require_vip_vehicle: Option<bool>,
}

impl CustomZoneDraft {
    fn into_zone(self) -> Option<ZoneDef> {
        let tier = self.tier?;
        let x = self.x?;
        let y = self.y?;
        let radius = self.radius.unwrap_or(280.0).clamp(40.0, 2000.0);
        if !x.is_finite() || !y.is_finite() || !radius.is_finite() {
            return None;
        }
        let default_weight = match tier {
            ZoneTier::LowTier => 1.0,
            ZoneTier::NightlifeMid => 0.9,
            ZoneTier::UpscaleVip => 0.45,
        };
        let default_vip = matches!(tier, ZoneTier::UpscaleVip);
        Some(ZoneDef {
            name: self.name,
            tier,
            center_x: x,
            center_y: y,
            radius,
            spawn_weight: self.spawn_weight.filter(|w| w.is_finite()).unwrap_or(default_weight).clamp(0.05, 3.0),
            require_vip_vehicle: self.require_vip_vehicle.unwrap_or(default_vip),
        })
    }
}

#[derive(Default)]
struct RestrictedDraft {
    name: String,
    x: Option<f32>,
    y: Option<f32>,
    radius: Option<f32>,
}

impl RestrictedDraft {
    fn into_zone(self) -> Option<RestrictedZone> {
        let (x, y) = (self.x?, self.y?);
        let radius = self.radius.unwrap_or(60.0).clamp(5.0, 2000.0);
        (x.is_finite() && y.is_finite() && radius.is_finite()).then_some(RestrictedZone {
            name: self.name,
            center_x: x,
            center_y: y,
            radius,
        })
    }
}

/// Parses a finite float clamped to `lo..=hi`.
fn parse_f32_clamped(val: &str, lo: f32, hi: f32) -> Option<f32> {
    val.parse::<f32>().ok().filter(|f| f.is_finite()).map(|f| f.clamp(lo, hi))
}

/// Comma / space separated list of control action names or hashes.
fn parse_hash_list(val: &str) -> Vec<u32> {
    val.split([',', ' '])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter_map(parse_u32_hash)
        .filter(|&h| h != 0)
        .collect()
}

/// Comma / space separated list of 64-bit model keys (`0x...` hex or decimal).
fn parse_u64_list(val: &str) -> Vec<u64> {
    val.split([',', ' '])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter_map(|t| match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(&hex.replace('_', ""), 16).ok(),
            None => t.parse::<u64>().ok(),
        })
        .filter(|&k| k != 0)
        .collect()
}

/// Comma / space separated list of lowercase filter tokens (context names or file stems).
fn parse_token_list(val: &str) -> Vec<String> {
    val.split([',', ' '])
        .map(|t| t.trim().trim_end_matches(".wav").to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

/// `IS_SHOCKING_EVENT_IN_SPHERE` types the scripts OR together to make a ped react
/// (`8ac45a3a9199631c` +328a: 126 200 218 163 455 within 25 m; `b10952a31e415515` +d261:
/// 235 217 499 528 138 within 20 m). Their individual meaning is not named anywhere in the game.
pub const DEFAULT_SHOCKING_EVENT_TYPES: &[i32] = &[126, 138, 163, 200, 217, 218, 235, 455, 499, 528];

pub fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "oui" => Some(true),
        "0" | "false" | "no" | "off" | "non" => Some(false),
        _ => None,
    }
}

pub fn parse_vk_key(val: &str) -> Option<u8> {
    let s = val.trim();
    if s.is_empty() {
        return None;
    }
    let low = s.to_ascii_lowercase();
    if low == "none" || low == "off" || low == "0" {
        return Some(0);
    }
    if let Some(hex) = low.strip_prefix("0x") {
        return u8::from_str_radix(hex, 16).ok();
    }
    if s.len() == 1 {
        let ch = s.as_bytes()[0].to_ascii_uppercase();
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            return Some(ch);
        }
    }
    match low.as_str() {
        "backspace" | "back" => Some(0x08),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "space" => Some(0x20),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "insert" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        _ => None,
    }
}

fn parse_u32_hash(val: &str) -> Option<u32> {
    let s = val.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if s.chars().all(|c| c.is_ascii_digit()) {
        s.parse::<u32>().ok()
    } else if !s.is_empty() {
        Some(crate::bootstrap::joaat(s))
    } else {
        None
    }
}

fn parse_zone_tier(val: &str) -> Option<ZoneTier> {
    match val.trim().to_ascii_lowercase().as_str() {
        "low" | "low_tier" | "street" | "motel" | "industrial" => Some(ZoneTier::LowTier),
        "mid" | "nightlife" | "nightlife_mid" | "downtown" | "club" => Some(ZoneTier::NightlifeMid),
        "high" | "vip" | "upscale" | "upscale_vip" | "luxury" => Some(ZoneTier::UpscaleVip),
        _ => None,
    }
}

/// Parses INI content into a validated [`Config`] with safe clamping on every numeric field.
pub fn parse_ini(input: &str) -> Config {
    let mut cfg = Config::default();
    let mut section = String::new();
    let mut draft: Option<CustomZoneDraft> = None;
    let mut restricted: Option<RestrictedDraft> = None;

    let flush_draft = |draft: &mut Option<CustomZoneDraft>, out: &mut Vec<ZoneDef>| {
        if let Some(d) = draft.take()
            && let Some(z) = d.into_zone()
        {
            out.push(z);
        }
    };
    let flush_restricted = |draft: &mut Option<RestrictedDraft>, out: &mut Vec<RestrictedZone>| {
        if let Some(d) = draft.take()
            && let Some(z) = d.into_zone()
        {
            out.push(z);
        }
    };

    for raw_line in input.lines() {
        // Strip UTF-8 BOM if present on first line and strip inline comments.
        let line = raw_line.trim_start_matches('\u{FEFF}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        // `dir = "D:\voices #2"`: between quotes, both signs belong to the value.
        let quoted = line
            .split_once('=')
            .and_then(|(k, v)| Some((k, v.trim_start().strip_prefix('"')?.split_once('"')?.0)));
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            flush_draft(&mut draft, &mut cfg.custom_zones);
            flush_restricted(&mut restricted, &mut cfg.restricted_zones);
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if let Some(zone_name) = section.strip_prefix("zone.")
                && !zone_name.trim().is_empty()
            {
                draft = Some(CustomZoneDraft {
                    name: zone_name.trim().to_string(),
                    ..Default::default()
                });
            } else if let Some(name) = section.strip_prefix("restricted.")
                && !name.trim().is_empty()
            {
                restricted = Some(RestrictedDraft {
                    name: name.trim().to_string(),
                    ..Default::default()
                });
            }
            continue;
        }

        let Some((k, v)) = quoted.or_else(|| line.split_once('=')) else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();

        if let Some(ref mut d) = draft {
            match key.as_str() {
                "name" if !val.is_empty() => d.name = val.to_string(),
                "tier" => d.tier = parse_zone_tier(val),
                "x" => d.x = val.parse::<f32>().ok(),
                "y" => d.y = val.parse::<f32>().ok(),
                "radius" => d.radius = val.parse::<f32>().ok(),
                "spawn_weight" => d.spawn_weight = val.parse::<f32>().ok(),
                "require_vip_vehicle" => d.require_vip_vehicle = parse_bool(val),
                _ => {}
            }
            continue;
        }
        if let Some(ref mut d) = restricted {
            match key.as_str() {
                "name" if !val.is_empty() => d.name = val.to_string(),
                "x" => d.x = val.parse::<f32>().ok(),
                "y" => d.y = val.parse::<f32>().ok(),
                "radius" => d.radius = val.parse::<f32>().ok(),
                _ => {}
            }
            continue;
        }

        match (section.as_str(), key.as_str()) {
            ("general" | "", "enabled") => {
                if let Some(b) = parse_bool(val) {
                    cfg.enabled = b;
                }
            }
            ("general" | "", "debug_log") => {
                if let Some(b) = parse_bool(val) {
                    cfg.debug_log = b;
                }
            }
            ("general" | "", "jason_only") => {
                if let Some(b) = parse_bool(val) {
                    cfg.jason_only = b;
                }
            }
            ("general" | "", "language") => {
                if !val.is_empty() {
                    cfg.subtitle_language = val.to_string();
                }
            }
            ("schedule", "start_hour") => {
                if let Ok(h) = val.parse::<u8>() {
                    cfg.active_start_hour = h % 24;
                }
            }
            ("schedule", "end_hour") => {
                if let Ok(h) = val.parse::<u8>() {
                    cfg.active_end_hour = h % 24;
                }
            }
            ("schedule", "allow_daytime_spawns") => {
                if let Some(b) = parse_bool(val) {
                    cfg.allow_daytime_spawns = b;
                }
            }
            ("schedule", "rain_spawn_scale") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.rain_spawn_scale = f.clamp(0.0, 1.0);
                }
            }
            ("schedule", "storm_blocks_spawn") => {
                if let Some(b) = parse_bool(val) {
                    cfg.storm_blocks_spawn = b;
                }
            }
            ("economy", "price_multiplier") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.price_multiplier = f.clamp(0.1, 10.0);
                }
            }
            ("spawning", "interval_secs") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.spawn_interval_secs = f.clamp(4.0, 180.0);
                }
            }
            ("spawning", "frequency_scale") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.spawn_chance_scale = f.clamp(0.0, 3.0);
                }
            }
            ("spawning", "distance_min") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.spawn_distance_min = f.clamp(12.0, 60.0);
                }
            }
            ("spawning", "distance_max") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.spawn_distance_max = f.clamp(24.0, 100.0);
                }
            }
            ("spawning", "despawn_distance") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.despawn_distance = f.clamp(60.0, 260.0);
                }
            }
            ("encounter", "hail_distance") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.hail_distance = f.clamp(5.0, 20.0);
                }
            }
            ("seclusion", "seclusion_min_road_dist") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.seclusion_min_road_dist = f.clamp(4.0, 60.0);
                }
            }
            ("seclusion", "seclusion_max_witnesses") => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.seclusion_max_witnesses = n.min(10);
                }
            }
            ("controls", "hail_key") => {
                if let Some(vk) = parse_vk_key(val) {
                    cfg.hail_key_vk = vk;
                }
            }
            ("controls", "horn_key") => {
                if let Some(vk) = parse_vk_key(val) {
                    cfg.horn_key_vk = vk;
                }
            }
            ("controls", "cancel_key") => {
                if let Some(vk) = parse_vk_key(val) {
                    cfg.cancel_key_vk = vk;
                }
            }
            ("controls", "use_gamepad_controls") => {
                if let Some(b) = parse_bool(val) {
                    cfg.use_gamepad_controls = b;
                }
            }
            ("controls", "pad_horn_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.pad_horn_hash = h;
                }
            }
            ("controls", "pad_accept_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.pad_accept_hash = h;
                }
            }
            ("controls", "pad_option_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.pad_option_hash = h;
                }
            }
            ("controls", "pad_extra_option_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.pad_extra_option_hash = h;
                }
            }
            ("controls", "pad_cancel_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.pad_cancel_hash = h;
                }
            }
            ("controls", "menu_standard_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.menu_standard_hash = h;
                }
            }
            ("controls", "menu_deluxe_action") => {
                if let Some(h) = parse_u32_hash(val) {
                    cfg.menu_deluxe_hash = h;
                }
            }
            ("controls", "disabled_controls") => cfg.disabled_controls = parse_hash_list(val),
            ("controls", "horn_debounce_secs") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 5.0) {
                    cfg.horn_debounce_secs = f;
                }
            }
            ("session", "max_services_per_session") => {
                if let Ok(n) = val.parse::<u8>() {
                    cfg.max_services_per_session = n.clamp(1, 5);
                }
            }
            ("session", "service_duration_scale") => {
                if let Some(f) = parse_f32_clamped(val, 0.5, 3.0) {
                    cfg.service_duration_scale = f;
                }
            }
            ("session", "post_chat_probability") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 1.0) {
                    cfg.post_chat_probability = f;
                }
            }
            ("session", "post_chat_reply_timeout") => {
                if let Some(f) = parse_f32_clamped(val, 3.0, 30.0) {
                    cfg.post_chat_reply_timeout = f;
                }
            }
            ("seclusion", "find_spot_timeout_secs") => {
                if let Some(f) = parse_f32_clamped(val, 20.0, 600.0) {
                    cfg.find_spot_timeout_secs = f;
                }
            }
            ("session", "menu_idle_timeout_secs") => {
                if let Some(f) = parse_f32_clamped(val, 10.0, 300.0) {
                    cfg.menu_idle_timeout_secs = f;
                }
            }
            ("economy", "loot_base_cash_min") => {
                if let Ok(n) = val.parse::<i64>() {
                    cfg.loot_base_cash_min = n.clamp(0, 10_000);
                }
            }
            ("economy", "loot_base_cash_max") => {
                if let Ok(n) = val.parse::<i64>() {
                    cfg.loot_base_cash_max = n.clamp(0, 10_000);
                }
            }
            ("encounter", "max_tilt_angle_deg") => {
                if let Some(f) = parse_f32_clamped(val, 10.0, 80.0) {
                    cfg.max_tilt_angle_deg = f;
                }
            }
            ("encounter", "allow_rear_passengers") => {
                if let Some(b) = parse_bool(val) {
                    cfg.allow_rear_passengers = b;
                }
            }
            ("encounter", "refusal_cooldown_secs") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 300.0) {
                    cfg.refusal_cooldown_secs = f;
                }
            }
            ("seclusion", "traffic_scan_radius") => {
                if let Some(f) = parse_f32_clamped(val, 10.0, 80.0) {
                    cfg.traffic_scan_radius = f;
                }
            }
            ("seclusion", "max_nearby_moving_vehicles") => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.max_nearby_moving_vehicles = n.min(20);
                }
            }
            ("spawning", "prefer_offscreen_spawn") => {
                if let Some(b) = parse_bool(val) {
                    cfg.prefer_offscreen_spawn = b;
                }
            }
            ("spawning", "lean_poses") => {
                if let Some(b) = parse_bool(val) {
                    cfg.lean_poses = b;
                }
            }
            ("police", "los_checks") => {
                if let Some(b) = parse_bool(val) {
                    cfg.los_checks = b;
                }
            }
            ("police", "witness_reports") => {
                if let Some(b) = parse_bool(val) {
                    cfg.witness_reports = b;
                }
            }
            ("police", "witness_report_secs") => {
                if let Some(f) = parse_f32_clamped(val, 3.0, 300.0) {
                    cfg.witness_report_secs = f;
                }
            }
            ("economy", "client_memory") => {
                if let Some(b) = parse_bool(val) {
                    cfg.client_memory = b;
                }
            }
            ("risks", "ambush_chance") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 1.0) {
                    cfg.ambush_chance = f;
                }
            }
            ("risks", "accomplice_chance") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 1.0) {
                    cfg.accomplice_chance = f;
                }
            }
            ("risks", "pickpocket_chance") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 1.0) {
                    cfg.pickpocket_chance = f;
                }
            }
            ("ambience", "cabin_light_in_menu") => {
                if let Some(b) = parse_bool(val) {
                    cfg.cabin_light_in_menu = b;
                }
            }
            ("encounter", "unlock_doors_for_boarding") => {
                if let Some(b) = parse_bool(val) {
                    cfg.unlock_doors_for_boarding = b;
                }
            }
            ("encounter", "window_shot") => {
                if let Some(b) = parse_bool(val) {
                    cfg.window_shot = b;
                }
            }
            ("police", "police_ped_models") => cfg.police_ped_models = parse_u64_list(val),
            ("police", "shocking_event_types") => {
                cfg.shocking_event_types = val
                    .split([',', ' '])
                    .filter_map(|t| t.trim().parse::<i32>().ok())
                    .collect();
            }
            ("police", "shocking_event_radius") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.shocking_event_radius = f.clamp(5.0, 120.0);
                }
            }
            ("police", "hostile_animal_radius") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.hostile_animal_radius = f.clamp(0.0, 60.0);
                }
            }
            ("ambience", "suspension_enabled") => {
                if let Some(b) = parse_bool(val) {
                    cfg.suspension_enabled = b;
                }
            }
            ("ambience", "suspension_strength") => {
                if let Some(f) = parse_f32_clamped(val, 0.0, 3.0) {
                    cfg.suspension_strength = f;
                }
            }
            ("ambience", "pad_rumble") => {
                if let Some(b) = parse_bool(val) {
                    cfg.pad_rumble = b;
                }
            }
            ("ambience", "lights_off_in_service") => {
                if let Some(b) = parse_bool(val) {
                    cfg.lights_off_in_service = b;
                }
            }
            ("advanced", "camera_rot_units") => match val.to_ascii_lowercase().as_str() {
                "auto" => cfg.fp_rot_units = CamRotUnitsCfg::Auto,
                "deg" | "degrees" => cfg.fp_rot_units = CamRotUnitsCfg::Degrees,
                "rad" | "radians" => cfg.fp_rot_units = CamRotUnitsCfg::Radians,
                _ => {}
            },
            ("advanced", "low_vehicle_max_roof") => {
                if let Some(f) = parse_f32_clamped(val, 0.3, 3.0) {
                    cfg.low_vehicle_max_roof = f;
                }
            }
            ("voices", "muffle_when_exterior") => {
                if let Some(b) = parse_bool(val) {
                    cfg.muffle_when_exterior = b;
                }
            }
            ("voices", "acoustics") => {
                if let Some(b) = parse_bool(val) {
                    cfg.acoustics = b;
                }
            }
            ("voices", "npc_moans_enabled") => {
                if let Some(b) = parse_bool(val) {
                    cfg.npc_moans_enabled = b;
                }
            }
            ("voices", "player_voice_source") => match val.trim().to_ascii_lowercase().as_str() {
                "native" | "gtavi" | "game" => cfg.player_voice_source = PlayerVoiceSource::Native,
                "pack" | "wav" | "extracted" => cfg.player_voice_source = PlayerVoiceSource::Pack,
                "off" | "none" | "disabled" | "0" => cfg.player_voice_source = PlayerVoiceSource::Off,
                _ => {}
            },
            ("voices", "player_jason_dir") => {
                cfg.player_jason_dir = val.trim().to_string();
            }
            ("voices", "player_lucia_dir") => {
                cfg.player_lucia_dir = val.trim().to_string();
            }
            ("voices", "player_voice_whitelist") => {
                cfg.player_voice_whitelist = parse_token_list(val);
            }
            ("voices", "player_voice_blacklist") => {
                cfg.player_voice_blacklist = parse_token_list(val);
            }
            ("police", "mode") => match val.to_ascii_lowercase().as_str() {
                "off" | "0" | "disabled" => cfg.police_mode = PoliceMode::Off,
                "realistic" | "on" | "1" => cfg.police_mode = PoliceMode::Realistic,
                _ => {}
            },
            ("police", "alert_radius") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.police_alert_radius = f.clamp(15.0, 120.0);
                }
            }
            ("police", "tension_rate") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.police_tension_rate = f.clamp(0.2, 4.0);
                }
            }
            ("advanced", "manifest_path") => {
                if !val.is_empty() {
                    cfg.anim_manifest_path = val.to_string();
                }
            }
            ("advanced", "experimental_scripted_anim") => {
                if let Some(b) = parse_bool(val) {
                    cfg.experimental_scripted_anim = b;
                }
            }
            ("voices", "enabled") => {
                if let Some(b) = parse_bool(val) {
                    cfg.external_voice_pack = b;
                }
            }
            ("voices", "lip_sync") => {
                if let Some(b) = parse_bool(val) {
                    cfg.lip_sync = b;
                }
            }
            ("voices", "dir") => {
                if !val.is_empty() {
                    cfg.voice_pack_dir = val.to_string();
                }
            }
            ("voices", "volume") => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    cfg.voice_volume = f.clamp(0.0, 1.0);
                }
            }
            _ => {}
        }
    }
    flush_draft(&mut draft, &mut cfg.custom_zones);
    flush_restricted(&mut restricted, &mut cfg.restricted_zones);

    if cfg.loot_base_cash_max < cfg.loot_base_cash_min {
        cfg.loot_base_cash_max = cfg.loot_base_cash_min;
    }
    if cfg.spawn_distance_max < cfg.spawn_distance_min + 6.0 {
        cfg.spawn_distance_max = cfg.spawn_distance_min + 6.0;
    }
    // Otherwise an NPC could be released the frame she appears.
    cfg.despawn_distance = cfg.despawn_distance.max(cfg.spawn_distance_max + 10.0);
    cfg
}

/// Default `[voices] dir`, in the mods folder.
pub const VOICES_DIR: &str = "street_services\\voices";

pub const DEFAULT_INI_TEMPLATE: &str = r#"[general]
enabled = true
debug_log = false
jason_only = true
language = auto

[schedule]
start_hour = 21
end_hour = 5
allow_daytime_spawns = false
rain_spawn_scale = 0.35
storm_blocks_spawn = true

[spawning]
frequency_scale = 1.0
interval_secs = 18.0
distance_min = 22.0
distance_max = 48.0
despawn_distance = 115.0
prefer_offscreen_spawn = true

[encounter]
hail_distance = 10.5
refusal_cooldown_secs = 20.0
unlock_doors_for_boarding = true
allow_rear_passengers = false
max_tilt_angle_deg = 35.0
window_shot = true

[seclusion]
find_spot_timeout_secs = 120.0
seclusion_min_road_dist = 14.0
seclusion_max_witnesses = 1
traffic_scan_radius = 30.0
max_nearby_moving_vehicles = 2

[session]
max_services_per_session = 3
service_duration_scale = 1.0
menu_idle_timeout_secs = 45.0
post_chat_probability = 0.6
post_chat_reply_timeout = 8.0

[economy]
price_multiplier = 1.0
client_memory = true
loot_base_cash_min = 10
loot_base_cash_max = 40

[risks]
ambush_chance = 0.06
accomplice_chance = 0.25
pickpocket_chance = 0.06

[police]
mode = realistic
alert_radius = 45.0
tension_rate = 1.0
los_checks = true
witness_reports = true
witness_report_secs = 25.0
shocking_event_radius = 25.0
shocking_event_types = 126, 138, 163, 200, 217, 218, 235, 455, 499, 528
hostile_animal_radius = 15.0
police_ped_models =

[ambience]
suspension_enabled = true
suspension_strength = 1.0
pad_rumble = true
cabin_light_in_menu = true
lights_off_in_service = false

[voices]
enabled = true
volume = 1.0
lip_sync = true
npc_moans_enabled = true
muffle_when_exterior = true
acoustics = true
player_voice_source = pack
player_voice_whitelist =
player_voice_blacklist =
dir = street_services\voices
player_jason_dir = player_jason
player_lucia_dir = player_lucia

[controls]
hail_key = E
horn_key = N
cancel_key = Backspace
horn_debounce_secs = 0.6
use_gamepad_controls = true
pad_horn_action = INPUT_VEH_HORN
pad_accept_action = INPUT_GAME_MENU_ACCEPT
pad_cancel_action = INPUT_GAME_MENU_CANCEL
disabled_controls = INPUT_PHONE

[advanced]
experimental_scripted_anim = true
manifest_path = street_services_anims.ini
low_vehicle_max_roof = 0.95
camera_rot_units = auto
"#;

/// Text of a settings file as Windows editors save it: UTF-8 (BOM or not), UTF-16 with a BOM, else
/// one byte per character (ANSI).
pub fn read_text(path: &Path) -> std::io::Result<String> {
    Ok(decode_text(std::fs::read(path)?))
}

fn decode_text(bytes: Vec<u8>) -> String {
    let utf16 = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks().0.iter().copied().map(unit).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes.as_slice() {
        [0xFF, 0xFE, ..] => return utf16(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => return utf16(u16::from_be_bytes),
        _ => {}
    }
    let text = String::from_utf8(bytes).unwrap_or_else(|e| e.as_bytes().iter().map(|&b| char::from(b)).collect());
    text.strip_prefix('\u{FEFF}').map(str::to_string).unwrap_or(text)
}

/// Settings files are checked for a change at most this often.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub fn modified_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

pub struct HotConfig {
    path: PathBuf,
    current: Arc<Config>,
    /// Modification time of the settings in use.
    last_mtime: Option<SystemTime>,
    /// Last version that could not be read (logged once).
    failed_mtime: Option<SystemTime>,
    last_check: Instant,
}

impl HotConfig {
    pub fn load_or_create(mods_dir: &Path) -> Self {
        let path = mods_dir.join("street_services.ini");
        let _ = std::fs::create_dir_all(mods_dir);
        crate::ini_update::install(&path, DEFAULT_INI_TEMPLATE, crate::ini_update::RELEASED_SETTINGS);
        let (current, mtime) = read_config_from_disk(&path);
        // Unreadable: the defaults until `poll_reload` manages to read it.
        let last_mtime = mtime.filter(|_| current.is_some());
        let current = Arc::new(current.unwrap_or_default());
        log_line(format_args!(
            "config loaded from {} (enabled={}, hours={:02}:00-{:02}:00, price_x={:.2}, police={:?}, custom_zones={})",
            path.display(),
            current.enabled,
            current.active_start_hour,
            current.active_end_hour,
            current.price_multiplier,
            current.police_mode,
            current.custom_zones.len(),
        ));
        Self {
            path,
            current,
            last_mtime,
            failed_mtime: None,
            last_check: Instant::now(),
        }
    }

    pub fn get(&self) -> &Config {
        &self.current
    }

    /// Cheap shared handle on the current config (no per-frame deep clone).
    pub fn shared(&self) -> Arc<Config> {
        Arc::clone(&self.current)
    }

    /// Checks file modification time at most every 2 seconds; reloads if changed.
    /// Returns `true` when a hot reload actually occurred.
    pub fn poll_reload(&mut self) -> bool {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_check) < POLL_INTERVAL {
            return false;
        }
        self.last_check = now;
        let mtime = modified_time(&self.path);
        if mtime.is_some() && mtime != self.last_mtime {
            let (new_cfg, new_mtime) = read_config_from_disk(&self.path);
            // Unreadable or empty file (editor mid-save): keep the current
            // settings and leave `last_mtime` untouched so the next poll retries.
            let Some(new_cfg) = new_cfg else {
                if mtime != self.failed_mtime {
                    self.failed_mtime = mtime;
                    log_line(format_args!("hot-reload skipped: cannot read {}", self.path.display()));
                }
                return false;
            };
            self.current = Arc::new(new_cfg);
            self.last_mtime = new_mtime;
            log_line(format_args!(
                "hot-reloaded {} (enabled={}, hours={:02}:00-{:02}:00, price_x={:.2}, police={:?})",
                self.path.display(),
                self.current.enabled,
                self.current.active_start_hour,
                self.current.active_end_hour,
                self.current.price_multiplier,
                self.current.police_mode,
            ));
            return true;
        }
        false
    }
}

fn read_config_from_disk(path: &Path) -> (Option<Config>, Option<SystemTime>) {
    let mtime = modified_time(path);
    match read_text(path) {
        // Empty: an editor truncated the file and has not written it yet.
        Ok(text) if !text.trim().is_empty() => (Some(parse_ini(&text)), mtime),
        _ => (None, mtime),
    }
}

