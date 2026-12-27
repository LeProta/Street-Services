// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Economy, tier pricing, verified wallet balance/debit bridge,
//! and progressive gameplay recovery buffs (health, stamina, calm/special ability).
//!
//! Verified RVAs (checked directly against the game's executable):
//! - `local_inventory`: `+0x02ED_E700` (prologue `48 8B 05`)
//! - `pay_out`:         `+0x011F_C840` (prologue `41 56 56 57 55 53 48 83 EC 50 4D 85 C9 0F 84`)
//! - `no_transaction`:  `+0x0AB3_CD80` (`.data` u32 sentinel)
//! - `CURRENCY_CASH`:   `0x7C40_7083`
//! - `USE_REASON`:      `0x518E_5C1C` (inventory item consume reason)

use crate::bootstrap::{
    Entity, MIN_USER_ADDR, NativeRuntime, Vec3, is_callable_fn, is_readable, native_id, read_mem,
};
use crate::dialogues::GameLang;
use crate::vehicle_interaction::VehicleTier;
use crate::zones::ZoneTier;

pub const RVA_LOCAL_INVENTORY: usize = 0x02ED_E700;
pub const RVA_PAY_OUT: usize = 0x011F_C840;
pub const RVA_NO_TRANSACTION: usize = 0x0AB3_CD80;
pub const RVA_PAY_CREDIT: usize = 0x011F_C930;

const LOCAL_INVENTORY_PROLOGUE: [u8; 3] = [0x48, 0x8B, 0x05];
const PAY_OUT_PROLOGUE: [u8; 15] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x50, 0x4D, 0x85, 0xC9, 0x0F, 0x84,
];

const CURRENCY_CASH: u32 = 0x7C40_7083;
const PAY_CREDIT_PROLOGUE: [u8; 5] = [0x4D, 0x85, 0xC9, 0x0F, 0x8F];
const USE_REASON: u32 = 0x518E_5C1C;
const PAY_REASON: u32 = 0xBC94_03C8;
const INV_TRANSACTIONS_OFFSET: usize = 0x190;
const INV_QUERY_OFFSET: usize = 0x198;

/// Services in the menu (each line reads name + price): `Quick` = blowjob
/// (`bj_*` clips), `Standard` / `Deluxe` = sex (`sex_*` clips, short / long).
pub const MENU_TIER_COUNT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceTier {
    Quick = 0,
    Standard = 1,
    Deluxe = 2,
}

impl ServiceTier {
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self, lang: GameLang) -> &'static str {
        match (self, lang) {
            (Self::Quick, GameLang::En) => "Quick",
            (Self::Quick, GameLang::Fr) => "Rapide",
            (Self::Quick, GameLang::Es) => "Rápido",
            (Self::Quick, GameLang::De) => "Schnell",
            (Self::Quick, GameLang::It) => "Rapido",
            (Self::Quick, GameLang::Pt) => "Rápido",
            (Self::Quick, GameLang::Pl) => "Szybka",
            (Self::Quick, GameLang::Ru) => "Быстрая",
            (Self::Quick, GameLang::Ja) => "クイック",
            (Self::Quick, GameLang::Ko) => "퀵",
            (Self::Quick, GameLang::ZhHans) => "快速",
            (Self::Quick, GameLang::ZhHant) => "快速",
            (Self::Standard, GameLang::En) => "Standard",
            (Self::Standard, GameLang::Fr) => "Standard",
            (Self::Standard, GameLang::Es) => "Estándar",
            (Self::Standard, GameLang::De) => "Standard",
            (Self::Standard, GameLang::It) => "Standard",
            (Self::Standard, GameLang::Pt) => "Padrão",
            (Self::Standard, GameLang::Pl) => "Standardowa",
            (Self::Standard, GameLang::Ru) => "Стандартная",
            (Self::Standard, GameLang::Ja) => "スタンダード",
            (Self::Standard, GameLang::Ko) => "스탠다드",
            (Self::Standard, GameLang::ZhHans) => "标准",
            (Self::Standard, GameLang::ZhHant) => "標準",
            (Self::Deluxe, GameLang::Ru) => "Делюкс",
            (Self::Deluxe, GameLang::Ja) => "デラックス",
            (Self::Deluxe, GameLang::Ko) => "디럭스",
            (Self::Deluxe, GameLang::ZhHans) => "豪华",
            (Self::Deluxe, GameLang::ZhHant) => "豪華",
            (Self::Deluxe, _) => "Deluxe",
        }
    }

    pub const fn from_index(i: usize) -> Self {
        match i {
            0 => Self::Quick,
            1 => Self::Standard,
            _ => Self::Deluxe,
        }
    }

    /// Length of the service with the shipped clips and `service_duration_scale = 1.0`, and without
    /// clips: `anim_bridge::compute_effective_service_duration` gives it.
    pub const fn duration_secs(self) -> f32 {
        match self {
            Self::Quick => 38.20,
            Self::Standard => 50.12,
            Self::Deluxe => 73.97,
        }
    }

    /// Whole turns of the central clip, as the original game's `pb_prostitute` counts loop cycles (not seconds).
    pub const fn loop_turns(self) -> u32 {
        match self {
            Self::Quick => 2,
            Self::Standard => 7,
            Self::Deluxe => 12,
        }
    }

    /// Fraction of max health restored progressively over the service duration.
    pub const fn health_restore_frac(self) -> f32 {
        match self {
            Self::Quick => 0.35,
            Self::Standard => 0.65,
            Self::Deluxe => 1.00,
        }
    }

    /// Calm / special ability gauge charge added progressively over the service duration.
    pub const fn calm_gauge_bonus(self) -> f32 {
        match self {
            Self::Quick => 0.25,
            Self::Standard => 0.55,
            Self::Deluxe => 0.90,
        }
    }

    /// Temporary health recharge multiplier applied after completion `(multiplier, duration_secs)`.
    pub const fn post_recharge_buff(self) -> (f32, f32) {
        match self {
            Self::Quick => (1.25, 45.0),
            Self::Standard => (1.45, 75.0),
            Self::Deluxe => (1.65, 120.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceQuote {
    pub tier: ServiceTier,
    pub price: i64,
    pub duration_secs: u32,
}

/// Computes the exact USD price for a service tier, indexed on zone category,
/// player's vehicle tier, and the global `.ini` price multiplier (rounded to \$5).
pub fn compute_price(
    zone_tier: ZoneTier,
    vehicle_tier: VehicleTier,
    service: ServiceTier,
    global_multiplier: f32,
) -> i64 {
    let base = zone_tier.base_prices()[service.index()] as f64;
    let veh_mult = match vehicle_tier {
        VehicleTier::Standard => 1.0,
        VehicleTier::Sport => 1.15,
        VehicleTier::LuxuryVip => 1.30,
        VehicleTier::Rejected | VehicleTier::Police => 1.0,
    };
    let gm = if global_multiplier.is_finite() {
        (global_multiplier as f64).clamp(0.1, 10.0)
    } else {
        1.0
    };
    let raw = base * veh_mult * gm;
    let rounded = (raw / 5.0).round() as i64 * 5;
    rounded.max(5)
}

/// Share of a service's recovery given by a frame of `dt` seconds of a service of `duration_secs`.
pub fn recovery_step(dt: f32, duration_secs: f32) -> f32 {
    (dt / duration_secs.max(1.0)).clamp(0.0, 0.25)
}

pub fn build_menu_quotes(
    zone_tier: ZoneTier,
    vehicle_tier: VehicleTier,
    global_multiplier: f32,
) -> [ServiceQuote; 3] {
    [
        ServiceQuote {
            tier: ServiceTier::Quick,
            price: compute_price(zone_tier, vehicle_tier, ServiceTier::Quick, global_multiplier),
            duration_secs: ServiceTier::Quick.duration_secs() as u32,
        },
        ServiceQuote {
            tier: ServiceTier::Standard,
            price: compute_price(
                zone_tier,
                vehicle_tier,
                ServiceTier::Standard,
                global_multiplier,
            ),
            duration_secs: ServiceTier::Standard.duration_secs() as u32,
        },
        ServiceQuote {
            tier: ServiceTier::Deluxe,
            price: compute_price(
                zone_tier,
                vehicle_tier,
                ServiceTier::Deluxe,
                global_multiplier,
            ),
            duration_secs: ServiceTier::Deluxe.duration_secs() as u32,
        },
    ]
}

/// Bit `i` set = quote `i` is affordable with `cash` (unknown balance: everything stays
/// selectable and the debit re-checks the wallet).
pub fn affordable_mask(quotes: &[ServiceQuote; 3], cash: Option<i64>) -> u8 {
    let Some(cash) = cash else {
        return 0b111;
    };
    quotes
        .iter()
        .enumerate()
        .filter(|(_, q)| q.price <= cash)
        .fold(0u8, |m, (i, _)| m | (1 << i))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentOutcome {
    Paid { transaction_id: u32, amount: i64 },
    InsufficientFunds { balance: i64, required: i64 },
    Unavailable,
}

/// Reads the player's current cash wallet balance via verified inventory natives.
pub fn query_wallet_cash(rt: &NativeRuntime, player_ped: Entity) -> Option<i64> {
    if !player_ped.is_valid()
        || !rt.has_native(native_id::INVENTORY_OF_PED)
        || !rt.has_native(native_id::ITEM_COUNT_BY_ID)
    {
        return None;
    }
    let inv = rt.call_u32(native_id::INVENTORY_OF_PED, &[player_ped.a, player_ped.b]);
    if inv == 0 {
        return None;
    }
    let count = rt.call_i32(
        native_id::ITEM_COUNT_BY_ID,
        &[inv as u64, CURRENCY_CASH as u64, 1],
    );
    Some(count.max(0) as i64)
}

/// Debits `amount` USD from the player's wallet after verifying cash balance and
/// verifying `local_inventory` + `pay_out` prologues in memory.
pub fn charge_wallet_cash(rt: &NativeRuntime, player_ped: Entity, amount: i64) -> PaymentOutcome {
    if amount <= 0 {
        return PaymentOutcome::Paid {
            transaction_id: 0,
            amount: 0,
        };
    }
    let Some(balance) = query_wallet_cash(rt, player_ped) else {
        return PaymentOutcome::Unavailable;
    };
    if balance < amount {
        return PaymentOutcome::InsufficientFunds {
            balance,
            required: amount,
        };
    }

    let base = rt.base();
    let inv_fn_addr = match base.checked_add(RVA_LOCAL_INVENTORY) {
        Some(a) if is_callable_fn(a, &LOCAL_INVENTORY_PROLOGUE) => a,
        _ => return PaymentOutcome::Unavailable,
    };
    let pay_out_addr = match base.checked_add(RVA_PAY_OUT) {
        Some(a) if is_callable_fn(a, &PAY_OUT_PROLOGUE) => a,
        _ => return PaymentOutcome::Unavailable,
    };
    let no_tx_addr = match base.checked_add(RVA_NO_TRANSACTION) {
        Some(a) if is_readable(a, 4) => a,
        _ => return PaymentOutcome::Unavailable,
    };
    let Some(none_tx) = read_mem::<u32>(no_tx_addr) else {
        return PaymentOutcome::Unavailable;
    };

    type LocalInventoryFn = unsafe extern "C" fn() -> usize;
    type PayOutFn =
        unsafe extern "C" fn(usize, *mut u32, u32, i64, u32, *const u8);

    let get_inv: LocalInventoryFn = unsafe { std::mem::transmute(inv_fn_addr) };
    let inv_ptr = unsafe { get_inv() };
    if inv_ptr < MIN_USER_ADDR {
        return PaymentOutcome::Unavailable;
    }
    let Some(query_ptr) = read_mem::<usize>(inv_ptr + INV_QUERY_OFFSET) else {
        return PaymentOutcome::Unavailable;
    };
    if query_ptr < MIN_USER_ADDR {
        return PaymentOutcome::Unavailable;
    }

    let mut tx_id = none_tx;
    let pay_out: PayOutFn = unsafe { std::mem::transmute(pay_out_addr) };
    unsafe {
        pay_out(
            inv_ptr + INV_TRANSACTIONS_OFFSET,
            &mut tx_id,
            CURRENCY_CASH,
            amount,
            USE_REASON,
            std::ptr::null(),
        );
    }

    if tx_id == none_tx {
        PaymentOutcome::Unavailable
    } else {
        PaymentOutcome::Paid {
            transaction_id: tx_id,
            amount,
        }
    }
}

/// The game's own pay-in is present (else the loot stays on her).
pub fn can_credit_wallet(rt: &NativeRuntime) -> bool {
    let base = rt.base();
    is_callable_fn(base + RVA_PAY_CREDIT, &PAY_CREDIT_PROLOGUE)
        && is_callable_fn(base + RVA_LOCAL_INVENTORY, &LOCAL_INVENTORY_PROLOGUE)
        && is_readable(base + RVA_NO_TRANSACTION, 4)
}

/// Credits `amount` USD through the game's pay-in (seen working in game).
pub fn credit_wallet_cash(rt: &NativeRuntime, amount: i64) -> bool {
    if amount <= 0 || !can_credit_wallet(rt) {
        return false;
    }
    let base = rt.base();
    let get_inv: unsafe extern "C" fn() -> usize = unsafe { std::mem::transmute(base + RVA_LOCAL_INVENTORY) };
    let inv = unsafe { get_inv() };
    if inv < MIN_USER_ADDR {
        return false;
    }
    let Some(query) = read_mem::<usize>(inv + INV_QUERY_OFFSET).filter(|q| *q >= MIN_USER_ADDR) else {
        return false;
    };
    let Some(none) = read_mem::<u32>(base + RVA_NO_TRANSACTION) else {
        return false;
    };
    let mut tx = none;
    let flags = [0u8; 8];
    type PayInFn = unsafe extern "C" fn(usize, *mut u32, u32, i64, u32, *const u8);
    let pay_in: PayInFn = unsafe { std::mem::transmute(base + RVA_PAY_CREDIT) };
    unsafe { pay_in(query, &mut tx, CURRENCY_CASH, amount, PAY_REASON, flags.as_ptr()) };
    tx != none
}

/// Cash a thief takes: `$20..=$80`, never more than a quarter of what he holds.
pub fn pickpocket_amount(roll: u64, cash: i64) -> i64 {
    (20 + (roll % 61) as i64).min(cash / 4).max(0)
}

/// A street NPC recently released with the cash the player paid her this session.
#[derive(Debug, Clone, PartialEq)]
pub struct LootEntry {
    pub ped: Entity,
    pub cash: i64,
    /// Her district, for the client memory.
    pub zone: String,
    /// She had stolen from him: he only takes his own back.
    pub thief: bool,
    /// He has begun to search her body (or rob her under gunpoint).
    pub searched: bool,
    /// `IS_ENTITY_FULLY_LOOTED` was seen `false` at least once (detects a live `false -> true` handover).
    pub seen_unlooted: bool,
    /// Grace window (s) after she was last intimidated (`IS_PED_INTIMIDATED`) within hold-up range.
    pub threatened_secs: f32,
    /// Her position when she was last intimidated (tracks cash dropped at her feet if she flees).
    pub threatened_pos: Option<Vec3>,
    /// Cash left to credit once a live hold-up triggered (after subtracting native pocket cash already given).
    pub pending_credit: Option<i64>,
}

/// After she leaves, for as long as the game keeps her, the NPC carries
/// the session's cash (+ a small random base), found by searching her body or robbing her alive
/// and credited to the wallet (nothing when the game's pay-in is not recognized: `SET_PED_MONEY` can crash the game).
#[derive(Debug, Default)]
pub struct LootTracker {
    entries: Vec<LootEntry>,
}

impl LootTracker {
    const MAX_ENTRIES: usize = 6;

    /// Registers `ped` and returns the cash amount to put on her (`0`: nothing to track).
    pub fn register(&mut self, ped: Entity, zone: &str, spent: i64, base: i64, thief: bool) -> i64 {
        if !ped.is_valid() || spent <= 0 {
            return 0;
        }
        let cash = (spent + base.max(0)).min(i32::MAX as i64);
        self.entries.retain(|e| e.ped != ped);
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push(LootEntry {
            ped,
            cash,
            zone: zone.to_string(),
            thief,
            searched: false,
            seen_unlooted: false,
            threatened_secs: 0.0,
            threatened_pos: None,
            pending_credit: None,
        });
        cash
    }

    /// Drops those the game has removed.
    pub fn tick(&mut self, rt: &NativeRuntime) {
        self.entries.retain(|e| rt.does_entity_exist(e.ped));
    }

    /// Drops an entry (its cash was picked up).
    pub fn forget(&mut self, ped: Entity) -> Option<LootEntry> {
        let i = self.entries.iter().position(|e| e.ped == ped)?;
        Some(self.entries.remove(i))
    }

    pub fn entries_mut(&mut self) -> &mut [LootEntry] {
        &mut self.entries
    }

    pub fn entries(&self) -> &[LootEntry] {
        &self.entries
    }
}

/// Inclusive random base cash in `min..=max` from a `u64` random draw.
pub fn loot_base_from_roll(roll: u64, min: i64, max: i64) -> i64 {
    let (lo, hi) = (min.max(0), max.max(min.max(0)));
    lo + (roll % ((hi - lo) as u64 + 1)) as i64
}

/// Tracks progressive health/stamina/calm recovery during a service and temporary post-service buff.
#[derive(Debug, Default)]
pub struct RecoveryTracker {
    health_accum: f32,
    buff_remaining_secs: f32,
    buff_active: bool,
    /// Lasting recharge rate of a known client (`ClientRank::recharge_base`), `0` = never set.
    base_mult: f32,
    /// Ped whose recharge rate the mod changed: the rate belongs to the ped, not to the player.
    boosted: Option<Entity>,
}

impl RecoveryTracker {
    /// Applies the lasting bonus when it changes (or again after `release`). A rate of `1.0` never
    /// touches the game unless a bonus was set before.
    pub fn sync_base_recharge(&mut self, rt: &NativeRuntime, player_ped: Entity, base: f32) {
        if base == self.base() || !player_ped.is_valid() {
            return;
        }
        self.base_mult = base;
        if !self.buff_active {
            self.set_rate(rt, player_ped, base);
        }
    }

    fn set_rate(&mut self, rt: &NativeRuntime, ped: Entity, rate: f32) {
        rt.set_health_recharge_multiplier(ped, rate);
        self.boosted = (rate != 1.0).then_some(ped);
    }

    /// Ends every bonus and gives the ped that carries it the normal rate back (character switch,
    /// mod disabled). Nothing is written when no rate was changed.
    pub fn release(&mut self, rt: &NativeRuntime) {
        if let Some(ped) = self.boosted.take()
            && rt.does_entity_exist(ped)
        {
            rt.set_health_recharge_multiplier(ped, 1.0);
        }
        self.buff_active = false;
        self.buff_remaining_secs = 0.0;
        self.base_mult = 0.0;
    }

    fn base(&self) -> f32 {
        if self.base_mult > 0.0 { self.base_mult } else { 1.0 }
    }

    pub fn reset_service_progress(&mut self) {
        self.health_accum = 0.0;
    }

    /// Applies one incremental recovery step during `InService` using `effective_duration_secs`
    /// (the whole service gives the tier's total, whatever its length: [`recovery_step`]).
    pub fn tick_service_recovery_for_duration(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        tier: ServiceTier,
        effective_duration_secs: f32,
        dt: f32,
    ) {
        if !player_ped.is_valid() || dt <= 0.0 {
            return;
        }
        let frac_step = recovery_step(dt, effective_duration_secs);

        let cur_hp = rt.get_entity_health(player_ped);
        let max_hp = rt.get_entity_max_health(player_ped).max(100);
        if cur_hp > 0 && cur_hp < max_hp {
            self.health_accum += (max_hp as f32) * tier.health_restore_frac() * frac_step;
            let whole = self.health_accum.floor() as i32;
            if whole >= 1 {
                self.health_accum -= whole as f32;
                let next_hp = (cur_hp + whole).min(max_hp);
                rt.set_entity_health(player_ped, next_hp);
            }
        }

        // Progressive stamina + calm / special ability refill
        rt.restore_ped_stamina(player_ped, 25.0 * frac_step);
        rt.charge_special_ability(player_ped, tier.calm_gauge_bonus() * frac_step);
    }

    /// Activates the post-service temporary health regeneration bonus.
    pub fn grant_completion_buff(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        tier: ServiceTier,
    ) {
        let (mult, secs) = tier.post_recharge_buff();
        self.set_rate(rt, player_ped, mult * self.base());
        self.buff_remaining_secs = secs;
        self.buff_active = true;
    }

    /// Counts down the temporary buff and returns to the lasting rate upon expiry.
    pub fn tick_buff(&mut self, rt: &NativeRuntime, player_ped: Entity, dt: f32) {
        if !self.buff_active {
            return;
        }
        self.buff_remaining_secs -= dt;
        if self.buff_remaining_secs <= 0.0 {
            self.buff_active = false;
            self.buff_remaining_secs = 0.0;
            if player_ped.is_valid() {
                self.set_rate(rt, player_ped, self.base());
            }
        }
    }
}

