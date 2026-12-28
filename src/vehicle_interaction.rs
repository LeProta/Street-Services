// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Core GTA-style street encounter state machine, verified 64-bit vehicle classifier,
//! seclusion evaluator, police realism tension system, and AI safety aborts.

use std::cell::RefCell;

use crate::bootstrap::{
    Entity, LocalInputTracker, NativeRuntime, Vec3,
    scan_nearby_peds_with_models, scan_nearby_vehicles_with_models,
};
use crate::config::{Config, PoliceMode};
use crate::economy::{
    PaymentOutcome, ServiceQuote, ServiceTier, affordable_mask, build_menu_quotes,
    charge_wallet_cash, query_wallet_cash,
};
use crate::npc_spawn::WindowSide;
use crate::prompts::PromptController;
use crate::street_watch::{DamageWatch, animal_attack_near};
use crate::world_watch::{LineOfSight, is_facing_ped, is_police_ped};
use crate::zones::{ZoneDef, ZoneTier, in_restricted_zone};

// ============================================================================
// Verified 64-bit vehicle model keys (`spawnlist.h`, sorted for binary_search)
// ============================================================================

/// 173 verified models that cannot host a street encounter:
/// motorbikes, bicycles/scooters, quads, boats, aircraft, trains, trailers,
/// emergency vehicles (police/ambulance/fire/coastguard/military), heavy trucks/buses/farm/industrial.
/// Measured cabins out of reach (`marshall`, `swamp`, `wastelander`: seat 1.9 m or more above the ground; `moocher`, `trotter`:
/// seats 1.5 m apart or more).
const REJECTED_KEYS: &[u64] = &[
    0x0040_8EAD_CA42_BEF4, 0x0170_7A89_3E97_0344, 0x036F_E6FD_0A39_59A0, 0x0664_E3EC_EF20_12C2,
    0x071F_190F_26C0_24CC, 0x074C_429D_DE95_0BC5, 0x0AF5_430C_4343_839E, 0x0BB9_FDEF_C4BD_E3DB,
    0x0D9C_A116_D9C1_B64A, 0x1064_EA86_4C37_F874, 0x1088_0FEC_5B24_5C35, 0x10D3_23D5_55AC_74DB,
    0x12AD_0BEC_CB5D_E87C, 0x132A_A45A_E110_FEDB, 0x13BE_53D0_08CE_965F, 0x14A5_04B2_366C_4081,
    0x14B8_68D4_1CBF_2B96, 0x15A0_62E3_FD99_3486, 0x1894_B0C6_83E7_E218, 0x1AE7_FB94_02B1_9C09,
    0x1B71_D290_1009_EB57, 0x1D60_7A69_053F_1E1D, 0x1D8B_67FC_5923_E749, 0x1E24_E10B_AA8F_013A,
    0x218E_D659_6DF2_B209, 0x22E9_AE3C_D4DC_5EFF, 0x253F_4593_66E7_DC59, 0x2559_BA9E_0E35_B891,
    0x2716_9B29_EB40_B641, 0x2B33_B068_0B74_5963, 0x2E5F_37F8_732E_594F, 0x2E60_77A8_514A_5F6C,
    0x303F_CE14_BF76_7611, 0x32C2_9D59_D28A_CF7A, 0x36A5_5933_34CF_0B3A, 0x36D5_B35F_2DB4_DECF,
    0x37BB_C466_9497_0469, 0x3849_76E3_228F_B145, 0x3B06_70BE_A710_2573, 0x3B2B_1267_72B9_9471,
    0x3CBD_42C5_0F14_6E14, 0x3D4C_96A3_B2BD_14FE, 0x3E44_C05A_19E2_EBBD, 0x3E6C_5CF4_7EB6_609D,
    0x3F0D_910B_190D_B6FC, 0x449A_8943_A9DA_8B26, 0x4750_05FA_8339_4E3E, 0x4788_466D_317A_C90C,
    0x4828_42F9_30E9_CB85, 0x4987_C27A_FC04_1E6D, 0x49BC_B0CD_2D5C_EE43, 0x4B07_DB89_65F3_9AB4,
    0x4B82_320C_C529_3143, 0x4F0A_932D_E35A_0E73, 0x4F97_3E5E_2320_1EB3, 0x5021_84DC_CEAD_EC47,
    0x51FE_2129_8AB0_8763, 0x5206_C866_C9A1_2887, 0x524E_E43F_2896_3650, 0x56A1_339A_B42C_C155,
    0x585D_8E38_D55E_D8B4, 0x58FC_7079_F9A3_0ABA, 0x5904_17B3_0B28_3C70, 0x590D_9A86_2B15_0F3B,
    0x5942_8F74_A4FF_74E6, 0x5C11_A6E0_1395_A464, 0x5CC6_2112_F58B_4E42, 0x5E5E_5958_D4AD_69D2,
    0x61E7_A0A5_901B_7F5C, 0x6478_4D26_585B_4C19, 0x64C0_0B97_DCD6_5192, 0x67A1_CBFE_0ADD_FD54,
    0x684A_6B97_B6B0_AC27, 0x6C00_88BE_0B14_40A1, 0x70D5_4E4D_4361_6BCB, 0x719E_595B_D68E_4625,
    0x7261_F9EA_A39B_720E, 0x736D_0698_0A83_4213, 0x743D_62FA_BE07_D567, 0x7859_CDC2_6928_CE2D,
    0x785D_0AEF_E4DF_ABBB, 0x7864_97C0_8FD0_81F8, 0x7929_BE79_8B1D_0469, 0x7B4E_1D9F_1CB8_5552,
    0x7D26_ACDB_D3BC_B481, 0x7F65_8022_2551_992E, 0x80E3_E11F_E143_AFD4, 0x8121_59B6_3354_BDF5,
    0x813B_4B53_0E46_3889, 0x8164_1535_832F_BD74, 0x8262_6DC5_93D0_A997, 0x82DB_2B6C_2C21_A79A,
    0x833F_7939_ECB6_A4E3, 0x87B4_C6DC_5B0F_23AE, 0x87B6_C9B7_09DD_0B2F, 0x8970_C692_A0DA_E75C,
    0x8AB3_B730_A31F_A764, 0x8BE7_2B31_90F3_264E, 0x8EA8_FC10_3C51_3F9A, 0x8FDC_F2BD_589C_7CA0,
    0x8FFF_5E42_7EB5_B1CE, 0x9308_1C85_322F_5E40, 0x94A0_AD09_2C47_0C9D, 0x9541_9D13_0DB9_CFC8,
    0x964E_35F7_7D2E_6F77, 0x9B5F_FA9D_722E_F2D7, 0x9C1E_F98E_53D9_15CF, 0x9D6C_E814_87AA_FE39,
    0x9E72_6DFF_C8D2_2DEC, 0x9F17_4535_F077_6A5B, 0xA10B_B1F7_EDA7_D841, 0xA12D_0ADF_B58E_0BC1,
    0xA2D9_8D0B_FF75_BABB, 0xA31E_FFE4_28B7_274C, 0xA3BA_78A1_19B7_3731, 0xA445_99A2_25B9_44EE,
    0xA4E8_29B7_E368_EF47, 0xA63B_AA8E_11CB_BCFF, 0xA71A_14DE_62AB_C578, 0xA8E5_B3B7_5595_F855,
    0xABC6_A0AF_403D_7B74, 0xAF87_F685_2466_0D3C, 0xAFBE_2516_20DA_F34D, 0xB1AA_BBE3_79E6_C06B,
    0xB237_161F_01B3_A9AD, 0xB59F_FDA0_14CF_5C1A, 0xB65A_13C5_89DA_A389, 0xB8A9_409B_D69C_586C,
    0xB93E_52D4_DD90_36FF, 0xB961_DE72_C18E_DF77, 0xBACE_FD45_7E06_5833, 0xBBE5_73F0_B7DA_49A8,
    0xBD61_21AD_5672_9DC4, 0xBDA5_9CAD_E99A_8DD5, 0xC387_02A7_8B32_861B, 0xC4B9_3568_5524_5200,
    0xC5BD_5234_49A9_3C6F, 0xC5D7_B9CD_1CA9_D5DE, 0xC604_6E50_D9AA_B079, 0xC638_8101_2176_A9D4,
    0xC688_6898_E7AA_E4AF, 0xC7D1_1853_C8F8_DDBD, 0xC7F6_46CD_87F9_A2F4, 0xC82C_4ABA_AC78_97A2,
    0xC90B_5928_E300_DA7F, 0xCA0D_7CD2_9165_7C2A, 0xD1AC_77F0_E14D_BC67, 0xD9DF_B2A3_3DCC_6CD0,
    0xDB43_99E4_3A1C_19DE, 0xDB8C_B92A_4CBA_3353, 0xDDAE_B6DE_B3F0_CBDA, 0xDDED_95FD_84DE_C483,
    0xDDEF_8843_112B_2F92, 0xE083_1068_7813_3705, 0xE335_F173_8A07_3FEB, 0xE629_C671_9A92_536F,
    0xE8C6_6FF6_F335_D9C2, 0xE9C2_0F73_6C4E_CA84, 0xEB82_3EA1_DAEE_0460, 0xEEBA_E6AD_3830_E800,
    0xEED9_24E1_31E0_F119, 0xEF09_B242_B682_B9A9, 0xEFA1_6C1F_C306_C197, 0xF348_2F1C_2BBA_4F6F,
    0xF5CC_DB99_2CA0_BFD0, 0xF72D_3397_7C9E_3BBB, 0xF930_24C9_90FA_5BEE, 0xF9C6_1F0E_9075_2BED,
    0xFA7E_8F53_2979_07DC, 0xFC6D_3606_FCE5_C4B4, 0xFD51_227D_82AD_B62F, 0xFDA9_BEA1_D416_F987,
    0xFE29_572E_616C_25AD,
];

/// 19 verified sports / sport-classic / convertible car keys.
const SPORT_KEYS: &[u64] = &[
    0x3003_4415_462A_23E1, 0x45F4_1128_D3E3_CCE2, 0x460A_E9E4_BC79_92D1, 0x4892_BE1F_9E76_DE37,
    0x4D7D_198C_1208_432D, 0x5416_13F9_417C_82BA, 0x7BC4_9229_355A_3150, 0x910B_1F81_91B0_BE04,
    0x96F7_9E5E_3405_B7E9, 0xA7F6_AF9F_0637_077C, 0xAB50_F481_7420_4E80, 0xD13C_8787_9EDB_AE35,
    0xD3A1_9CEC_E719_C563, 0xD71B_36A1_BD18_A62C, 0xE37C_F089_BDAF_E9F0, 0xEAAF_21F3_8026_627D,
    0xEBFC_1000_21CE_01E2, 0xF061_C096_18DF_81F2, 0xFC18_EF4C_CE88_602D,
];

/// 9 verified luxury / super / hypercar keys.
const LUXURY_VIP_KEYS: &[u64] = &[
    0x53A3_F4AE_497E_0C3B, 0x9132_B1FA_6B15_6C7C, 0x9861_6824_B640_027A, 0xB6D4_DCD1_E5AC_CBE0,
    0xC5DF_EB18_0225_A12A, 0xD97C_B42A_0C5C_C67D, 0xDFED_AFE6_AF05_44CA, 0xE2DB_600C_92AC_9F01,
    0xE35F_4C93_2B2E_9C3F,
];

/// 4 verified police patrol / riot vehicle keys (`brigade`, `crake`, `polmav`, `riot`).
const POLICE_KEYS: &[u64] = &[
    0x0BB9_FDEF_C4BD_E3DB, 0x58FC_7079_F9A3_0ABA, 0x785D_0AEF_E4DF_ABBB, 0x813B_4B53_0E46_3889,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleTier {
    Rejected,
    Police,
    Standard,
    Sport,
    LuxuryVip,
}

pub fn classify_vehicle_model(model_key: u64) -> VehicleTier {
    if model_key == 0 {
        return VehicleTier::Rejected;
    }
    if POLICE_KEYS.binary_search(&model_key).is_ok() {
        return VehicleTier::Police;
    }
    if REJECTED_KEYS.binary_search(&model_key).is_ok() {
        return VehicleTier::Rejected;
    }
    if LUXURY_VIP_KEYS.binary_search(&model_key).is_ok() {
        return VehicleTier::LuxuryVip;
    }
    if SPORT_KEYS.binary_search(&model_key).is_ok() {
        return VehicleTier::Sport;
    }
    VehicleTier::Standard
}

pub fn is_police_vehicle_model(model_key: u64) -> bool {
    POLICE_KEYS.binary_search(&model_key).is_ok()
}

/// Land emergency responders (`ambulance`, `ambulance2`, `firetruk2`): already part of
/// `REJECTED_KEYS`, not law enforcement. They count as witnesses near the spot.
/// Source: ViceHook `menu/spawnlist.h` (groups "Ambulance" and "Fire"). The
/// "Police" group of that list holds exactly the 4 `POLICE_KEYS`: no other police key exists.
const EMERGENCY_KEYS: &[u64] = &[0x3B06_70BE_A710_2573, 0x4987_C27A_FC04_1E6D, 0x9F17_4535_F077_6A5B];

pub fn is_emergency_vehicle_model(model_key: u64) -> bool {
    EMERGENCY_KEYS.binary_search(&model_key).is_ok()
}

/// Dangerous wildlife (`name64` of the `vicerpf catalog peds` models, sorted): gators,
/// caiman, crocodiles, panthers, tiger, bears, boars.
const HOSTILE_ANIMAL_KEYS: &[u64] = &[
    0x0360_9D1A_43FB_5AA9, // crm_panther_florida_f_00
    0x0A96_439A_0064_36D6, // crm_bear_legendary_m_00
    0x15E2_7C8D_D4E7_B55B, // crr_crocodile_legendary_m_00
    0x16CE_7804_4EED_2B21, // crr_alligator_twohead_m_00
    0x2110_B545_23C9_864C, // crm_boar_rarespotted_m_00
    0x261B_04D6_FAF1_2141, // crr_crocodile_mutated_m_00
    0x2641_7F50_D074_6FE7, // crm_panther_florida_m_00
    0x2BAC_3FDB_15AB_81A9, // crr_alligator_american_m_01
    0x2FFE_1F58_C74E_6F91, // crm_bear_polar_f_00
    0x3B07_B997_653A_57C7, // crr_alligator_legendary_m_00
    0x492F_E289_9573_7A67, // crm_panther_rareblacksouthern_m_00
    0x4F1E_A219_DAA1_FD01, // crr_crocodile_american_m_00
    0x60B6_B703_517A_E350, // crr_caiman_spectacled_m_00
    0x63CD_79FA_8E9A_2350, // crm_boar_wild_m_00
    0x77DC_3510_037D_CE9B, // crm_bear_blackamerican_m_00
    0x7A83_8884_E2AD_865C, // crm_boar_legendary_m_00
    0x8868_20B8_B82C_3E9E, // crr_crocodile_american_m_02
    0xA10C_2CC4_0A89_9475, // crm_bear_polar_m_00
    0xB6F7_9813_7791_350D, // crr_crocodile_american_m_01
    0xC6E7_E492_66B1_EE9F, // crm_panther_black_m_00
    0xCC16_3C23_E5B4_C53A, // crr_alligator_american_m_02
    0xD6E4_129A_62C0_9770, // crm_boar_wild_m_01
    0xD824_844D_21A1_8524, // crr_alligator_american_m_00
    0xE164_99EB_1B7A_6734, // a_c_alligator_01
    0xE33C_86AE_4646_CB4E, // crm_panther_legendary_m_00
    0xE7F7_F58D_C546_86D9, // crm_tiger_bengal_m_00
];

pub fn is_hostile_animal_model(model_key: u64) -> bool {
    HOSTILE_ANIMAL_KEYS.binary_search(&model_key).is_ok()
}

// ============================================================================
// Pure deterministic state machine (unit-testable without game runtime)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncounterPhase {
    Idle,
    WaitingForHail,
    ApproachingVehicle,
    LeaningOnCar,
    BoardingVehicle,
    SeekingSeclusion,
    ServiceSelection,
    InService,
    /// Optional chat after a service: anecdote + 3 player replies (sympathy / sarcasm / contempt).
    PostServiceChat,
    ExitingPostService,
    FleeingAbort,
}

impl EncounterPhase {
    /// Phases where she sits in the player's car.
    pub const fn is_in_car(self) -> bool {
        matches!(
            self,
            Self::SeekingSeclusion | Self::ServiceSelection | Self::InService | Self::PostServiceChat
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// She has had enough of him tonight.
    HadEnough,
    Wanted,
    InCombatOrArmed,
    NotStopped,
    UnsupportedVehicle,
    NoFreePassengerSeat,
    VehicleTooDamaged,
    VehicleNotVipEnough,
    VehicleOnFire,
    VehicleOverturned,
    VehicleInWater,
    /// She remembers how he behaved (`ClientRank::Blacklisted`), or he has just insulted or shoved her.
    BadReputation,
}

/// Why an active encounter was interrupted (drives her audio reaction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    Gunfire,
    Police,
    AbruptDrive,
    PlayerLeftVehicle,
    PlayerArmed,
    /// He fights somebody with his bare hands.
    PlayerInCombat,
    RecklessDriving,
    /// The car stopped being driveable, caught fire or went into water (immediate evacuation).
    VehicleDisabled,
    /// The car rolled over / lies on its roof.
    VehicleOverturned,
    /// Unknown or armed ped in the car (carjacker, surprise passenger, squatter).
    Intruder,
    /// Hit, or run over.
    Assaulted,
    /// The car is hooked to something (tow truck, flatbed: repossession / impound).
    VehicleTowed,
    /// Dangerous animal next to the car while she is outside it (approach, window, boarding).
    HostileAnimal,
}

/// One-time warnings (anti-repeat flags in [`EncounterMachine`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarnKind {
    BadSpot,
    RecklessDriving,
    Impatient,
    MenuIdle,
    /// `.ini` shocking event type nearby: she remarks on it, no passer-by runs from it.
    ShockingScene,
}

/// Calm early endings decided by the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveUpReason {
    Impatient,
    MenuIdle,
    NoFunds,
}

/// Player reply tone in [`EncounterPhase::PostServiceChat`]. The menu has two buttons: `ACCEPT` =
/// `Sympathy`, `CANCEL` = `Sarcasm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTone {
    Sympathy,
    Sarcasm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeclusionStatus {
    Secluded,
    OnMainRoad,
    TooExposed,
    WitnessesNearby(usize),
    PoliceNearby,
    HeavyTraffic(usize),
    RestrictedArea,
}

impl SeclusionStatus {
    pub fn is_secluded(self) -> bool {
        matches!(self, Self::Secluded)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VehicleEligibility {
    pub in_vehicle: bool,
    pub driveable: bool,
    pub speed_mps: f32,
    pub vehicle_tier: VehicleTier,
    /// Player drives and the front passenger seat is free.
    pub passenger_seat_free: bool,
    /// Someone sits on a rear seat.
    pub rear_seats_occupied: bool,
    pub body_health: f32,
    pub engine_health: f32,
    pub wanted_level: i32,
    pub in_combat: bool,
    pub armed_or_shooting: bool,
    pub on_fire: bool,
    pub in_water: bool,
    pub upside_down: bool,
    /// `max(|pitch|, |roll|)` in degrees (`GET_ENTITY_ROTATION` returns radians).
    pub tilt_deg: f32,
}

impl Default for VehicleEligibility {
    fn default() -> Self {
        Self {
            in_vehicle: false,
            driveable: false,
            speed_mps: 0.0,
            vehicle_tier: VehicleTier::Standard,
            passenger_seat_free: false,
            rear_seats_occupied: false,
            body_health: 1.0,
            engine_health: 1.0,
            wanted_level: 0,
            in_combat: false,
            armed_or_shooting: false,
            on_fire: false,
            in_water: false,
            upside_down: false,
            tilt_deg: 0.0,
        }
    }
}

fn is_vehicle_too_damaged(body_health: f32, engine_health: f32) -> bool {
    // The game's `GET_VEHICLE_BODY_HEALTH` / `GET_VEHICLE_ENGINE_HEALTH` return
    // normalized `0.0..=1.0` (verified live on a fresh Dominator: body=1.0, eng=1.0).
    // Still support legacy `0.0..=1000.0` values when > 1.5.
    let body_norm = if body_health > 1.5 {
        body_health / 1000.0
    } else {
        body_health
    };
    let eng_norm = if engine_health > 1.5 {
        engine_health / 1000.0
    } else {
        engine_health
    };
    body_norm < 0.35 || eng_norm < 0.25
}

/// Below it the car is stopped for her.
const STOPPED_MPS: f32 = 1.3;
/// Faster than this with her on her way out, he races off with her.
const RACES_OFF_MPS: f32 = 3.5;
/// A hail from a moving car is remembered this long: she comes if he stops by then.
const HAIL_MEMORY_SECS: f32 = 4.0;

pub fn check_hail_eligibility(
    v: &VehicleEligibility,
    zone: &ZoneDef,
    cfg: &Config,
) -> Result<(), RefusalReason> {
    if !v.in_vehicle
        || !v.driveable
        || matches!(v.vehicle_tier, VehicleTier::Rejected | VehicleTier::Police)
    {
        return Err(RefusalReason::UnsupportedVehicle);
    }
    if v.wanted_level > 0 {
        return Err(RefusalReason::Wanted);
    }
    if v.in_combat || v.armed_or_shooting {
        return Err(RefusalReason::InCombatOrArmed);
    }
    if v.on_fire {
        return Err(RefusalReason::VehicleOnFire);
    }
    if v.in_water {
        return Err(RefusalReason::VehicleInWater);
    }
    if v.upside_down || v.tilt_deg > cfg.max_tilt_angle_deg {
        return Err(RefusalReason::VehicleOverturned);
    }
    if v.speed_mps > STOPPED_MPS {
        return Err(RefusalReason::NotStopped);
    }
    if !v.passenger_seat_free || (v.rear_seats_occupied && !cfg.allow_rear_passengers) {
        return Err(RefusalReason::NoFreePassengerSeat);
    }
    if is_vehicle_too_damaged(v.body_health, v.engine_health) {
        return Err(RefusalReason::VehicleTooDamaged);
    }
    if zone.require_vip_vehicle
        && !matches!(v.vehicle_tier, VehicleTier::LuxuryVip | VehicleTier::Sport)
    {
        return Err(RefusalReason::VehicleNotVipEnough);
    }
    Ok(())
}

/// She would not come to him, were he to stop: she does not call out to him either.
pub fn would_refuse(snap: &EncounterSnapshot, zone: &ZoneDef, cfg: &Config) -> bool {
    let stopped = VehicleEligibility { speed_mps: 0.0, ..snap.eligibility };
    snap.blacklisted || snap.offended || snap.had_enough || check_hail_eligibility(&stopped, zone, cfg).is_err()
}

/// The button that calls her is worth showing: he drives, and she would not just ignore him.
pub fn may_hail(snap: &EncounterSnapshot, zone: &ZoneDef, cfg: &Config) -> bool {
    snap.player_drives
        && snap.dist_player_npc <= cfg.hail_distance
        && !(snap.npc_refusal_cooldown > 0.0 && would_refuse(snap, zone, cfg))
}

/// Inputs of the spot evaluation (one pool scan every 0.45 s).
#[derive(Debug, Clone, Copy, Default)]
pub struct SpotScan {
    pub on_road: bool,
    pub dist_to_road_node: f32,
    /// `GET_VEHICLE_NODE_PROPERTIES` density at the nearest road node (`None` = unknown).
    pub road_density: Option<i32>,
    /// Near a traffic light, crosswalk, or open night storefront (`spots::exposed_reason`).
    pub exposed: bool,
    pub witnesses: usize,
    pub police_nearby: bool,
    /// Pool address of the closest facing policeman on foot seeing the car (if any).
    pub police_ped_addr: Option<usize>,
    pub moving_traffic: usize,
    pub restricted: bool,
}

fn is_road_rejected(
    on_road: bool,
    dist_to_road_node: f32,
    road_density: Option<i32>,
    cfg: &Config,
) -> bool {
    // Parked directly on a road: reject busy roads even mid-block between two nodes,
    // and always enforce `seclusion_min_road_dist` on quieter roads.
    (on_road
        && (road_density.is_some_and(|d| d >= 2)
            || dist_to_road_node < cfg.seclusion_min_road_dist))
        // Pulled slightly onto the curb/sidewalk of a busy avenue (`density >= 3`): still too public.
        || (!on_road && dist_to_road_node < 9.0 && road_density.is_some_and(|d| d >= 3))
}

pub fn evaluate_seclusion(scan: &SpotScan, cfg: &Config) -> SeclusionStatus {
    if scan.police_nearby {
        return SeclusionStatus::PoliceNearby;
    }
    if scan.restricted {
        return SeclusionStatus::RestrictedArea;
    }
    if scan.exposed {
        return SeclusionStatus::TooExposed;
    }
    if is_road_rejected(scan.on_road, scan.dist_to_road_node, scan.road_density, cfg) {
        return SeclusionStatus::OnMainRoad;
    }
    if scan.witnesses > cfg.seclusion_max_witnesses {
        return SeclusionStatus::WitnessesNearby(scan.witnesses);
    }
    if scan.moving_traffic > cfg.max_nearby_moving_vehicles {
        return SeclusionStatus::HeavyTraffic(scan.moving_traffic);
    }
    SeclusionStatus::Secluded
}

/// Heuristic (deduced, not verified): a ped origin less than 0.35 m above the ground is lying
/// down (dead / knocked out) and no longer watches the car.
pub fn is_lying_ped(ped_z: f32, ground_z: f32) -> bool {
    ped_z.is_finite() && ground_z.is_finite() && ped_z - ground_z < 0.35
}

/// Counts vehicles of `now` that moved more than `min_move_m` since `prev` (same pool address),
/// skipping the player's own car (`exclude_near` within 3.5 m).
pub fn count_moving_vehicles(
    prev: &[(usize, Vec3)],
    now: &[(usize, Vec3)],
    exclude_near: Vec3,
    min_move_m: f32,
) -> usize {
    now.iter()
        .filter(|(_, p)| p.dist(exclude_near) > 3.5)
        .filter(|(addr, p)| {
            prev.iter()
                .find(|(a, _)| a == addr)
                .is_some_and(|(_, old)| old.dist(*p) > min_move_m)
        })
        .count()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTriggers {
    pub hail_pressed: bool,
    #[allow(dead_code)]
    pub menu_up: bool,
    #[allow(dead_code)]
    pub menu_down: bool,
    pub menu_confirm: bool,
    pub quick_slot: Option<ServiceTier>,
    pub cancel_pressed: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct EncounterSnapshot {
    pub dt: f32,
    pub dist_player_npc: f32,
    pub npc_alive: bool,
    pub npc_in_player_veh: bool,
    pub player_in_same_veh: bool,
    pub veh_speed_mps: f32,
    pub wanted_level: i32,
    pub gunfire_or_explosion: bool,
    /// Within `GUNFIRE_CLOSE_M`, or fired by the player.
    pub gunfire_close: bool,
    /// She was just hit, or run over.
    pub assaulted: bool,
    pub seclusion: SeclusionStatus,
    pub police_nearby: bool,
    pub eligibility: VehicleEligibility,
    /// `|npc.z - door_spot.z|` during `ApproachingVehicle` (another level / under a bridge).
    pub npc_door_dz: f32,
    /// Bit `i` = service quote `i` is affordable with the cached cash.
    pub affordable_mask: u8,
    /// Per-NPC refusal cooldown left (seconds).
    pub npc_refusal_cooldown: f32,
    /// He insulted or shoved her a moment ago.
    pub offended: bool,
    /// The one who waits beside her was with him a moment ago: she comes if he calls, not because his car is still there.
    pub other_just_left: bool,
    /// `false` while the service animation is still streaming (the service clock waits).
    pub service_clock_running: bool,
    /// Effective total service duration in seconds (0 = fall back to `tier.duration_secs()`).
    pub service_duration_secs: f32,
    /// Witness alert speed while the service clock runs: duration before the longer services / now.
    pub witness_pace: f32,
    /// Extra boarding timeout (seconds) when walking around from the left/driver window.
    pub boarding_timeout_bonus: f32,
    /// Something stands against the passenger door (read while she boards).
    pub passenger_door_blocked: bool,
    pub post_chat_roll: f32,
    /// Random draw used to pick the offered service tier (initial and on cancel reroll).
    /// Crash-like speed drop this frame (edge).
    pub violent_shock: bool,
    /// Light / medium body impact this frame (below `violent_shock`): voice line only.
    pub light_impact: bool,
    /// Very high speed reached this frame (edge).
    pub reckless_driving: bool,
    /// Player's car not driveable, on fire or in water.
    pub vehicle_disabled: bool,
    /// Player's car upside down.
    pub vehicle_overturned: bool,
    /// Armed stranger in the car, or (in-car phases) a stranger on her seat / a new rear occupant.
    pub intruder: bool,
    /// One of the `.ini` shocking event types is active nearby.
    pub shocking_event: bool,
    /// She walks across the car's front (left-window detour stage 0).
    pub npc_crossing_vehicle_path: bool,
    /// Player's car attached to another entity (tow truck / flatbed).
    pub vehicle_towed: bool,
    /// Dangerous animal attacking somebody within `hostile_animal_radius` of the player.
    pub hostile_animal_near: bool,
    /// Player ducking at the wheel (in-car phases only).
    pub player_ducking: bool,
    /// Her original scene around the acts still plays (`prop_to_sit` before she gets out).
    pub cabin_scene_busy: bool,
    /// The player's or her reply line still has to be spoken or finished.
    pub dialogue_busy: bool,
    /// More people than allowed see the car.
    pub watched: bool,
    /// The client's bad reputation: she never comes.
    pub blacklisted: bool,
    /// `RefusalReason::HadEnough`.
    pub had_enough: bool,
    /// She only comes if he calls.
    pub waits_for_a_call: bool,
    /// A mugger is there, or she is with him: he may be the reason why the player got out.
    pub mugged: bool,
    /// The mugger is after the player: no menu until it is over.
    pub attacked: bool,
    /// She is with the mugger who is there.
    pub accomplice: bool,
    /// A thief is about to pull her out of the car, or her door is blocked and the player's seat not free yet: she does not get out now.
    pub pulled_out: bool,
    pub player_drives: bool,
    /// The car stood still just before this frame.
    pub was_parked: bool,
}

impl Default for EncounterSnapshot {
    fn default() -> Self {
        Self {
            dt: 0.0,
            dist_player_npc: 9999.0,
            npc_alive: true,
            npc_in_player_veh: false,
            player_in_same_veh: true,
            veh_speed_mps: 0.0,
            wanted_level: 0,
            gunfire_or_explosion: false,
            gunfire_close: false,
            assaulted: false,
            seclusion: SeclusionStatus::OnMainRoad,
            police_nearby: false,
            eligibility: VehicleEligibility::default(),
            npc_door_dz: 0.0,
            affordable_mask: 0b111,
            npc_refusal_cooldown: 0.0,
            offended: false,
            other_just_left: false,
            service_clock_running: true,
            service_duration_secs: 0.0,
            witness_pace: 1.0,
            boarding_timeout_bonus: 0.0,
            passenger_door_blocked: false,
            post_chat_roll: 1.0,
            violent_shock: false,
            light_impact: false,
            reckless_driving: false,
            vehicle_disabled: false,
            vehicle_overturned: false,
            intruder: false,
            shocking_event: false,
            npc_crossing_vehicle_path: false,
            vehicle_towed: false,
            hostile_animal_near: false,
            player_ducking: false,
            cabin_scene_busy: false,
            dialogue_busy: false,
            watched: false,
            blacklisted: false,
            had_enough: false,
            waits_for_a_call: false,
            mugged: false,
            attacked: false,
            accomplice: false,
            pulled_out: false,
            player_drives: true,
            was_parked: false,
        }
    }
}

/// The original game's hooker gives up when she is not seated after 10 s (`pb_prostitute`).
const BOARDING_SECS: f32 = 10.0;
/// A car driving past the door does not count.
const DOOR_BLOCKED_SECS: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineCommand {
    None,
    BeginApproach,
    BeginCarLean,
    ReturnToStreet,
    BeginBoarding,
    RequestPayment(ServiceTier),
    /// A service ended: stop the animation and grant the buff. `final_round`: she leaves next.
    ServiceRoundDone { tier: ServiceTier, final_round: bool },
    /// Player reply chosen in `PostServiceChat`.
    PostChatReply(ChatTone),
    /// Calm goodbye before leaving (after the chat).
    Farewell,
    GiveUp(GiveUpReason),
    Warn(WarnKind),
    CancelCalmly,
    /// Issued one frame after the exit decision so a re-seat never shares a frame with the exit task.
    LeaveVehicle { flee: bool },
    /// Issued once she is out of the car. A weapon in sight or distant shots: she walks away, as people do.
    StartFlee { run: bool },
    AbortAndFlee(AbortReason),
    RaiseWantedByPolice,
    ShowRefusal(RefusalReason),
    FinishCleanly,
}

/// People run from shots this close, and only walk away from farther ones (measured in game).
const GUNFIRE_CLOSE_M: f32 = 25.0;
/// Seconds the NPC may be seen outside the car during in-car phases before the encounter ends
/// (absorbs one-frame seat flag drops on re-seat).
const NPC_OUT_GRACE_SECS: f32 = 1.0;
/// Stopped this long in a place that does not suit, he is offered to give up.
const QUIT_OFFER_SECS: f32 = 0.5;
/// Shortest time the chat stays open after the player's choice.
const POST_CHAT_REPLY_SECS: f32 = 3.0;
/// The chat resolves then even if a voice line is still reported as playing.
const POST_CHAT_REPLY_MAX_SECS: f32 = 14.0;
/// Not enough money for any service: the greyed prices stay up this long, and until her offer is heard, before she
/// leaves; then even if a voice line is still reported as playing.
const NO_FUNDS_MENU_SECS: f32 = 3.0;
const NO_FUNDS_MENU_MAX_SECS: f32 = 6.0;

fn is_affordable(mask: u8, tier: ServiceTier) -> bool {
    mask & (1 << tier.index()) != 0
}

/// The service whose button is pressed: none when it is too expensive, nor when several are pressed at once.
pub fn single_service(pressed: [bool; 3], mask: u8) -> Option<ServiceTier> {
    let i = pressed.iter().position(|p| *p)?;
    let tier = ServiceTier::from_index(i);
    (pressed.iter().filter(|p| **p).count() == 1 && is_affordable(mask, tier)).then_some(tier)
}

/// How a calm end leaves them (`Farewell`, `GiveUp`, `CancelCalmly`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Parting {
    #[default]
    Friendly,
    /// She gave up on him, or he mocked her: nothing to remember him well for.
    Cold,
    /// He got out and left her in the car, between two services.
    WalkedOff,
}

/// Pure deterministic encounter state machine.
#[derive(Debug, Clone)]
pub struct EncounterMachine {
    pub phase: EncounterPhase,
    pub selected_tier: ServiceTier,
    pub active_service: Option<ServiceTier>,
    pub state_elapsed: f32,
    pub service_elapsed: f32,
    pub police_tension: f32,
    /// `0..=1`: a witness calls the police at `1`.
    pub witness_alert: f32,
    pub last_seclusion: SeclusionStatus,
    pub stop_dwell_secs: f32,
    /// Continuous time stopped in a discreet spot before the service menu opens.
    pub secluded_dwell_secs: f32,
    pub auto_approach_cooldown: f32,
    /// Time something has stood against the passenger door, this boarding.
    pub door_blocked_secs: f32,
    pub services_completed_count: u8,
    pub total_cash_spent_session: i64,
    /// Anti double debit: set by a successful payment, cleared when that service ends.
    pub was_cash_deducted_for_current: bool,
    pub has_triggered_post_chat: bool,
    pub post_chat_reply: Option<ChatTone>,
    pub post_chat_selected: u8,
    pub has_warned_bad_spot: bool,
    pub has_warned_reckless_driving: bool,
    pub has_warned_shocking_scene: bool,
    pub has_warned_timeout: bool,
    pub has_warned_menu_idle: bool,
    pub menu_idle_secs: f32,
    pub reckless_grace_secs: f32,
    pub npc_out_of_vehicle_secs: f32,
    pub exit_leave_issued: bool,
    /// He was already driving when she had enough: no racing off until he has slowed down.
    left_rolling: bool,
    pub flee_issued: bool,
    pub parting: Parting,
    /// Time left for a hail from a moving car.
    hail_secs: f32,
    walks_away: bool,
}

impl Default for EncounterMachine {
    fn default() -> Self {
        Self {
            phase: EncounterPhase::Idle,
            selected_tier: ServiceTier::Standard,
            active_service: None,
            state_elapsed: 0.0,
            service_elapsed: 0.0,
            police_tension: 0.0,
            witness_alert: 0.0,
            last_seclusion: SeclusionStatus::OnMainRoad,
            stop_dwell_secs: 0.0,
            secluded_dwell_secs: 0.0,
            auto_approach_cooldown: 0.0,
            door_blocked_secs: 0.0,
            services_completed_count: 0,
            total_cash_spent_session: 0,
            was_cash_deducted_for_current: false,
            has_triggered_post_chat: false,
            post_chat_reply: None,
            post_chat_selected: 0,
            has_warned_bad_spot: false,
            has_warned_reckless_driving: false,
            has_warned_shocking_scene: false,
            has_warned_timeout: false,
            has_warned_menu_idle: false,
            menu_idle_secs: 0.0,
            reckless_grace_secs: 0.0,
            npc_out_of_vehicle_secs: 0.0,
            exit_leave_issued: false,
            left_rolling: false,
            flee_issued: false,
            parting: Parting::Friendly,
            hail_secs: 0.0,
            walks_away: false,
        }
    }
}

impl EncounterMachine {
    /// Arms a new street NPC: a fresh session (counters, flags) waiting for the player.
    pub fn arm_npc(&mut self) {
        *self = Self {
            phase: EncounterPhase::WaitingForHail,
            ..Self::default()
        };
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Starts the paid service. Refused (returns `false`) outside the menu or when this round
    /// was already paid, so a repeated `RequestPayment` can never debit twice.
    pub fn confirm_payment_succeeded(&mut self, tier: ServiceTier, amount: i64) -> bool {
        if self.phase != EncounterPhase::ServiceSelection || self.was_cash_deducted_for_current {
            return false;
        }
        self.phase = EncounterPhase::InService;
        self.active_service = Some(tier);
        self.state_elapsed = 0.0;
        self.service_elapsed = 0.0;
        self.was_cash_deducted_for_current = true;
        self.total_cash_spent_session += amount.max(0);
        true
    }

    fn enter(&mut self, phase: EncounterPhase) {
        self.phase = phase;
        self.state_elapsed = 0.0;
        if phase == EncounterPhase::WaitingForHail {
            self.has_warned_shocking_scene = false;
        }
        if phase == EncounterPhase::ServiceSelection {
            self.menu_idle_secs = 0.0;
            self.has_warned_menu_idle = false;
        }
        if phase == EncounterPhase::SeekingSeclusion {
            // The search time starts again, and its warning with it.
            self.has_warned_timeout = false;
            self.stop_dwell_secs = 0.0;
            self.secluded_dwell_secs = 0.0;
        }
        if matches!(phase, EncounterPhase::ExitingPostService | EncounterPhase::FleeingAbort) {
            self.exit_leave_issued = false;
            self.left_rolling = false;
            self.flee_issued = false;
            self.active_service = None;
        }
    }

    fn enter_service_selection(&mut self, mask: u8) {
        self.enter(EncounterPhase::ServiceSelection);
        self.selected_tier = if is_affordable(mask, ServiceTier::Standard) { ServiceTier::Standard } else { ServiceTier::Quick };
    }

    /// He called her from a moving car, and may still stop.
    pub fn remembers_hail(&self) -> bool {
        self.hail_secs > 0.0
    }

    /// Looking for a place, he stopped where it does not suit.
    pub fn offers_to_quit(&self, speed_mps: f32) -> bool {
        self.phase == EncounterPhase::SeekingSeclusion && speed_mps <= 1.2 && self.stop_dwell_secs >= QUIT_OFFER_SECS
    }

    fn give_up(&mut self, reason: GiveUpReason) -> MachineCommand {
        self.enter(EncounterPhase::ExitingPostService);
        self.parting = Parting::Cold;
        MachineCommand::GiveUp(reason)
    }

    /// Exits cleanly after `PaymentOutcome::InsufficientFunds` already played `InCarNoFunds`,
    /// avoiding a duplicate `GiveUp(NoFunds)` line on the next frame.
    pub fn exit_no_funds(&mut self) {
        self.enter(EncounterPhase::ExitingPostService);
        self.parting = Parting::Cold;
    }

    fn flee(&mut self, reason: AbortReason) -> MachineCommand {
        self.enter(EncounterPhase::FleeingAbort);
        self.walks_away = matches!(reason, AbortReason::PlayerArmed | AbortReason::PlayerInCombat);
        MachineCommand::AbortAndFlee(reason)
    }

    fn can_continue_session(&self, mask: u8, cfg: &Config) -> bool {
        self.services_completed_count < cfg.max_services_per_session && mask != 0
    }

    pub fn step(
        &mut self,
        snap: &EncounterSnapshot,
        trig: &FrameTriggers,
        zone: &ZoneDef,
        cfg: &Config,
    ) -> MachineCommand {
        if self.phase == EncounterPhase::Idle {
            return MachineCommand::None;
        }
        self.state_elapsed += snap.dt;
        self.last_seclusion = snap.seclusion;

        // Global AI safety aborts across all active phases
        if !snap.npc_alive {
            self.phase = EncounterPhase::Idle;
            return MachineCommand::FinishCleanly;
        }
        if !matches!(
            self.phase,
            EncounterPhase::WaitingForHail
                | EncounterPhase::FleeingAbort
                | EncounterPhase::ExitingPostService
        ) {
            // A blow first: the game makes her flee from it in the same frame.
            if snap.assaulted {
                return self.flee(AbortReason::Assaulted);
            }
            if snap.gunfire_or_explosion {
                let cmd = self.flee(AbortReason::Gunfire);
                self.walks_away = !snap.gunfire_close;
                return cmd;
            }
            if snap.intruder {
                return self.flee(AbortReason::Intruder);
            }
            if snap.vehicle_overturned {
                return self.flee(AbortReason::VehicleOverturned);
            }
            if snap.vehicle_disabled {
                return self.flee(AbortReason::VehicleDisabled);
            }
            if snap.vehicle_towed {
                return self.flee(AbortReason::VehicleTowed);
            }
            // Her events are blocked, so the game cannot make her run. Inside, she is safer.
            if snap.hostile_animal_near && !self.phase.is_in_car() {
                return self.flee(AbortReason::HostileAnimal);
            }
            if snap.wanted_level > 0 {
                return self.flee(AbortReason::Police);
            }
            if !snap.player_in_same_veh {
                // On foot before she got in: she just walks back to her corner.
                if matches!(
                    self.phase,
                    EncounterPhase::ApproachingVehicle | EncounterPhase::LeaningOnCar
                ) || (self.phase == EncounterPhase::BoardingVehicle && !snap.npc_in_player_veh)
                {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 6.0;
                    return MachineCommand::ReturnToStreet;
                }
                // Nothing going on between them, and nobody made him get out: she leaves on foot.
                if !snap.mugged
                    && matches!(
                        self.phase,
                        EncounterPhase::BoardingVehicle
                            | EncounterPhase::SeekingSeclusion
                            | EncounterPhase::ServiceSelection
                            | EncounterPhase::PostServiceChat
                    )
                {
                    self.enter(EncounterPhase::ExitingPostService);
                    self.parting = Parting::WalkedOff;
                    return MachineCommand::CancelCalmly;
                }
                return self.flee(AbortReason::PlayerLeftVehicle);
            }
            if snap.eligibility.armed_or_shooting {
                return self.flee(AbortReason::PlayerArmed);
            }
            if snap.eligibility.in_combat {
                return self.flee(AbortReason::PlayerInCombat);
            }
            // Not while she gets in or works: she has other things on her mind.
            if snap.shocking_event
                && !self.has_warned_shocking_scene
                && !matches!(self.phase, EncounterPhase::BoardingVehicle | EncounterPhase::InService)
            {
                self.has_warned_shocking_scene = true;
                return MachineCommand::Warn(WarnKind::ShockingScene);
            }
        }

        // She is no longer in the car during an in-car phase: end the encounter calmly.
        if self.phase.is_in_car() {
            if snap.npc_in_player_veh {
                self.npc_out_of_vehicle_secs = 0.0;
            } else {
                self.npc_out_of_vehicle_secs += snap.dt;
                if self.npc_out_of_vehicle_secs > NPC_OUT_GRACE_SECS {
                    self.npc_out_of_vehicle_secs = 0.0;
                    self.parting = Parting::WalkedOff;
                    self.enter(EncounterPhase::ExitingPostService);
                    self.exit_leave_issued = true; // already outside
                    return MachineCommand::CancelCalmly;
                }
            }
        }

        // Crash-like shocks / reckless speed with her on board: warn once, then leave after the grace.
        if self.phase.is_in_car() && !trig.cancel_pressed {
            self.reckless_grace_secs = (self.reckless_grace_secs - snap.dt).max(0.0);
            if snap.violent_shock || snap.reckless_driving {
                if !self.has_warned_reckless_driving {
                    self.has_warned_reckless_driving = true;
                    self.reckless_grace_secs = 3.0;
                    return MachineCommand::Warn(WarnKind::RecklessDriving);
                }
                if self.reckless_grace_secs <= 0.0 {
                    return self.flee(AbortReason::RecklessDriving);
                }
            }
        }

        // Realistic police patrol tension during exposed encounters (never while she is an accomplice).
        if cfg.police_mode == PoliceMode::Realistic
            && !snap.accomplice
            && matches!(
                self.phase,
                EncounterPhase::ServiceSelection
                    | EncounterPhase::InService
                    | EncounterPhase::PostServiceChat
            )
        {
            if snap.police_nearby && !snap.seclusion.is_secluded() {
                self.police_tension =
                    (self.police_tension + snap.dt * 0.22 * cfg.police_tension_rate).min(1.0);
                if self.police_tension >= 1.0 {
                    self.enter(EncounterPhase::FleeingAbort);
                    return MachineCommand::RaiseWantedByPolice;
                }
            } else {
                self.police_tension = (self.police_tension - snap.dt * 0.15).max(0.0);
            }
        } else {
            self.police_tension = 0.0;
        }

        // Watched for too long during a service: a witness calls the police.
        if cfg.police_mode == PoliceMode::Realistic
            && cfg.witness_reports
            && !snap.accomplice
            && self.phase == EncounterPhase::InService
            && snap.watched
        {
            // A whole service watched alarms as much as before the longer services (`witness_pace`).
            let pace = if snap.service_clock_running && snap.witness_pace.is_finite() { snap.witness_pace.max(0.0) } else { 1.0 };
            self.witness_alert = (self.witness_alert + snap.dt * pace / cfg.witness_report_secs).min(1.0);
            if self.witness_alert >= 1.0 {
                self.enter(EncounterPhase::FleeingAbort);
                return MachineCommand::RaiseWantedByPolice;
            }
        } else {
            self.witness_alert = (self.witness_alert - snap.dt * 0.05).max(0.0);
        }

        match self.phase {
            EncounterPhase::Idle => MachineCommand::None,

            EncounterPhase::WaitingForHail => {
                if self.auto_approach_cooldown > 0.0 {
                    self.auto_approach_cooldown = (self.auto_approach_cooldown - snap.dt).max(0.0);
                }
                let near = snap.dist_player_npc <= cfg.hail_distance;
                self.hail_secs = if snap.player_drives { (self.hail_secs - snap.dt).max(0.0) } else { 0.0 };
                if near && snap.player_drives && (trig.hail_pressed || (self.hail_secs > 0.0 && snap.eligibility.speed_mps <= STOPPED_MPS)) {
                    self.hail_secs = 0.0;
                    match check_hail_eligibility(&snap.eligibility, zone, cfg) {
                        Ok(()) if snap.blacklisted || snap.offended || snap.had_enough => {
                            return if snap.mugged || snap.npc_refusal_cooldown > 0.0 {
                                MachineCommand::None
                            } else {
                                let reason = if snap.blacklisted {
                                    RefusalReason::BadReputation
                                } else if snap.had_enough {
                                    RefusalReason::HadEnough
                                } else {
                                    RefusalReason::BadReputation
                                };
                                MachineCommand::ShowRefusal(reason)
                            };
                        }
                        Ok(()) => {
                            self.enter(EncounterPhase::ApproachingVehicle);
                            self.stop_dwell_secs = 0.0;
                            return MachineCommand::BeginApproach;
                        }
                        Err(RefusalReason::NotStopped) => self.hail_secs = HAIL_MEMORY_SECS,
                        // Same NPC refused recently: she ignores the honk (no line spam). So she does while he is mugged.
                        Err(_) if snap.mugged || snap.npc_refusal_cooldown > 0.0 => return MachineCommand::None,
                        Err(reason) => return MachineCommand::ShowRefusal(reason),
                    }
                }
                // Automatic approach when player pulls over & stops near her in an eligible car
                let auto_range = cfg.hail_distance.min(10.5);
                if !snap.blacklisted
                    && !snap.offended
                    && !snap.had_enough
                    && !snap.waits_for_a_call
                    && self.auto_approach_cooldown <= 0.0
                    && !snap.other_just_left
                    && snap.npc_refusal_cooldown <= 0.0
                    && snap.dist_player_npc <= auto_range
                    && check_hail_eligibility(&snap.eligibility, zone, cfg).is_ok()
                {
                    self.stop_dwell_secs += snap.dt;
                    if self.stop_dwell_secs >= 0.9 {
                        self.enter(EncounterPhase::ApproachingVehicle);
                        self.stop_dwell_secs = 0.0;
                        return MachineCommand::BeginApproach;
                    }
                } else {
                    self.stop_dwell_secs = 0.0;
                }
                MachineCommand::None
            }

            EncounterPhase::ApproachingVehicle => {
                if trig.cancel_pressed || snap.veh_speed_mps > 3.5 || snap.dist_player_npc > 28.0 || !snap.eligibility.passenger_seat_free {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 5.0;
                    return MachineCommand::ReturnToStreet;
                }
                let at_door = snap.dist_player_npc <= 0.58
                    || (self.state_elapsed > 7.5 && snap.dist_player_npc <= 1.25);
                if at_door && snap.npc_door_dz < 2.0 && snap.veh_speed_mps <= 2.0 {
                    self.enter(EncounterPhase::LeaningOnCar);
                    return MachineCommand::BeginCarLean;
                }
                if self.state_elapsed > 18.0 {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 4.0;
                    return MachineCommand::ReturnToStreet;
                }
                MachineCommand::None
            }

            EncounterPhase::LeaningOnCar => {
                if snap.veh_speed_mps > 5.5 {
                    return self.flee(AbortReason::AbruptDrive);
                }
                if trig.cancel_pressed
                    || snap.veh_speed_mps > 2.0
                    || snap.dist_player_npc > 6.5
                    || !snap.eligibility.passenger_seat_free
                    || self.state_elapsed > 28.0
                {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 6.0;
                    return MachineCommand::ReturnToStreet;
                }
                if trig.hail_pressed || trig.menu_confirm {
                    self.enter(EncounterPhase::BoardingVehicle);
                    self.door_blocked_secs = 0.0;
                    return MachineCommand::BeginBoarding;
                }
                MachineCommand::None
            }

            EncounterPhase::BoardingVehicle => {
                // The player changed his mind before she sat down: no fright, she walks back.
                if trig.cancel_pressed {
                    if snap.npc_in_player_veh {
                        self.enter(EncounterPhase::ExitingPostService);
                        return MachineCommand::CancelCalmly;
                    }
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 6.0;
                    return MachineCommand::ReturnToStreet;
                }
                // In front of the hood the car must not move at all: she jumps aside.
                if snap.veh_speed_mps > 3.5
                    || (snap.npc_crossing_vehicle_path && snap.veh_speed_mps > 1.0)
                {
                    return self.flee(AbortReason::AbruptDrive);
                }
                if snap.npc_in_player_veh {
                    self.enter(EncounterPhase::SeekingSeclusion);
                    return MachineCommand::None;
                }
                if !snap.eligibility.passenger_seat_free {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 5.0;
                    return MachineCommand::ReturnToStreet;
                }
                // She cannot get in: she says so and walks back, unpaid.
                self.door_blocked_secs = if snap.passenger_door_blocked { self.door_blocked_secs + snap.dt } else { 0.0 };
                if self.door_blocked_secs >= DOOR_BLOCKED_SECS || self.state_elapsed > BOARDING_SECS + snap.boarding_timeout_bonus {
                    self.enter(EncounterPhase::WaitingForHail);
                    self.auto_approach_cooldown = 5.0;
                    return MachineCommand::ReturnToStreet;
                }
                MachineCommand::None
            }

            EncounterPhase::SeekingSeclusion => {
                // Mugged, as in the menu: nothing is said or cancelled, the wait does not count.
                if snap.attacked {
                    self.state_elapsed -= snap.dt;
                    return MachineCommand::None;
                }
                if trig.cancel_pressed {
                    self.enter(EncounterPhase::ExitingPostService);
                    self.left_rolling = snap.veh_speed_mps > RACES_OFF_MPS;
                    return MachineCommand::CancelCalmly;
                }
                if self.state_elapsed >= cfg.find_spot_timeout_secs {
                    let given_up = self.give_up(GiveUpReason::Impatient);
                    self.left_rolling = snap.veh_speed_mps > RACES_OFF_MPS;
                    return given_up;
                }
                if self.state_elapsed >= cfg.find_spot_timeout_secs * 0.66 && !self.has_warned_timeout {
                    self.has_warned_timeout = true;
                    return MachineCommand::Warn(WarnKind::Impatient);
                }
                if snap.veh_speed_mps <= 1.2 {
                    if snap.seclusion.is_secluded() {
                        self.stop_dwell_secs = 0.0;
                        self.secluded_dwell_secs += snap.dt;
                        if self.secluded_dwell_secs >= SECLUDED_DWELL_SECS {
                            self.secluded_dwell_secs = 0.0;
                            self.enter_service_selection(snap.affordable_mask);
                        }
                        return MachineCommand::None;
                    }
                    self.secluded_dwell_secs = 0.0;
                    self.stop_dwell_secs += snap.dt;
                    if self.stop_dwell_secs > 1.5
                        && !self.has_warned_bad_spot
                        && snap.seclusion != SeclusionStatus::PoliceNearby
                    {
                        self.has_warned_bad_spot = true;
                        return MachineCommand::Warn(WarnKind::BadSpot);
                    }
                } else if snap.veh_speed_mps > 3.0 {
                    // Moving again: a new stop may warn again.
                    self.stop_dwell_secs = 0.0;
                    self.secluded_dwell_secs = 0.0;
                    self.has_warned_bad_spot = false;
                } else {
                    self.secluded_dwell_secs = 0.0;
                }
                MachineCommand::None
            }

            EncounterPhase::ServiceSelection => {
                if snap.veh_speed_mps > 2.2 {
                    // Player drove away to reposition
                    self.enter(EncounterPhase::SeekingSeclusion);
                    return MachineCommand::None;
                }
                if snap.attacked {
                    self.state_elapsed -= snap.dt;
                    return MachineCommand::None;
                }
                let mask = snap.affordable_mask;
                // Declining wins over any other press.
                if trig.cancel_pressed {
                    self.enter(EncounterPhase::ExitingPostService);
                    return MachineCommand::CancelCalmly;
                }
                // With a patrol around she takes no money, and does not blame him for waiting or lack of cash.
                let patrol = snap.police_nearby && cfg.police_mode != PoliceMode::Off;
                if mask == 0 {
                    if patrol {
                        return MachineCommand::None;
                    }
                    if self.state_elapsed >= NO_FUNDS_MENU_MAX_SECS
                        || (self.state_elapsed >= NO_FUNDS_MENU_SECS && !snap.dialogue_busy)
                    {
                        return self.give_up(GiveUpReason::NoFunds);
                    }
                    return MachineCommand::None;
                }
                if trig.quick_slot.is_some() {
                    self.menu_idle_secs = 0.0;
                    self.has_warned_menu_idle = false;
                } else if !patrol {
                    self.menu_idle_secs += snap.dt;
                }
                if !patrol
                    && !self.was_cash_deducted_for_current
                    && let Some(slot) = trig.quick_slot
                    && is_affordable(mask, slot)
                {
                    self.selected_tier = slot;
                    return MachineCommand::RequestPayment(slot);
                }
                if self.menu_idle_secs >= cfg.menu_idle_timeout_secs {
                    return self.give_up(GiveUpReason::MenuIdle);
                }
                if self.menu_idle_secs >= cfg.menu_idle_timeout_secs * 0.66 && !self.has_warned_menu_idle {
                    self.has_warned_menu_idle = true;
                    return MachineCommand::Warn(WarnKind::MenuIdle);
                }
                MachineCommand::None
            }

            EncounterPhase::InService => {
                let tier = self.active_service.unwrap_or(ServiceTier::Standard);
                if trig.cancel_pressed {
                    self.enter(EncounterPhase::ExitingPostService);
                    self.was_cash_deducted_for_current = false;
                    return MachineCommand::CancelCalmly;
                }
                if snap.veh_speed_mps > 1.8 {
                    self.was_cash_deducted_for_current = false;
                    return self.flee(AbortReason::AbruptDrive);
                }
                if snap.service_clock_running {
                    self.service_elapsed += snap.dt;
                }
                let effective_dur = if snap.service_duration_secs > 1.0 {
                    snap.service_duration_secs
                } else {
                    tier.duration_secs()
                };
                if self.service_elapsed >= effective_dur {
                    self.services_completed_count = self.services_completed_count.saturating_add(1);
                    self.was_cash_deducted_for_current = false;
                    self.active_service = None;
                    if !self.can_continue_session(snap.affordable_mask, cfg) {
                        self.enter(EncounterPhase::ExitingPostService);
                        return MachineCommand::ServiceRoundDone { tier, final_round: true };
                    }
                    if !self.has_triggered_post_chat && snap.post_chat_roll < cfg.post_chat_probability {
                        self.has_triggered_post_chat = true;
                        self.post_chat_reply = None;
                        self.post_chat_selected = 0;
                        self.enter(EncounterPhase::PostServiceChat);
                    } else {
                        self.enter_service_selection(snap.affordable_mask);
                    }
                    return MachineCommand::ServiceRoundDone { tier, final_round: false };
                }
                MachineCommand::None
            }

            EncounterPhase::PostServiceChat => {
                if snap.veh_speed_mps > 2.2 {
                    // Mocked, she leaves all the same.
                    if self.post_chat_reply == Some(ChatTone::Sarcasm) {
                        self.enter(EncounterPhase::ExitingPostService);
                        self.left_rolling = snap.veh_speed_mps > RACES_OFF_MPS;
                        return MachineCommand::Farewell;
                    }
                    self.enter(EncounterPhase::SeekingSeclusion);
                    return MachineCommand::None;
                }
                if snap.attacked {
                    self.state_elapsed -= snap.dt;
                    return MachineCommand::None;
                }
                let resolved = match self.post_chat_reply {
                    None => {
                        if trig.cancel_pressed {
                            // 2-option menu: Cancel/Sarcasm plays a sarcastic reply then exits cleanly.
                            self.post_chat_reply = Some(ChatTone::Sarcasm);
                            self.parting = Parting::Cold;
                            self.state_elapsed = 0.0;
                            return MachineCommand::PostChatReply(ChatTone::Sarcasm);
                        }
                        let chosen = match trig.quick_slot {
                            Some(ServiceTier::Quick) => Some(ChatTone::Sympathy),
                            Some(ServiceTier::Standard) => Some(ChatTone::Sarcasm),
                            None if trig.menu_confirm => Some(ChatTone::Sympathy),
                            _ => None,
                        };
                        if let Some(tone) = chosen {
                            self.post_chat_reply = Some(tone);
                            if tone == ChatTone::Sarcasm {
                                self.parting = Parting::Cold;
                            }
                            self.state_elapsed = 0.0;
                            return MachineCommand::PostChatReply(tone);
                        }
                        // No answer in time: the chat fades out neutrally.
                        (self.state_elapsed >= cfg.post_chat_reply_timeout).then_some(None)
                    }
                    Some(ChatTone::Sarcasm) if trig.cancel_pressed => {
                        // Pressing Cancel again while the sarcastic reply plays exits immediately.
                        Some(Some(ChatTone::Sarcasm))
                    }
                    // His line, then her answer, are both heard before the menu or the goodbye.
                    Some(tone) => (self.state_elapsed >= POST_CHAT_REPLY_MAX_SECS
                        || (self.state_elapsed >= POST_CHAT_REPLY_SECS && !snap.dialogue_busy))
                        .then_some(Some(tone)),
                };
                match resolved {
                    Some(tone) => {
                        if matches!(tone, Some(ChatTone::Sarcasm))
                            || !self.can_continue_session(snap.affordable_mask, cfg)
                        {
                            self.enter(EncounterPhase::ExitingPostService);
                            MachineCommand::Farewell
                        } else {
                            self.enter_service_selection(snap.affordable_mask);
                            MachineCommand::None
                        }
                    }
                    None => MachineCommand::None,
                }
            }

            EncounterPhase::ExitingPostService => {
                // On her way out the worst still makes her run.
                if !snap.accomplice {
                    if snap.assaulted {
                        return self.flee(AbortReason::Assaulted);
                    }
                    if snap.gunfire_or_explosion && snap.gunfire_close {
                        return self.flee(AbortReason::Gunfire);
                    }
                    if snap.eligibility.armed_or_shooting {
                        return self.flee(AbortReason::PlayerArmed);
                    }
                }
                self.left_rolling &= snap.veh_speed_mps > RACES_OFF_MPS;
                if snap.npc_in_player_veh && !snap.accomplice {
                    let worst = [
                        (snap.vehicle_overturned, AbortReason::VehicleOverturned),
                        (snap.vehicle_disabled, AbortReason::VehicleDisabled),
                        (snap.vehicle_towed, AbortReason::VehicleTowed),
                        (snap.wanted_level > 0, AbortReason::Police),
                        (snap.veh_speed_mps > RACES_OFF_MPS && !self.left_rolling, AbortReason::AbruptDrive),
                    ];
                    if let Some(&(_, why)) = worst.iter().find(|w| w.0) {
                        return self.flee(why);
                    }
                }
                // She sits back first (`prop_to_sit`), then gets out.
                if snap.cabin_scene_busy {
                    self.state_elapsed = 0.0;
                    return MachineCommand::None;
                }
                if !self.exit_leave_issued {
                    self.exit_leave_issued = true;
                    if snap.npc_in_player_veh {
                        return MachineCommand::LeaveVehicle { flee: false };
                    }
                }
                if !snap.npc_in_player_veh || self.state_elapsed > 6.5 {
                    self.phase = EncounterPhase::Idle;
                    return MachineCommand::FinishCleanly;
                }
                MachineCommand::None
            }

            EncounterPhase::FleeingAbort => {
                // Hit while she walks away: now she runs.
                if snap.assaulted && !snap.accomplice && self.walks_away {
                    (self.walks_away, self.flee_issued) = (false, false);
                    return MachineCommand::AbortAndFlee(AbortReason::Assaulted);
                }
                // Aborted from the menu scene: she sits back (0.7 s) before bailing out, unless a thief does it for her or she cannot yet.
                if snap.cabin_scene_busy || snap.pulled_out && snap.npc_in_player_veh && !self.exit_leave_issued {
                    self.state_elapsed = 0.0;
                    return MachineCommand::None;
                }
                if !self.exit_leave_issued {
                    self.exit_leave_issued = true;
                    if snap.npc_in_player_veh {
                        return MachineCommand::LeaveVehicle { flee: !self.walks_away };
                    }
                }
                if !self.flee_issued && !snap.npc_in_player_veh {
                    self.flee_issued = true;
                    return MachineCommand::StartFlee { run: !self.walks_away };
                }
                if (self.flee_issued && self.state_elapsed > 2.5) || self.state_elapsed > 6.0 {
                    self.phase = EncounterPhase::Idle;
                    return MachineCommand::FinishCleanly;
                }
                MachineCommand::None
            }
        }
    }
}

// ============================================================================
// Cabin suspension rhythm (pure helpers)
// ============================================================================

/// Per-tier suspension amplitude (`Quick` light, `Standard` / `Deluxe` stronger).
pub const fn suspension_amplitude(tier: ServiceTier) -> f32 {
    match tier {
        ServiceTier::Quick => 0.45,
        ServiceTier::Standard => 0.80,
        ServiceTier::Deluxe => 1.00,
    }
}

/// Rhythm frequency (Hz) per tier.
pub const fn suspension_frequency(tier: ServiceTier) -> f32 {
    match tier {
        ServiceTier::Quick => 1.6,
        _ => 1.9,
    }
}

/// Sign of the impulse to apply when `sin(2 pi f t)` crosses zero between `t_prev` and `t_now`
/// (two symmetric pulses per cycle, frame-rate independent, zero net vertical push).
pub fn suspension_pulse(t_prev: f32, t_now: f32, freq_hz: f32) -> Option<f32> {
    if t_now.partial_cmp(&t_prev) != Some(std::cmp::Ordering::Greater) || freq_hz <= 0.0 {
        return None;
    }
    let half_prev = (t_prev * freq_hz * 2.0).floor() as i64;
    let half_now = (t_now * freq_hz * 2.0).floor() as i64;
    (half_now > half_prev).then(|| if half_now % 2 == 0 { 1.0 } else { -1.0 })
}

// ============================================================================
// Live World Adapter (HUD prompts, controls, vehicle/NPC actions)
// ============================================================================

/// Default fallback offset on the vehicle's right/passenger side when model bounds are unavailable.
pub const PASSENGER_DOOR_OFFSET: Vec3 = Vec3::new(1.06, 0.16, 0.0);

/// Pure side-selection policy: picks left (driver) or right (passenger) front window so the NPC
/// approaches from the curb/sidewalk side rather than stepping into active road traffic, breaking
/// ties in favour of whichever side is closer to her.
pub fn choose_window_side(
    npc_dist_left: f32,
    npc_dist_right: f32,
    left_on_road: bool,
    right_on_road: bool,
    left_safe_sidewalk: bool,
    right_safe_sidewalk: bool,
) -> WindowSide {
    let score = |on_road: bool, safe_sidewalk: bool| -> i32 {
        i32::from(safe_sidewalk) * 2 + i32::from(!on_road)
    };
    let ls = score(left_on_road, left_safe_sidewalk);
    let rs = score(right_on_road, right_safe_sidewalk);
    if ls != rs {
        return if ls > rs { WindowSide::Left } else { WindowSide::Right };
    }
    if npc_dist_left + 0.15 < npc_dist_right {
        WindowSide::Left
    } else {
        WindowSide::Right
    }
}

/// Computes an adaptive front-window local `(x, y, 0.0)` offset for `side` (mirrored on X)
/// from vehicle model bounds (`half_width`, `roof_height`) and optional `window_lf`/`window_rf`
/// or `seat_*`/`door_*` local Y coordinate. Keeps coupes, sedans, supercars, and SUVs aligned
/// so forearms rest on the window sill without body-panel clipping.
pub fn compute_adaptive_door_offset_for_side(
    side: WindowSide,
    half_width: f32,
    roof_height: f32,
    bone_y: Option<f32>,
) -> Vec3 {
    let hw = half_width.clamp(0.75, 1.55);
    // Low sports cars/coupes (~0.65-0.95 m top above center) hug closely; taller SUVs/vans need a
    // tiny extra clearance so the torso/hip doesn't clip into the steeper door panel.
    let height_extra = ((roof_height - 0.85) * 0.10).clamp(0.0, 0.14);
    let abs_x = (hw + 0.08 + height_extra).clamp(0.92, 1.72);
    let y = bone_y.unwrap_or(0.16).clamp(-0.65, 0.85);
    Vec3::new(side.sign_x() * abs_x, y, 0.0)
}

thread_local! {
    /// Small cache for static vehicle window offsets `(base, veh, side) -> Vec3` (live game only).
    static WINDOW_OFFSET_CACHE: RefCell<[(usize, Entity, WindowSide, Vec3); 4]> = const {
        RefCell::new([
            (0, Entity::NONE, WindowSide::Right, Vec3::new(0.0, 0.0, 0.0)),
            (0, Entity::NONE, WindowSide::Right, Vec3::new(0.0, 0.0, 0.0)),
            (0, Entity::NONE, WindowSide::Right, Vec3::new(0.0, 0.0, 0.0)),
            (0, Entity::NONE, WindowSide::Right, Vec3::new(0.0, 0.0, 0.0)),
        ])
    };
}

/// Queries live vehicle dimensions + front window/seat/door bones (`window_lf`/`window_rf`
/// first, verified on `buffalo6.zft`) to place the NPC flush against the chosen front window.
pub fn compute_window_door_offset(rt: &NativeRuntime, veh: Entity, side: WindowSide) -> Vec3 {
    if !veh.is_valid() || !rt.does_entity_exist(veh) {
        return Vec3::new(side.sign_x() * PASSENGER_DOOR_OFFSET.x, PASSENGER_DOOR_OFFSET.y, 0.0);
    }
    let base = rt.base();
    if base != 0
        && let Some(hit) = WINDOW_OFFSET_CACHE.with(|c| {
            c.borrow()
                .iter()
                .find(|&&(b, v, s, _)| b == base && v == veh && s == side)
                .map(|&(_, _, _, off)| off)
        })
    {
        return hit;
    }
    let model = rt.get_entity_model_key(veh);
    let Some((_, max_d)) = rt.get_model_dimensions(model) else {
        return Vec3::new(side.sign_x() * PASSENGER_DOOR_OFFSET.x, PASSENGER_DOOR_OFFSET.y, 0.0);
    };
    let veh_pos = rt.get_entity_coords(veh);
    let fwd_w = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(0.0, 1.0, 0.0));
    let fx = fwd_w.x - veh_pos.x;
    let fy = fwd_w.y - veh_pos.y;
    let fz = fwd_w.z - veh_pos.z;

    let mut bone_y: Option<f32> = None;
    for &bone_name in side.bone_candidates() {
        let idx = rt.get_entity_bone_index_by_name(veh, bone_name);
        if idx > 0 {
            let bp = rt.get_world_position_of_entity_bone(veh, idx);
            if bp.is_finite_valid() && bp.dist(veh_pos) < 3.5 {
                let ly = (bp.x - veh_pos.x) * fx + (bp.y - veh_pos.y) * fy + (bp.z - veh_pos.z) * fz;
                // `door_dside_f` / `door_pside_f` pivot at the front A-pillar hinge, so shift back ~0.55 m.
                bone_y = Some(if bone_name.starts_with("door_") { ly - 0.55 } else { ly });
                break;
            }
        }
    }
    let out = compute_adaptive_door_offset_for_side(side, max_d.x, max_d.z, bone_y);
    if base != 0 {
        WINDOW_OFFSET_CACHE.with(|c| {
            let mut arr = c.borrow_mut();
            arr.rotate_right(1);
            arr[0] = (base, veh, side, out);
        });
    }
    out
}

/// Evaluates left vs right front window positions against NPC distance, road surface, and nearby
/// sidewalk safety (`GET_SAFE_COORD_FOR_PED(pos, on_pavement=true)`) so she leans from the curb side.
pub fn pick_best_window_side(rt: &NativeRuntime, veh: Entity, npc_ped: Entity) -> WindowSide {
    if !veh.is_valid() || !rt.does_entity_exist(veh) || !npc_ped.is_valid() {
        return WindowSide::Right;
    }
    let npc_pos = rt.get_entity_coords(npc_ped);
    let left_off = compute_window_door_offset(rt, veh, WindowSide::Left);
    let right_off = compute_window_door_offset(rt, veh, WindowSide::Right);
    let left_world = rt.get_offset_from_entity_in_world_coords(veh, left_off);
    let right_world = rt.get_offset_from_entity_in_world_coords(veh, right_off);
    let dist_l = npc_pos.dist_2d(left_world);
    let dist_r = npc_pos.dist_2d(right_world);
    let left_on_road = rt.is_point_on_road(left_world, veh);
    let right_on_road = rt.is_point_on_road(right_world, veh);
    let left_safe = rt
        .get_safe_coord_for_ped(left_world, true)
        .is_some_and(|p| p.dist_2d(left_world) <= 2.4);
    let right_safe = rt
        .get_safe_coord_for_ped(right_world, true)
        .is_some_and(|p| p.dist_2d(right_world) <= 2.4);
    choose_window_side(dist_l, dist_r, left_on_road, right_on_road, left_safe, right_safe)
}

pub struct InteractionController {
    pub machine: EncounterMachine,
    pub player_veh: Entity,
    pub veh_tier: VehicleTier,
    pub active_window_side: WindowSide,
    pub quotes: [ServiceQuote; 3],
    pub cached_cash: Option<i64>,
    world_scan_timer: f32,
    cached_seclusion: SeclusionStatus,
    cached_police_nearby: bool,
    cached_police_ped_addr: Option<usize>,
    gunfire_timer: f32,
    cached_gunfire: bool,
    cached_gunfire_close: bool,
    /// Vehicle positions of the previous scan (pool address, position) for moving-traffic counts.
    last_vehicle_positions: Vec<(usize, Vec3)>,
    last_speed_mps: f32,
    /// Since the car last stood still.
    since_stopped: f32,
    /// "Quit" is on screen while he looks for a place: only then does its button count.
    pub quit_shown: bool,
    horn_cooldown: f32,
    cached_shocking: bool,
    /// Rear occupants when she got in (a later newcomer is an intruder).
    cabin_baseline: Option<Vec<Entity>>,
    /// Normalized body health of the previous in-car frame (impact detection).
    last_body_norm: Option<f32>,
    animal_scan_timer: f32,
    cached_animal: bool,
    pub los: LineOfSight,
    /// Seconds the police stays "near" after it last saw the car.
    police_hold: f32,
    /// Hits she receives, from the moment she leaves her spot.
    pub damage: DamageWatch,
    /// Seconds since the car was last hit with her on board.
    since_impact: f32,
    /// A first vehicle scan exists to compare with (else moving traffic reads as zero).
    traffic_baseline: bool,
    last_scan_log: (SeclusionStatus, usize, bool),
    /// Known-client discount applied to every quote.
    pub price_factor: f32,
}

/// Keyboard keys `poll_triggers` reads (kept in sync while no NPC is engaged).
pub fn tracked_keys(cfg: &Config) -> [u8; 5] {
    [
        cfg.hail_key_vk,
        cfg.horn_key_vk,
        cfg.cancel_key_vk,
        0x0D, // Enter
        0x10, // Shift
    ]
}

/// A patrol that passes behind a wall is not forgotten at once.
const POLICE_HOLD_SECS: f32 = 2.5;
/// Stopped & continuously secluded this long (s) before offering services.
const SECLUDED_DWELL_SECS: f32 = 1.2;
/// Witness range (m): closed car, and convertible (`IS_VEHICLE_A_CONVERTIBLE`; no native tells the roof state).
const WITNESS_RADIUS_M: f32 = 26.0;
const WITNESS_RADIUS_CONVERTIBLE_M: f32 = 32.0;
/// Close bystander distance (m): counts as a witness with LOS even if facing away.
const CLOSE_WITNESS_M: f32 = 10.0;

/// Crash-like deceleration (m/s lost between two frames).
const SHOCK_SPEED_DROP_MPS: f32 = 6.0;
/// The car counts as driving above this (m/s).
const DRIVING_SPEED_MPS: f32 = 1.2;
/// Speed above which driving with her on board is reckless (~120 km/h).
const RECKLESS_SPEED_MPS: f32 = 33.0;
/// Normalized body health lost between two frames that counts as a violent impact
/// (rammed while parked, road rage). Heuristic, not calibrated live.
const IMPACT_BODY_DROP: f32 = 0.04;
/// Smaller body-health drop that counts as a light / medium bump (heuristic, not calibrated live).
const IMPACT_LIGHT_DROP: f32 = 0.005;

/// Body health on the normalized `0..=1` scale (legacy `0..=1000` values above 1.5).
fn normalized_health(h: f32) -> f32 {
    if h > 1.5 { h / 1000.0 } else { h }
}

impl InteractionController {
    pub fn new() -> Self {
        Self {
            machine: EncounterMachine::default(),
            player_veh: Entity::NONE,
            veh_tier: VehicleTier::Standard,
            active_window_side: WindowSide::Right,
            quotes: build_menu_quotes(ZoneTier::NightlifeMid, VehicleTier::Standard, 1.0),
            cached_cash: None,
            world_scan_timer: 0.0,
            cached_seclusion: SeclusionStatus::OnMainRoad,
            cached_police_nearby: false,
            cached_police_ped_addr: None,
            gunfire_timer: 0.0,
            cached_gunfire: false,
            cached_gunfire_close: false,
            last_vehicle_positions: Vec::new(),
            last_speed_mps: 0.0,
            since_stopped: f32::INFINITY,
            quit_shown: false,
            horn_cooldown: 0.0,
            cached_shocking: false,
            cabin_baseline: None,
            last_body_norm: None,
            animal_scan_timer: 0.0,
            cached_animal: false,
            los: LineOfSight::default(),
            police_hold: 0.0,
            damage: DamageWatch::default(),
            since_impact: f32::INFINITY,
            traffic_baseline: false,
            last_scan_log: (SeclusionStatus::OnMainRoad, 0, false),
            price_factor: 1.0,
        }
    }

    /// Only the services the menu offers (`MENU_TIER_COUNT`) count.
    pub fn affordable_mask(&self) -> u8 {
        affordable_mask(&self.quotes, self.cached_cash) & ((1 << crate::economy::MENU_TIER_COUNT) - 1)
    }

    pub fn poll_triggers(
        &mut self,
        rt: &NativeRuntime,
        cfg: &Config,
        input: &mut LocalInputTracker,
        spare_keys: bool,
        dt: f32,
    ) -> FrameTriggers {
        let phase = self.machine.phase;
        let mut t = FrameTriggers::default();
        // Each VK is read once per frame (`LocalInputTracker` caches the edge).
        let hail_key = input.key_just_pressed(cfg.hail_key_vk);
        let horn_key = input.key_just_pressed(cfg.horn_key_vk);
        let enter_key = input.key_just_pressed(0x0D);
        // Do NOT bind VK_ESCAPE (0x1B) to cancel: Esc opens the game's pause menu/map.
        let cancel_key = input.key_just_pressed(cfg.cancel_key_vk);
        let reads_actions = PromptController::reads_actions(rt, cfg);
        let pressed = |action: u32| reads_actions && action != 0 && rt.is_control_just_pressed(action);

        self.horn_cooldown = (self.horn_cooldown - dt).max(0.0);
        // The player's own horn; `horn_key` only stands in for it.
        let horn = if reads_actions && cfg.pad_horn_hash != 0 { pressed(cfg.pad_horn_hash) } else { horn_key };
        t.hail_pressed = hail_key || self.horn(horn, cfg);
        match phase {
            EncounterPhase::LeaningOnCar => {
                t.menu_confirm = hail_key || pressed(cfg.pad_accept_hash) || (spare_keys && enter_key);
                t.cancel_pressed = pressed(cfg.pad_cancel_hash);
            }
            EncounterPhase::ServiceSelection => {
                t.quick_slot = single_service(
                    [cfg.pad_accept_hash, cfg.menu_standard_hash, cfg.menu_deluxe_hash].map(pressed),
                    self.affordable_mask(),
                );
                // Enter takes the first service he can pay for.
                if spare_keys && enter_key && t.quick_slot.is_none() {
                    let mask = self.affordable_mask();
                    t.quick_slot = (0..crate::economy::MENU_TIER_COUNT).find(|i| mask & (1 << i) != 0).map(ServiceTier::from_index);
                }
                t.cancel_pressed = pressed(cfg.pad_cancel_hash);
            }
            EncounterPhase::PostServiceChat => {
                t.menu_confirm = spare_keys && enter_key;
                t.quick_slot = pressed(cfg.pad_accept_hash).then_some(ServiceTier::Quick);
                t.cancel_pressed = pressed(cfg.pad_cancel_hash);
            }
            EncounterPhase::InService => t.cancel_pressed = pressed(cfg.pad_cancel_hash),
            // Often no prompt on screen: the key counts too.
            EncounterPhase::SeekingSeclusion => {
                t.cancel_pressed = cancel_key || (self.quit_shown && pressed(cfg.pad_cancel_hash));
            }
            _ => t.cancel_pressed = cancel_key,
        }
        t.cancel_pressed |= spare_keys && cancel_key;
        t
    }

    /// A honk, from the key, the pad or the prompt: another one within `horn_debounce_secs` does not count.
    pub fn horn(&mut self, pressed: bool, cfg: &Config) -> bool {
        let counts = pressed && self.horn_cooldown <= 0.0;
        if counts {
            self.horn_cooldown = cfg.horn_debounce_secs;
        }
        counts
    }

    fn poll_gunfire(&mut self, rt: &NativeRuntime, player_pos: Vec3) {
        self.cached_gunfire = rt.is_gunfire_near(player_pos, 45.0);
        self.cached_gunfire_close = self.cached_gunfire && rt.is_gunfire_near(player_pos, GUNFIRE_CLOSE_M);
    }

    pub fn sample_snapshot(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        dt: f32,
        cfg: &Config,
    ) -> EncounterSnapshot {
        let phase = self.machine.phase;
        let player_pos = rt.get_entity_coords(player_ped);
        let npc_alive = rt.does_entity_exist(npc_ped) && !rt.is_entity_dead(npc_ped);
        let npc_pos = if npc_alive {
            rt.get_entity_coords(npc_ped)
        } else {
            Vec3::default()
        };
        let dist_player_npc = if npc_alive {
            player_pos.dist(npc_pos)
        } else {
            9999.0
        };

        let in_veh = rt.is_ped_in_any_vehicle(player_ped);
        let veh = if in_veh {
            rt.get_vehicle_ped_is_using(player_ped)
        } else {
            Entity::NONE
        };
        let player_in_same_veh = if self.player_veh.is_valid() {
            in_veh && veh == self.player_veh
        } else {
            in_veh && veh.is_valid()
        };

        let veh_model = if veh.is_valid() {
            rt.get_entity_model_key(veh)
        } else {
            0
        };
        let vehicle_tier = classify_vehicle_model(veh_model);
        let veh_speed_mps = if veh.is_valid() {
            rt.get_entity_speed(veh)
        } else {
            0.0
        };
        // Out of hail range nothing below is used: the car is only looked into once she can be hailed.
        let probe = phase != EncounterPhase::WaitingForHail || dist_player_npc <= cfg.hail_distance;
        let looked_into = probe && veh.is_valid();
        let driveable = looked_into && rt.is_vehicle_driveable(veh);
        let max_pass = if looked_into {
            rt.get_vehicle_max_passengers(veh)
        } else {
            0
        };
        // She stays in the car she got into when he leaves it: she has to be told to get out of that one.
        let (her_veh, there) = if self.player_veh.is_valid() {
            (self.player_veh, rt.does_entity_exist(self.player_veh))
        } else {
            (veh, looked_into)
        };
        // Query passenger seats `0..seat_count` once and reuse across `npc_in_player_veh`,
        // `rear_seats_occupied`, and `intruder` checks (zero heap allocation).
        let seat_count = if looked_into { max_pass.clamp(0, 6) as usize } else { 0 };
        let mut seat_peds = [Entity::NONE; 6];
        for (seat, slot) in seat_peds.iter_mut().enumerate().take(seat_count) {
            *slot = rt.get_ped_in_vehicle_seat(veh, seat as i32);
        }
        let her_seat0 = if her_veh == veh && seat_count > 0 {
            seat_peds[0]
        } else if there {
            rt.get_ped_in_vehicle_seat(her_veh, 0)
        } else {
            Entity::NONE
        };
        let npc_in_player_veh = npc_alive
            && there
            && (rt.is_ped_sitting_in_vehicle(npc_ped, her_veh)
                || rt.is_ped_in_vehicle(npc_ped, her_veh)
                || her_seat0 == npc_ped);
        // Require player to actually be the driver (`-1`) so riding as a passenger with Lucia/AI
        // does not trigger encounters.
        let player_is_driver = looked_into && rt.get_ped_in_vehicle_seat(veh, -1) == player_ped;
        // Rear seats (`1..max_pass.min(6)`): checking `get_ped_in_vehicle_seat` avoids false
        // rejections on 2-door vehicles where `GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS` reports 6.
        let rear_seats_occupied = seat_count > 1 && seat_peds[1..seat_count].iter().any(|p| p.is_valid());
        let front_seat_free = looked_into
            && max_pass >= 1
            && (rt.is_vehicle_seat_free(veh, 0) || npc_in_player_veh);
        let passenger_seat_free = player_is_driver && front_seat_free;
        let body_health = if looked_into {
            rt.get_vehicle_body_health(veh)
        } else {
            0.0
        };
        let engine_health = if looked_into {
            rt.get_vehicle_engine_health(veh)
        } else {
            0.0
        };
        // Fire / water / tilt: hail check, then evacuation during the whole encounter.
        let (on_fire, in_water, upside_down, tilt_deg) =
            if phase != EncounterPhase::Idle && looked_into {
                let rot = rt.get_entity_rotation(veh); // radians
                (
                    rt.is_entity_on_fire(veh),
                    rt.is_entity_in_water(veh),
                    rt.is_entity_upside_down(veh),
                    vehicle_tilt_deg(rot),
                )
            } else {
                (false, false, false, 0.0)
            };
        let wanted_level = if probe { rt.get_player_wanted_level(player_ped) } else { 0 };
        let in_combat = probe && rt.is_ped_in_combat(player_ped);
        let player_shooting = probe && rt.is_ped_shooting(player_ped);
        let armed_or_shooting = probe && (player_shooting || rt.is_ped_armed(player_ped));

        // Evacuation: only for the car she rides in / leans on (never the hail phase).
        let hazard_phase = !matches!(phase, EncounterPhase::Idle | EncounterPhase::WaitingForHail);
        let vehicle_disabled =
            hazard_phase && player_in_same_veh && (!driveable || on_fire || in_water);
        let vehicle_overturned = hazard_phase && player_in_same_veh && upside_down;
        let vehicle_towed = hazard_phase && player_in_same_veh && rt.is_entity_attached(veh);

        // Intruders: armed stranger in any passenger seat; once she is inside, also a stranger
        // on seat 0 or a rear occupant absent when she got in. The other protagonist is never one.
        let in_car = phase.is_in_car();
        if !in_car {
            self.cabin_baseline = None;
        }
        let intruder = hazard_phase && player_in_same_veh && {
            let companion = rt.get_secondary_player_ped();
            let mut others = [(0i32, Entity::NONE); 6];
            let mut others_len = 0usize;
            for (seat, &p) in seat_peds[..seat_count].iter().enumerate() {
                if p.is_valid() && p != player_ped && p != npc_ped && p != companion {
                    others[others_len] = (seat as i32, p);
                    others_len += 1;
                }
            }
            let others = &others[..others_len];
            let baseline = if in_car {
                Some(self.cabin_baseline.get_or_insert_with(|| {
                    others.iter().filter(|&&(s, _)| s > 0).map(|&(_, p)| p).collect()
                }))
            } else {
                None
            };
            others.iter().any(|&(seat, p)| {
                rt.is_ped_armed(p)
                    || baseline.as_ref().is_some_and(|b| seat == 0 || !b.contains(&p))
            })
        };

        // Evaluate seclusion & police at most ~2 Hz (0.45 s) to eliminate per-frame pool/native lag.
        let (seclusion, police_nearby) = if matches!(
            phase,
            EncounterPhase::SeekingSeclusion
                | EncounterPhase::ServiceSelection
                | EncounterPhase::InService
                | EncounterPhase::PostServiceChat
        ) {
            self.world_scan_timer -= dt;
            self.police_hold = (self.police_hold - dt).max(0.0);
            let scan_veh = if veh.is_valid() { veh } else { her_veh };
            if self.world_scan_timer <= 0.0 && scan_veh.is_valid() {
                self.world_scan_timer = 0.45;
                let scan = self.scan_spot(rt, player_pos, npc_pos, scan_veh, cfg);
                self.apply_scan(scan, cfg);
            }
            (self.cached_seclusion, self.cached_police_nearby)
        } else {
            self.world_scan_timer = 0.0;
            self.cached_seclusion = SeclusionStatus::OnMainRoad;
            self.cached_police_nearby = false;
            self.cached_police_ped_addr = None;
            self.police_hold = 0.0;
            self.last_vehicle_positions.clear();
            self.traffic_baseline = false;
            (SeclusionStatus::OnMainRoad, false)
        };

        let mut assaulted = false;
        let mut shots_close = false;
        let mut gunfire_or_explosion = if phase == EncounterPhase::InService {
            // Poll every frame during `InService` so instantaneous explosions are never missed.
            self.poll_gunfire(rt, player_pos);
            shots_close = player_shooting;
            shots_close || self.cached_gunfire
        } else if phase != EncounterPhase::Idle && phase != EncounterPhase::WaitingForHail {
            self.gunfire_timer -= dt;
            if self.gunfire_timer <= 0.0 {
                self.gunfire_timer = 0.20;
                self.poll_gunfire(rt, player_pos);
            }
            shots_close = player_shooting;
            shots_close || self.cached_gunfire
        } else {
            self.gunfire_timer = 0.0;
            self.cached_gunfire = false;
            false
        };

        // Scripted scenes (ambush, animal, wreck, ...) have no dedicated signal: `.ini` shocking
        // event types around the car, polled at 5 Hz only in phases that consume the warning.
        let shocking_phase = !self.machine.has_warned_shocking_scene
            && matches!(
                phase,
                EncounterPhase::ApproachingVehicle
                    | EncounterPhase::LeaningOnCar
                    | EncounterPhase::SeekingSeclusion
                    | EncounterPhase::ServiceSelection
                    | EncounterPhase::PostServiceChat
            );
        let shocking_event = if shocking_phase && !cfg.shocking_event_types.is_empty() {
            if self.gunfire_timer >= 0.199 {
                let hit = cfg.shocking_event_types.iter().copied().find(|&t| {
                    rt.is_shocking_event_in_sphere(t, player_pos, cfg.shocking_event_radius)
                });
                if cfg.debug_log && !self.cached_shocking && let Some(t) = hit {
                    crate::log_line(format_args!("shocking event type {t} within {:.0} m", cfg.shocking_event_radius));
                }
                self.cached_shocking = hit.is_some();
            }
            self.cached_shocking
        } else {
            self.cached_shocking = false;
            false
        };

        // Animal attacks around the car: only consumed while she is outside the car (4 Hz).
        let animal_phase = matches!(
            phase,
            EncounterPhase::ApproachingVehicle
                | EncounterPhase::LeaningOnCar
                | EncounterPhase::BoardingVehicle
        );
        let hostile_animal_near = if animal_phase && cfg.hostile_animal_radius > 0.0 {
            self.animal_scan_timer -= dt;
            if self.animal_scan_timer <= 0.0 {
                self.animal_scan_timer = 0.25;
                self.cached_animal = animal_attack_near(rt, player_pos, cfg.hostile_animal_radius);
            }
            self.cached_animal
        } else {
            self.animal_scan_timer = 0.0;
            self.cached_animal = false;
            false
        };
        let player_ducking = in_car && player_in_same_veh && rt.is_ped_ducking(player_ped);

        // During ApproachingVehicle, measure distance to the chosen window side (left or right)
        // so she walks flush up to the car instead of stopping ~2 m away on the sidewalk.
        let (effective_dist, npc_door_dz) = if phase == EncounterPhase::ApproachingVehicle
            && npc_alive
            && veh.is_valid()
        {
            let door_off = compute_window_door_offset(rt, veh, self.active_window_side);
            let door_spot = rt.get_offset_from_entity_in_world_coords(veh, door_off);
            (npc_pos.dist_2d(door_spot), (npc_pos.z - door_spot.z).abs())
        } else {
            (dist_player_npc, 0.0)
        };

        // Driving behaviour with her on board (edges, but for the speed): crash-like braking, a body-health drop
        // (rammed while parked, road rage) or a reckless speed.
        let (violent_shock, light_impact, reckless_driving) = if in_car && player_in_same_veh {
            let body_norm = normalized_health(body_health);
            let drop = self.last_body_norm.map_or(0.0, |prev| prev - body_norm);
            let impact = drop > IMPACT_BODY_DROP;
            self.last_body_norm = Some(body_norm);
            let shock = self.last_speed_mps - veh_speed_mps > SHOCK_SPEED_DROP_MPS || impact;
            (shock, !shock && drop > IMPACT_LIGHT_DROP, veh_speed_mps > RECKLESS_SPEED_MPS)
        } else {
            self.last_body_norm = None;
            (false, false, false)
        };
        // Hit, or made to run by the game: a threat from her first step to the car on.
        if hazard_phase && npc_alive {
            self.since_impact = if violent_shock || light_impact { 0.0 } else { self.since_impact + dt };
            let accept_veh = phase == EncounterPhase::SeekingSeclusion
                && (veh_speed_mps.max(self.last_speed_mps) > DRIVING_SPEED_MPS || self.since_impact < 1.0);
            let (dmg_ped, dmg_veh) = self.damage.poll(rt, npc_ped, accept_veh);
            let fleeing = rt.is_ped_fleeing(npc_ped);
            if cfg.debug_log && (dmg_ped || dmg_veh || fleeing) && phase != EncounterPhase::FleeingAbort {
                crate::log_line(format_args!(
                    "{phase:?} threat trigger: dmg_ped={dmg_ped} dmg_veh={dmg_veh} fleeing={fleeing}"
                ));
            }
            assaulted = dmg_ped || dmg_veh;
            gunfire_or_explosion |= fleeing;
            shots_close |= fleeing;
        }
        self.last_speed_mps = veh_speed_mps;
        let was_parked = self.since_stopped < 0.3;
        self.since_stopped = if veh_speed_mps <= STOPPED_MPS { 0.0 } else { self.since_stopped + dt };

        if phase == EncounterPhase::WaitingForHail && veh.is_valid() {
            self.veh_tier = vehicle_tier;
        }

        EncounterSnapshot {
            dt,
            dist_player_npc: effective_dist,
            npc_alive,
            npc_in_player_veh,
            player_in_same_veh,
            veh_speed_mps,
            wanted_level,
            gunfire_or_explosion,
            gunfire_close: shots_close || self.cached_gunfire_close,
            assaulted,
            seclusion,
            police_nearby,
            eligibility: VehicleEligibility {
                in_vehicle: in_veh,
                driveable,
                speed_mps: veh_speed_mps,
                vehicle_tier,
                passenger_seat_free,
                rear_seats_occupied,
                body_health,
                engine_health,
                wanted_level,
                in_combat,
                armed_or_shooting,
                on_fire,
                in_water,
                upside_down,
                tilt_deg,
            },
            npc_door_dz,
            affordable_mask: self.affordable_mask(),
            npc_refusal_cooldown: 0.0,
            offended: false,
            other_just_left: false,
            service_clock_running: true,
            service_duration_secs: 0.0,
            witness_pace: 1.0,
            boarding_timeout_bonus: 0.0,
            passenger_door_blocked: false,
            post_chat_roll: 1.0,
            violent_shock,
            light_impact,
            reckless_driving,
            vehicle_disabled,
            vehicle_overturned,
            intruder,
            shocking_event,
            npc_crossing_vehicle_path: false,
            vehicle_towed,
            hostile_animal_near,
            player_ducking,
            cabin_scene_busy: false,
            dialogue_busy: false,
            watched: matches!(seclusion, SeclusionStatus::WitnessesNearby(_)),
            blacklisted: false,
            had_enough: false,
            waits_for_a_call: false,
            mugged: false,
            attacked: false,
            accomplice: false,
            pulled_out: false,
            player_drives: player_is_driver,
            was_parked,
        }
    }

    /// Updates the cached spot from one scan: the police hold counts for the spot as for the tension,
    /// and no spot is discreet before the traffic was compared once.
    fn apply_scan(&mut self, mut scan: SpotScan, cfg: &Config) {
        if scan.police_nearby {
            self.police_hold = POLICE_HOLD_SECS;
            self.cached_police_ped_addr = scan.police_ped_addr;
        }
        scan.police_nearby = self.police_hold > 0.0;
        self.cached_police_nearby = scan.police_nearby;
        if !self.cached_police_nearby {
            self.cached_police_ped_addr = None;
        }
        let status = evaluate_seclusion(&scan, cfg);
        let first = !std::mem::replace(&mut self.traffic_baseline, true);
        if !(first && status.is_secluded()) {
            self.cached_seclusion = status;
        }
    }

    /// Pool address of the policeman currently watching the car (if any).
    pub fn watching_police_ped(&self) -> Option<usize> {
        if self.cached_police_nearby {
            self.cached_police_ped_addr
        } else {
            None
        }
    }

    /// One read-only pool pass: road distance, witnesses (lying peds excluded), police cars
    /// (whole radius, filtered before the cap), police on foot (`.ini` keys), emergency
    /// responders, moving traffic and `.ini` restricted zones.
    fn scan_spot(
        &mut self,
        rt: &NativeRuntime,
        player_pos: Vec3,
        npc_pos: Vec3,
        veh: Entity,
        cfg: &Config,
    ) -> SpotScan {
        let base = rt.base();
        let on_road = rt.is_point_on_road(player_pos, veh);
        let closest_node = rt.get_closest_vehicle_node(player_pos);
        let dist_to_road_node = closest_node.map_or(999.0, |(n, _)| player_pos.dist_2d(n));
        let road_density = closest_node.and_then(|(n, _)| rt.road_traffic(n));
        let exposed_kind = crate::spots::exposed_reason(player_pos);
        let exposed = exposed_kind.is_some();
        let restricted = in_restricted_zone(player_pos.x, player_pos.y, cfg);
        let road_rejected = is_road_rejected(on_road, dist_to_road_node, road_density, cfg);
        let check_witnesses = cfg.debug_log || (!restricted && !exposed && !road_rejected);

        let veh_pos = rt.get_entity_coords(veh);
        if cfg.los_checks {
            self.los.calibrate(rt, veh, veh_pos);
        }
        let los = &self.los;
        let sees = |p: Vec3, eye: f32, standoff: f32| {
            !cfg.los_checks || los.sees(rt, veh, veh_pos, p, eye, standoff)
        };
        let is_police_ped = |k: u64| is_police_ped(k, &cfg.police_ped_models);
        let witness_r = if rt.is_vehicle_a_convertible(veh) { WITNESS_RADIUS_CONVERTIBLE_M } else { WITNESS_RADIUS_M };
        let police_ped_r = cfg.police_alert_radius.min(60.0);
        // Single ped-pool pass covering both civilian witnesses and foot police.
        let all_peds = scan_nearby_peds_with_models(base, player_pos, witness_r.max(police_ped_r));
        let witness_r2 = witness_r * witness_r;
        let police_ped_r2 = police_ped_r * police_ped_r;
        const MIN_PLAYER_D2: f32 = 2.8 * 2.8;
        const MIN_NPC_D2: f32 = 2.5 * 2.5;
        const CLOSE_WITNESS_D2: f32 = CLOSE_WITNESS_M * CLOSE_WITNESS_M;
        let standing = |pos: Vec3| {
            rt.get_ground_z(Vec3::new(pos.x, pos.y, pos.z + 1.0))
                .is_none_or(|gz| !is_lying_ped(pos.z, gz))
        };
        let mut witnesses = 0usize;
        let mut civ_checked = 0usize;
        let mut police_checked = 0usize;
        let mut police_ped_addr: Option<usize> = None;
        for &(p, model_key) in &all_peds {
            let need_more_witnesses =
                check_witnesses && (cfg.debug_log || witnesses <= cfg.seclusion_max_witnesses);
            if !need_more_witnesses && police_ped_addr.is_some() {
                break;
            }
            let d2 = p.pos.dist_sq(player_pos);
            if need_more_witnesses && civ_checked < 32 && d2 <= witness_r2 && !is_hostile_animal_model(model_key) {
                civ_checked += 1;
                // Cheap distance + FOV tests first so `GET_GROUND_Z_AND_NORMAL` and LOS rays only run on peds who could notice.
                if d2 > MIN_PLAYER_D2
                    && p.pos.dist_sq(npc_pos) > MIN_NPC_D2
                    && (d2 <= CLOSE_WITNESS_D2 || is_facing_ped(p.pos, p.forward, veh_pos))
                    && standing(p.pos)
                    && sees(p.pos, 0.6, 0.8)
                {
                    witnesses += 1;
                }
            }
            if police_ped_addr.is_none() && police_checked < 16 && d2 <= police_ped_r2 && is_police_ped(model_key) {
                police_checked += 1;
                // Exclude dead / knocked-out officers on the ground just like civilian witnesses.
                if is_facing_ped(p.pos, p.forward, veh_pos) && standing(p.pos) && sees(p.pos, 0.6, 0.8) {
                    police_ped_addr = Some(p.addr);
                }
            }
        }
        let police_on_foot = police_ped_addr.is_some();

        // Single vehicle-pool pass covering police cars, emergency vehicles, and moving traffic.
        let max_veh_r = cfg.police_alert_radius.max(cfg.traffic_scan_radius);
        let all_vehs = scan_nearby_vehicles_with_models(base, player_pos, max_veh_r);
        let police_car_r2 = cfg.police_alert_radius * cfg.police_alert_radius;
        let traffic_r2 = cfg.traffic_scan_radius * cfg.traffic_scan_radius;
        let mut police_car = false;
        let mut police_cars_checked = 0usize;
        let mut emg_checked = 0usize;
        let mut traffic: Vec<(usize, Vec3)> = Vec::with_capacity(all_vehs.len().min(48));
        for &(v, model_key) in &all_vehs {
            let d2 = v.pos.dist_sq(player_pos);
            if !police_car && police_cars_checked < 6 && d2 <= police_car_r2 && is_police_vehicle_model(model_key) {
                police_cars_checked += 1;
                // Aimed above the roof, short of the body: the patrol car itself never blocks the trace.
                if sees(v.pos, 1.2, 3.0) {
                    police_car = true;
                }
            }
            if d2 <= traffic_r2 {
                if (cfg.debug_log || (check_witnesses && witnesses <= cfg.seclusion_max_witnesses))
                    && emg_checked < 4
                    && is_emergency_vehicle_model(model_key)
                {
                    emg_checked += 1;
                    if sees(v.pos, 1.2, 3.0) {
                        witnesses += 1;
                    }
                }
                if traffic.len() < 48 {
                    traffic.push((v.addr, v.pos));
                }
            }
        }
        // 1.0 m in 0.45 s ~ 2.2 m/s: parked cars and the player's car do not count.
        let moving_traffic =
            count_moving_vehicles(&self.last_vehicle_positions, &traffic, player_pos, 1.0);
        self.last_vehicle_positions = traffic;

        let scan = SpotScan {
            on_road,
            dist_to_road_node,
            road_density,
            exposed,
            witnesses,
            police_nearby: police_car || police_on_foot,
            police_ped_addr,
            moving_traffic,
            restricted,
        };
        if cfg.debug_log {
            let status = evaluate_seclusion(&scan, cfg);
            let key = (status, scan.witnesses, scan.police_nearby);
            if key != self.last_scan_log {
                self.last_scan_log = key;
                crate::log_line(format_args!(
                    "spot scan: status={status:?} on_road={on_road} dist_node={dist_to_road_node:.1}m density={road_density:?} exposed={exposed_kind:?} peds={civ_checked} seen={} traffic={moving_traffic} police_car={police_car} police_foot={police_on_foot} r={witness_r:.0}",
                    scan.witnesses
                ));
            }
        }
        scan
    }

    /// Charges the price shown in the menu, even if the `.ini` multiplier changed since.
    pub fn execute_payment(&mut self, rt: &NativeRuntime, player_ped: Entity, tier: ServiceTier) -> PaymentOutcome {
        let price = self.quotes[tier.index()].price;
        self.cached_cash = query_wallet_cash(rt, player_ped);
        let outcome = charge_wallet_cash(rt, player_ped, price);
        if let PaymentOutcome::Paid { .. } = outcome {
            self.cached_cash = query_wallet_cash(rt, player_ped);
        }
        outcome
    }

    pub fn cleanup(&mut self) {
        self.player_veh = Entity::NONE;
        self.active_window_side = WindowSide::Right;
        self.world_scan_timer = 0.0;
        self.cached_seclusion = SeclusionStatus::OnMainRoad;
        self.cached_police_nearby = false;
        self.cached_police_ped_addr = None;
        self.police_hold = 0.0;
        self.damage = DamageWatch::default();
        self.since_impact = f32::INFINITY;
        self.traffic_baseline = false;
        self.gunfire_timer = 0.0;
        self.cached_gunfire = false;
        self.last_vehicle_positions.clear();
        self.last_speed_mps = 0.0;
        self.since_stopped = f32::INFINITY;
        self.quit_shown = false;
        self.cached_shocking = false;
        self.cabin_baseline = None;
        self.last_body_norm = None;
        self.animal_scan_timer = 0.0;
        self.cached_animal = false;
        self.last_scan_log = (SeclusionStatus::OnMainRoad, 0, false);
        self.machine.reset();
    }
}

/// `max(|pitch|, |roll|)` in degrees from a `GET_ENTITY_ROTATION` (radians, order 2) vector.
pub fn vehicle_tilt_deg(rot_rad: Vec3) -> f32 {
    if !rot_rad.x.is_finite() || !rot_rad.y.is_finite() {
        return 0.0;
    }
    let wrap = |a: f32| (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    wrap(rot_rad.x).abs().max(wrap(rot_rad.y).abs()).to_degrees()
}

