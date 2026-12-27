// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Who can really see the car: police on foot, line of sight and its self-calibration.
//!
//! `HAS_ENTITY_CLEAR_LOS_TO_COORD` (`+0x3C0D220`) takes two flags of undocumented meaning (disassembled:
//! `!p2 << 24 | p3 << 29`). They are not guessed: the first combination that sees the air above the car
//! and does not see through the ground is kept. Until one passes, nothing is filtered (old behaviour).

use crate::bootstrap::{Entity, NativeRuntime, Vec3};
use crate::log_line;

/// Police peds on foot (`name64` keys, sorted), from the game's own model list
/// (`vicehook/menu/spawnlist.h`): `s_*_police*`, SWAT and the two deputies.
const POLICE_PED_KEYS: &[u64] = &[
    0x027E_03FE_868F_7130, // s_f_x_mc_policedispatch_00
    0x02DB_4873_81E8_C063, // s_m_x_lx_policeboat_00
    0x04A8_09E3_AC04_CBC5, // s_f_x_lx_policeambient_00
    0x0919_D05F_DCAF_3819, // s_m_x_vd_policeairport_00
    0x0956_BA27_F24B_BCB1, // s_m_x_wb_policeambient_00
    0x0BAF_7D0D_002F_6FFE, // s_m_x_vb_policeambient_00
    0x104F_C936_332E_200B, // s_f_x_vb_policeambient_00
    0x14D4_5C85_EF35_F23E, // s_m_x_ha_policedispatch_00
    0x1607_3856_C0BA_C7F1, // s_m_x_mc_policedispatch_00
    0x19BB_042A_267E_2A4F, // s_m_x_lx_policedispatch_00
    0x1A9F_4471_1FCC_6BCE, // s_f_x_vb_policedispatch_00
    0x1D37_423F_BF83_F041, // s_f_x_ws_policedispatch_00
    0x1DBE_F8DD_E258_D670, // s_f_x_vd_policedispatch_00
    0x2018_99B2_A249_F0FC, // s_m_x_vd_policedispatch_00
    0x2078_E097_D898_3D22, // s_m_x_vd_policeboat_00
    0x21AD_A89B_44B3_B02C, // s_f_x_pg_policedispatch_00
    0x22E4_2094_ED66_23D4, // s_m_x_kl_policeboat_00
    0x2521_655E_94E6_119F, // s_f_x_wb_policeambient_00
    0x291D_791A_C94A_7815, // s_m_x_kc_policedispatch_00
    0x2B13_D818_F3E5_E50D, // s_f_x_ha_policeambient_00
    0x2B5D_69DD_7DEC_6241, // s_f_x_mc_policeboat_00
    0x2E71_3F3A_837D_DE71, // s_m_x_ca_policeambient_00
    0x3242_BDE3_9388_4576, // s_m_x_lc_policeboat_00
    0x350E_EC4E_368C_D615, // s_m_x_ca_policedispatch_00
    0x3544_D53F_5E91_B166, // cs_deputy_giordano
    0x36CB_5213_A451_39F9, // s_f_x_kl_policedispatch_00
    0x3B07_0EE7_7EAC_CE7E, // s_f_x_kc_policeambient_00
    0x3FE6_0145_3841_B7C1, // s_f_x_bv_policeambient_00
    0x40B1_153D_D19C_B3BD, // s_m_x_mc_policeboat_00
    0x40F1_169C_CD74_4A82, // s_f_x_lx_policeboat_00
    0x4209_8156_3ABB_7F00, // s_f_x_pg_policeambient_00
    0x43AA_F174_38E2_447F, // s_m_x_lc_policehelicopter_00
    0x48FA_43A3_052A_9F80, // s_m_x_kl_policedispatch_00
    0x4F03_0637_2E5C_B13C, // s_m_x_kc_policeboat_00
    0x4FD2_A894_3B7E_153C, // cs_deputy_preci
    0x51E8_5DCD_E2E4_76A1, // s_f_x_lc_policedispatch_00
    0x59D9_2C70_37B2_2B6B, // s_m_x_lx_policeambient_00
    0x5E3E_A502_45DD_7619, // s_m_x_vb_policebeach_00
    0x5EAA_8DB4_E0D4_C9EB, // s_f_x_ab_policeboat_00
    0x5F3C_E8B7_99B5_FDBD, // s_m_x_kc_policeambient_00
    0x6B37_26AE_056E_0A24, // s_f_x_bv_policedispatch_00
    0x72C8_F878_30F7_2363, // s_m_x_vd_policebike_00
    0x72EA_D83E_260C_5ACE, // s_f_x_wb_policedispatch_00
    0x76A5_41AB_1FD8_78B1, // s_f_x_pg_policeboat_00
    0x771F_3F79_D380_15C0, // s_f_x_kl_policeboat_00
    0x7B01_DF10_13D9_F4D7, // s_m_x_vb_policebike_00
    0x7D20_4229_0C62_83EF, // s_m_x_vc_policehelicopter_00
    0x83D0_A21E_7FFB_CD25, // s_f_x_vd_policebike_00
    0x887D_7A64_9088_4A6D, // s_m_x_lx_policehelicopter_00
    0x8B7C_3775_D51A_D4D4, // s_f_x_lx_policedispatch_00
    0x8D0A_B576_0482_38D2, // s_f_x_vd_policeairport_00
    0x905A_7874_6780_8668, // s_m_x_vc_policedispatch_00
    0x9415_8A5F_6B0C_450A, // s_m_x_vb_policedispatch_00
    0x94D0_7EF2_A436_A0D3, // s_f_x_kc_policeboat_00
    0x95B5_EA04_9863_CC93, // s_m_x_lc_policeambient_00
    0x98DE_1B2A_94C0_E721, // s_m_x_bv_policeambient_00
    0x9A48_388B_0AD1_E29F, // s_m_x_pg_policeambient_00
    0x9DF4_06F1_4714_7EED, // s_f_x_ca_policeboat_00
    0x9FE4_6B49_F4D9_A5EA, // s_f_x_ca_policedispatch_00
    0xA18B_A334_EBDA_2C28, // s_m_x_vd_policeairporttacticallight_00
    0xABF1_E920_8E7F_21EA, // s_m_x_pg_policedispatch_00
    0xB16C_FC62_94DB_BBDC, // s_m_x_vc_policebike_00
    0xB626_FC18_5E06_8812, // s_m_x_lc_policedispatch_00
    0xB6CC_503E_51E6_0839, // s_m_x_ab_policeboat_00
    0xBC5F_27FD_146C_4DC7, // s_m_x_ws_policedispatch_00
    0xBFD1_19ED_676E_D92E, // s_f_x_vd_policeboat_00
    0xC371_0A82_6B81_4AD4, // s_f_x_lc_policeambient_00
    0xC92A_7B24_E328_1567, // s_m_x_lx_policelighttactical_00
    0xC982_0854_0E81_0ABA, // s_f_x_lc_policeboat_00
    0xCD43_F959_09C7_5EBE, // s_f_x_kc_policedispatch_00
    0xCD6D_E099_0EEE_91C2, // s_f_x_ha_policedispatch_00
    0xD65C_E02A_47B2_4B92, // s_m_x_ca_policeboat_00
    0xD751_4B92_6F90_F07D, // s_f_x_vc_policedispatch_00
    0xD76B_8C48_6AFE_330F, // s_f_x_mc_policeambient_00
    0xD958_FF6A_147A_4DFC, // s_m_x_bv_policedispatch_00
    0xDAAC_0EF7_3E8C_7CE7, // s_m_x_pg_policeboat_00
    0xDFF4_7734_7FAC_5072, // s_f_x_vc_policebike_00
    0xE0D2_27A4_4387_B3E9, // s_f_x_ab_policedispatch_00
    0xE101_F0C4_12D9_9452, // s_m_x_kc_policehelicopter_00
    0xE309_3586_4A8F_DB5A, // s_m_x_aa_armoredswat_00
    0xE666_670D_0D08_27CF, // s_m_x_vd_policehelicopter_00
    0xE91A_0B19_5DB4_537F, // s_m_x_wb_policedispatch_00
    0xEAF0_F930_68C2_2048, // s_m_x_ha_policeambient_00
    0xED75_019E_C9F6_E151, // s_f_x_ca_policeambient_00
    0xEF6B_3FFB_9C2F_C569, // s_f_x_vb_policebike_00
    0xF3DE_794C_9BFD_8990, // s_m_x_aa_lightarmoredswat_00
    0xF77B_9AF8_AFF2_D484, // s_m_x_mc_policehelicopter_00
    0xF9F1_5F93_B83E_E75D, // s_f_x_vb_policebeach_00
    0xFB38_739E_1536_B27F, // s_m_x_ab_policedispatch_00
    0xFCD7_E3A6_DE7A_1CA3, // s_m_x_mc_policeambient_00
];

/// `extra`: the `police_ped_models` of the `.ini`.
pub fn is_police_ped(model_key: u64, extra: &[u64]) -> bool {
    POLICE_PED_KEYS.binary_search(&model_key).is_ok() || extra.contains(&model_key)
}

/// Closer than this (m) a watcher always counts, whatever the trace says.
const ALWAYS_SEEN_M: f32 = 4.0;
/// Half-FOV of a policeman on foot (`cos(75°)` ≈ 150° total cone); anything behind his shoulders is ignored.
const POLICE_FOV_MIN_COS: f32 = 0.2588;
const FLAG_COMBOS: [(bool, bool); 4] = [(true, false), (false, false), (true, true), (false, true)];

/// Whether a policeman standing at `watcher` with unit `forward` faces `target` (or is close enough
/// to notice regardless). Invalid or non-unit forward vectors return `true` so a bad read never blinds him.
pub fn is_facing_ped(watcher: Vec3, forward: Vec3, target: Vec3) -> bool {
    if watcher.dist(target) <= ALWAYS_SEEN_M {
        return true;
    }
    if !forward.x.is_finite() || !forward.y.is_finite() {
        return true;
    }
    let fwd_sq = forward.x * forward.x + forward.y * forward.y;
    let dx = target.x - watcher.x;
    let dy = target.y - watcher.y;
    let dir_sq = dx * dx + dy * dy;
    if !(1e-4..=2.25).contains(&fwd_sq) || dir_sq < 1e-4 {
        return true;
    }
    let dot = forward.x * dx + forward.y * dy;
    dot >= POLICE_FOV_MIN_COS * (fwd_sq * dir_sq).sqrt()
}

/// The trace stops short of the watcher (`standoff`), so that its own body never blocks it.
pub fn trace_end(car: Vec3, watcher: Vec3, eye_height: f32, standoff: f32) -> Vec3 {
    let (dx, dy) = (car.x - watcher.x, car.y - watcher.y);
    let d = (dx * dx + dy * dy).sqrt();
    let k = if d > 0.01 { (standoff / d).min(1.0) } else { 0.0 };
    Vec3::new(watcher.x + dx * k, watcher.y + dy * k, watcher.z + eye_height)
}

#[derive(Debug, Default)]
pub struct LineOfSight {
    flags: Option<(bool, bool)>,
}

impl LineOfSight {
    /// Once per session, from a scan with the car standing on the ground.
    pub fn calibrate(&mut self, rt: &NativeRuntime, veh: Entity, veh_pos: Vec3) {
        if self.flags.is_some() || !veh.is_valid() || !veh_pos.is_finite_valid() {
            return;
        }
        let up = Vec3::new(veh_pos.x, veh_pos.y, veh_pos.z + 3.0);
        let down = Vec3::new(veh_pos.x, veh_pos.y, veh_pos.z - 12.0);
        self.flags = FLAG_COMBOS.into_iter().find(|&(a, b)| {
            rt.has_clear_los_to_coord(veh, up, a, b) == Some(true)
                && rt.has_clear_los_to_coord(veh, down, a, b) == Some(false)
        });
        if let Some(f) = self.flags {
            log_line(format_args!("line of sight calibrated: flags={f:?}"));
        }
    }

    /// Whether `watcher` sees the car (`true` while not calibrated).
    pub fn sees(&self, rt: &NativeRuntime, veh: Entity, veh_pos: Vec3, watcher: Vec3, eye_height: f32, standoff: f32) -> bool {
        watcher.dist(veh_pos) <= ALWAYS_SEEN_M || self.is_clear(rt, veh, trace_end(veh_pos, watcher, eye_height, standoff))
    }

    /// Nothing between the car and `to` (`true` while not calibrated).
    pub fn is_clear(&self, rt: &NativeRuntime, veh: Entity, to: Vec3) -> bool {
        self.flags.is_none_or(|(a, b)| rt.has_clear_los_to_coord(veh, to, a, b) != Some(false))
    }
}

