// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Leonida zone definitions (verified map coordinates), active schedule filtering,
//! and weather attenuation.

use crate::bootstrap::joaat;
use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZoneTier {
    /// Motels, industrial corridors, peripheral towns (Port Gellhorn, Ambrosia, Stockyard...)
    LowTier,
    /// Nightlife districts, beach strips, downtown Vice City (Ocean Beach, Downtown, Vice Beach...)
    NightlifeMid,
    /// Upscale islands, resorts, golf/mansion districts (Starfish Island, Leaf Links, Dalton Island...)
    UpscaleVip,
}

impl ZoneTier {
    pub const fn outfit_style(self) -> &'static str {
        match self {
            Self::LowTier => "casual_street",
            Self::NightlifeMid => "nightlife_evening",
            Self::UpscaleVip => "upscale_vip",
        }
    }

    /// Base 3-tier price table `(Quick, Standard, Deluxe)` in USD before vehicle & INI multipliers.
    pub const fn base_prices(self) -> [i64; 3] {
        match self {
            Self::LowTier => [25, 40, 60],
            Self::NightlifeMid => [80, 125, 180],
            Self::UpscaleVip => [250, 375, 500],
        }
    }
}

#[derive(Debug, Clone)]
pub struct ZoneDef {
    pub name: String,
    pub tier: ZoneTier,
    pub center_x: f32,
    pub center_y: f32,
    pub radius: f32,
    pub spawn_weight: f32,
    pub require_vip_vehicle: bool,
}

impl ZoneDef {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let dx = x - self.center_x;
        let dy = y - self.center_y;
        dx * dx + dy * dy <= self.radius * self.radius
    }

    pub fn dist_sq(&self, x: f32, y: f32) -> f32 {
        let dx = x - self.center_x;
        let dy = y - self.center_y;
        dx * dx + dy * dy
    }
}

/// `.ini` `[restricted.<id>]` circle where no service may take place (seclusion is refused).
#[derive(Debug, Clone)]
pub struct RestrictedZone {
    /// `<id>` of the `[restricted.<id>]` section (identification only).
    #[allow(dead_code)]
    pub name: String,
    pub center_x: f32,
    pub center_y: f32,
    pub radius: f32,
}

impl RestrictedZone {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let dx = x - self.center_x;
        let dy = y - self.center_y;
        dx * dx + dy * dy <= self.radius * self.radius
    }
}

pub fn in_restricted_zone(x: f32, y: f32, cfg: &Config) -> bool {
    cfg.restricted_zones.iter().any(|z| z.contains(x, y))
}

/// Static Leonida neighborhood entries sourced directly from `americascommon` map shapes.
#[derive(Clone, Copy)]
struct BuiltinZone {
    name: &'static str,
    tier: ZoneTier,
    x: f32,
    y: f32,
    radius: f32,
    weight: f32,
    vip_only: bool,
}

const BUILTIN_ZONES: &[BuiltinZone] = &[
    // --- LowTier: real motels, bars of the small towns, Port Gellhorn strip club, docks & working-class corridors ---
    // Coords sourced from `placelist.h` / `interiorlabels.h`.
    BuiltinZone { name: "Delights Cabaret",           tier: ZoneTier::LowTier,      x: -6325.0, y:  3460.0, radius: 200.0, weight: 1.25, vip_only: false },
    BuiltinZone { name: "Port Gellhorn",              tier: ZoneTier::LowTier,      x: -6363.0, y:  3861.0, radius: 240.0, weight: 1.15, vip_only: false },
    BuiltinZone { name: "The Thirsty Wolf",           tier: ZoneTier::LowTier,      x: -2023.0, y:  3900.0, radius: 300.0, weight: 1.05, vip_only: false },
    BuiltinZone { name: "Velvet Palm & Sunrise Motels", tier: ZoneTier::LowTier,    x: -1045.0, y:  -950.0, radius: 300.0, weight: 1.20, vip_only: false },
    BuiltinZone { name: "Stockyard",                  tier: ZoneTier::LowTier,      x:  -317.9, y:  1903.0, radius: 300.0, weight: 1.05, vip_only: false },
    BuiltinZone { name: "Port VC Docks",              tier: ZoneTier::LowTier,      x:   340.0, y:  -410.0, radius: 300.0, weight: 1.05, vip_only: false },
    BuiltinZone { name: "Southside",                  tier: ZoneTier::LowTier,      x: -1820.0, y: -2120.0, radius: 340.0, weight: 1.00, vip_only: false },
    BuiltinZone { name: "Salton",                     tier: ZoneTier::LowTier,      x: -1340.0, y:  -520.0, radius: 280.0, weight: 0.95, vip_only: false },
    BuiltinZone { name: "Watson Bay Motels",          tier: ZoneTier::LowTier,      x: -5100.0, y: -3310.0, radius: 260.0, weight: 0.95, vip_only: false },
    BuiltinZone { name: "The Rusty Anchor",           tier: ZoneTier::LowTier,      x: -2256.0, y: -5268.0, radius: 300.0, weight: 0.90, vip_only: false },

    // --- NightlifeMid: strip club, major nightclubs & beach nightlife strips ---
    BuiltinZone { name: "Jack of Hearts",             tier: ZoneTier::NightlifeMid, x:  -676.6, y:  1231.9, radius: 300.0, weight: 1.25, vip_only: false },
    BuiltinZone { name: "NINE1NINE & The Vault",      tier: ZoneTier::NightlifeMid, x:  -725.0, y:   481.0, radius: 360.0, weight: 1.25, vip_only: false },
    BuiltinZone { name: "Shore Club",                 tier: ZoneTier::NightlifeMid, x:  -386.1, y:  1044.6, radius: 280.0, weight: 1.05, vip_only: false },
    BuiltinZone { name: "Ocean Beach",                tier: ZoneTier::NightlifeMid, x:  1706.0, y:   483.1, radius: 360.0, weight: 1.15, vip_only: false },
    BuiltinZone { name: "Vice Beach Boardwalk",       tier: ZoneTier::NightlifeMid, x:  1930.0, y:   800.0, radius: 320.0, weight: 1.10, vip_only: false },
    BuiltinZone { name: "Washington Beach",           tier: ZoneTier::NightlifeMid, x:  1583.8, y:  2288.0, radius: 300.0, weight: 0.95, vip_only: false },

    BuiltinZone { name: "Tamarro Bar",                tier: ZoneTier::NightlifeMid, x: -1281.0, y: -1627.0, radius: 250.0, weight: 1.10, vip_only: false },
    BuiltinZone { name: "One Stop Liquor",            tier: ZoneTier::NightlifeMid, x:  1776.0, y:  1394.0, radius: 220.0, weight: 1.05, vip_only: false },
    BuiltinZone { name: "Little Cuba",                tier: ZoneTier::NightlifeMid, x: -1200.0, y:   110.0, radius: 240.0, weight: 1.05, vip_only: false },

    // --- UpscaleVip: luxury hotel strips & spas ---
    BuiltinZone { name: "Y Hotel & Sapphire Strip",   tier: ZoneTier::UpscaleVip,   x:  1865.0, y:  1745.0, radius: 320.0, weight: 0.60, vip_only: true },
    BuiltinZone { name: "High Life & Annabelle Hotels", tier: ZoneTier::UpscaleVip, x:  1870.0, y:  -235.0, radius: 280.0, weight: 0.55, vip_only: true },
    BuiltinZone { name: "Banner Hotel & Spa",         tier: ZoneTier::UpscaleVip,   x:  -637.0, y:  -505.0, radius: 284.0, weight: 0.55, vip_only: true },
    BuiltinZone { name: "Capri",                      tier: ZoneTier::UpscaleVip,   x: -6920.0, y:   160.0, radius: 240.0, weight: 0.55, vip_only: true },
];

/// `resolve_zone(..).is_some()` without building the zone (asked every frame).
pub fn in_active_zone(x: f32, y: f32, cfg: &Config) -> bool {
    cfg.custom_zones.iter().any(|z| z.contains(x, y))
        || BUILTIN_ZONES.iter().any(|z| (x - z.x).powi(2) + (y - z.y).powi(2) <= z.radius * z.radius)
}

/// Resolves the active Leonida zone for world `(x, y)`.
/// Custom `.ini` zones have priority over built-in districts; among overlapping matches,
/// the closest zone center wins.
pub fn resolve_zone(x: f32, y: f32, cfg: &Config) -> Option<ZoneDef> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if let Some(best_custom) = cfg
        .custom_zones
        .iter()
        .filter(|z| z.contains(x, y))
        .min_by(|a, b| {
            a.dist_sq(x, y)
                .partial_cmp(&b.dist_sq(x, y))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    {
        return Some(best_custom.clone());
    }

    BUILTIN_ZONES
        .iter()
        .filter(|z| {
            let dx = x - z.x;
            let dy = y - z.y;
            dx * dx + dy * dy <= z.radius * z.radius
        })
        .min_by(|a, b| {
            let da = (x - a.x).powi(2) + (y - a.y).powi(2);
            let db = (x - b.x).powi(2) + (y - b.y).powi(2);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|z| ZoneDef {
            name: z.name.to_string(),
            tier: z.tier,
            center_x: z.x,
            center_y: z.y,
            radius: z.radius,
            spawn_weight: z.weight,
            require_vip_vehicle: z.vip_only,
        })
}

/// Checks whether the in-game clock hour (`0..=23`) falls inside `[start_hour, end_hour)`.
/// Supports wraparound across midnight (e.g. `21..5` matches 21, 22, 23, 0, 1, 2, 3, 4).
pub fn is_hour_in_window(hour: u8, start_hour: u8, end_hour: u8) -> bool {
    let h = hour % 24;
    let s = start_hour % 24;
    let e = end_hour % 24;
    if s == e {
        // Full 24h window
        return true;
    }
    if s < e {
        h >= s && h < e
    } else {
        h >= s || h < e
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherSeverity {
    Dry,
    LightRain,
    HeavyRain,
    Storm,
}

/// Classifies weather severity from `GET_RAIN_LEVEL()` (`0.0..=1.0`) and
/// verified `weather.xml` weather type hash.
pub fn classify_weather(rain_level: f32, weather_hash: u32) -> WeatherSeverity {
    const STORM_NAMES: &[&str] = &[
        "AM_Thunder_Storm",
        "AM_Thunder_Storm_Su",
        "AM_Thunder_Storm_Au",
        "AM_Thunder",
        "AM_Thunder_Su",
        "AM_Thunder_Au",
        "AM_Thunder_Lightning",
        "AM_Thunder_Lightning_Su",
        "AM_Thunder_Lightning_Au",
        "AM_Tropical_Storm",
        "AM_Tropical_Storm_Su",
        "AM_Tropical_Storm_Au",
        "AM_Hurricane",
        "AM_Hurricane_Au",
        "THUNDER",
        "THUNDERSTORM",
        "HURRICANE",
    ];
    const HEAVY_RAIN_NAMES: &[&str] = &[
        "AM_HeavyRain",
        "AM_HeavyRain_Sp",
        "AM_HeavyRain_Su",
        "AM_HeavyRain_Au",
        "AM_HeavyShowerA",
        "AM_HeavyShowerB",
        "AM_HeavyShowerA_Su",
        "AM_HeavyShowerB_Su",
        "AM_HeavyShowerA_Au",
        "AM_HeavyShowerB_Au",
    ];
    const LIGHT_RAIN_NAMES: &[&str] = &[
        "AM_Rain",
        "AM_Rain_Sp",
        "AM_Rain_Su",
        "AM_Rain_Au",
        "AM_Drizzle",
        "AM_Drizzle_W",
        "AM_Drizzle_Sp",
        "AM_Drizzle_Su",
        "AM_Drizzle_Au",
        "AM_Shower",
        "RAIN",
        "DRIZZLE",
        "SHOWER",
    ];

    if weather_hash != 0 {
        if STORM_NAMES.iter().any(|n| joaat(n) == weather_hash) {
            return WeatherSeverity::Storm;
        }
        if HEAVY_RAIN_NAMES.iter().any(|n| joaat(n) == weather_hash) {
            return WeatherSeverity::HeavyRain;
        }
        if LIGHT_RAIN_NAMES.iter().any(|n| joaat(n) == weather_hash) {
            return if rain_level >= 0.65 {
                WeatherSeverity::HeavyRain
            } else {
                WeatherSeverity::LightRain
            };
        }
    }

    if rain_level >= 0.85 {
        WeatherSeverity::Storm
    } else if rain_level >= 0.45 {
        WeatherSeverity::HeavyRain
    } else if rain_level >= 0.12 {
        WeatherSeverity::LightRain
    } else {
        WeatherSeverity::Dry
    }
}

/// Why nobody works the street now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreetClosed {
    Storm,
    Daylight,
}

/// `None`: the street is open (`active_*_hour`, `allow_daytime_spawns`, `storm_blocks_spawn`).
pub fn street_closed(hour: u8, rain_level: f32, weather_hash: u32, cfg: &Config) -> Option<StreetClosed> {
    if !cfg.allow_daytime_spawns && !is_hour_in_window(hour, cfg.active_start_hour, cfg.active_end_hour) {
        Some(StreetClosed::Daylight)
    } else if cfg.storm_blocks_spawn && classify_weather(rain_level, weather_hash) == WeatherSeverity::Storm {
        Some(StreetClosed::Storm)
    } else {
        None
    }
}

/// Computes effective spawn multiplier `0.0..=3.0` from zone, clock hour, weather, and config.
pub fn effective_spawn_factor(
    zone: &ZoneDef,
    hour: u8,
    rain_level: f32,
    weather_hash: u32,
    cfg: &Config,
) -> f32 {
    if !cfg.enabled
        || cfg.spawn_chance_scale <= 0.0
        || street_closed(hour, rain_level, weather_hash, cfg).is_some()
    {
        return 0.0;
    }
    let in_night = is_hour_in_window(hour, cfg.active_start_hour, cfg.active_end_hour);
    let time_mult = if in_night { 1.0 } else { 0.25 };

    let weather_mult = match classify_weather(rain_level, weather_hash) {
        WeatherSeverity::Dry => 1.0,
        WeatherSeverity::LightRain => (0.65 + 0.35 * cfg.rain_spawn_scale).clamp(0.0, 1.0),
        WeatherSeverity::HeavyRain => cfg.rain_spawn_scale.clamp(0.0, 1.0),
        WeatherSeverity::Storm => (cfg.rain_spawn_scale * 0.25).clamp(0.0, 1.0),
    };

    (zone.spawn_weight * time_mult * weather_mult * cfg.spawn_chance_scale).clamp(0.0, 3.0)
}

