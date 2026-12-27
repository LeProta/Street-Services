// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Native Rockstar bottom-right UI prompt stack (`HUD::_UI_PROMPT_*`) for the game.
//!
//! Renders every choice directly in the game's native bottom-right prompt stack (with native
//! keyboard & gamepad glyphs drawn by the engine):
//! - `WaitingNearby`: Hail (`INPUT_VEH_HORN`)
//! - `LeaningAtWindow`: Accept (`INPUT_GAME_MENU_ACCEPT`) / Decline (`INPUT_GAME_MENU_CANCEL`)
//! - `ServiceMenu`: the three services with their price, each on its own button, + Decline (`CANCEL`)
//! - `PostServiceChat`: 2 reply tones (`Sympathy` on `ACCEPT` / `Sarcasm` + exit on `CANCEL`)
//! - `InService`: Quit (`CANCEL`)
//!
//! Uses prologue-verified literal UTF-8 setter (`+0x29E8D30` + `+0x56C66E0`) with automatic
//! fallback to verified localized `IB_*` GXT2 hashes via `UI_PROMPT_SET_TEXT_HASH`.

use std::time::{Duration, Instant};

use crate::bootstrap::{NativeRuntime, native_id};
use crate::config::Config;
use crate::dialogues::{GameLang, chat_tone_label};
use crate::economy::{ServiceQuote, ServiceTier};
use crate::vehicle_interaction::{ChatTone, EncounterPhase, FrameTriggers, single_service};
use crate::{log_line, log_once};

/// Verified localized button prompt fallback label hashes.
pub mod label {
    pub const IB_ACCEPT: u32 = 0x4F4A_6B0E;
    pub const IB_DECLINE: u32 = 0x1DC4_BA7F;
    pub const IB_SELECT: u32 = 0xD7ED_7F0C;
    pub const IB_QUIT: u32 = 0x02B0_18E2;
}

/// Overridable `INPUT_*` control action hashes for every native prompt slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptActions {
    pub horn: u32,
    pub accept: u32,
    pub standard: u32,
    pub deluxe: u32,
    pub cancel: u32,
}

impl PromptActions {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            horn: cfg.pad_horn_hash,
            accept: cfg.pad_accept_hash,
            standard: cfg.menu_standard_hash,
            deluxe: cfg.menu_deluxe_hash,
            cancel: cfg.pad_cancel_hash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptGroup {
    Hidden,
    WaitingNearby,
    LeaningAtWindow,
    ServiceMenu,
    PostServiceChat,
    InService,
    /// While he looks for a place, stopped where it does not suit: he may still get out.
    QuitOnly,
}

impl PromptGroup {
    pub fn for_phase(phase: EncounterPhase, near_npc: bool) -> Self {
        match phase {
            EncounterPhase::WaitingForHail if near_npc => Self::WaitingNearby,
            EncounterPhase::LeaningOnCar => Self::LeaningAtWindow,
            EncounterPhase::ServiceSelection => Self::ServiceMenu,
            EncounterPhase::PostServiceChat => Self::PostServiceChat,
            EncounterPhase::InService => Self::InService,
            _ => Self::Hidden,
        }
    }
}

/// Car actions on the buttons of a menu (`data/control/common.rpf`): blocked while any choice is up, so that a
/// press only makes it (only those of the Quit button when it is alone on the way), and in service too: the button of the choice may still be down (no door half opened). A: handbrake; B or X, by pad layout: duck, headlights; X: camera; Y: exit, enter; plus world context prompts (e.g. gas station service) so menu Accept wins.
const HANDBRAKE: u32 = 0x65D2_4C98;
const DUCK: u32 = 0x5B36_90F2;
const HEADLIGHTS: u32 = 0xDE54_E22B;
const NEXT_CAMERA: u32 = 0x7F8D_09B8;
const VEH_EXIT: u32 = 0xFEFA_B9B4;
const ENTER: u32 = 0xCEFD_9220;
const INTERACTION_MENU: u32 = 0xCC51_0E59;
const CONTEXT: u32 = 0xB73B_CA77;
const CONTEXT_SECONDARY: u32 = 0xF19B_E385;
/// During the act every other car and on-foot action too (`joaat` of the `INPUT_*` names, a door was still half
/// opened from the act, key not logged): drive, steer, fire, aim, weapon, radio, roof, seat shuffle, special,
/// look behind, cinematic camera, wheels, interaction, context and reload. Looking around stays free.
const IN_SERVICE: [u32; 44] = [
    HANDBRAKE, DUCK, HEADLIGHTS, NEXT_CAMERA, VEH_EXIT, ENTER,
    0x5B9F_D4E2, 0x6E1F_639B, 0xF1E2_852C, 0x8A81_C00C, 0x9DF5_4706, 0x97A8_FD98, // accelerate, brake, steer
    0xF433_0038, 0xF1C3_41BA, 0xD7CA_FCEF, 0xEE28_04D0, 0x27AD_4433, // vehicle fire and aim
    0xCAE9_B017, 0xD3D7_6761, 0x22E0_F7E7, 0x9785_CE13, 0xF7FA_2DDC, 0x0A94_C4FF, 0x4915_AC0A, // look behind, cinematic, radio
    0x889A_626F, 0x0C97_BAC7, 0x3E7C_F9A4, 0xC708_3798, 0x4939_19DB, 0xA211_7C9A, 0x55AC_04E5, // weapon, roof, shuffle, special, drive look
    0x07CE_1E61, 0x0283_C582, 0xF84F_A74F, 0x080B_8809, 0xC708_43F0, 0x8601_EC91, 0x972F_8D1E, // on-foot fire, aim, weapons, character wheel
    INTERACTION_MENU, 0xCEE1_2B50, CONTEXT, CONTEXT_SECONDARY, 0x7384_6677, 0xE30C_D707, // interaction, ability, context, detonate, reload
];

impl PromptGroup {
    pub fn blocked_controls(self) -> &'static [u32] {
        match self {
            Self::Hidden | Self::WaitingNearby => &[],
            Self::QuitOnly => &[DUCK, HEADLIGHTS],
            Self::InService => &IN_SERVICE,
            _ => &[HANDBRAKE, DUCK, HEADLIGHTS, NEXT_CAMERA, VEH_EXIT, ENTER, INTERACTION_MENU, CONTEXT, CONTEXT_SECONDARY],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PromptSpec {
    action_hash: u32,
    fallback_hash: u32,
    enabled: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptEvents {
    pub hail_pressed: bool,
    pub slot0_pressed: bool,
    pub slot1_pressed: bool,
    pub slot2_pressed: bool,
    pub cancel_pressed: bool,
}

/// Maps native bottom-right prompt button edges onto the pure `EncounterMachine` [`FrameTriggers`],
/// enforcing `affordable_mask` so unaffordable service tiers can never be triggered.
pub fn apply_prompt_events(
    phase: EncounterPhase,
    affordable_mask: u8,
    ev: PromptEvents,
    triggers: &mut FrameTriggers,
) {
    match phase {
        EncounterPhase::WaitingForHail => {
            if ev.hail_pressed {
                triggers.hail_pressed = true;
            }
        }
        EncounterPhase::LeaningOnCar => {
            if ev.slot0_pressed {
                triggers.menu_confirm = true;
            }
            if ev.cancel_pressed {
                triggers.cancel_pressed = true;
            }
        }
        EncounterPhase::ServiceSelection => {
            triggers.cancel_pressed |= ev.cancel_pressed;
            triggers.quick_slot =
                single_service([ev.slot0_pressed, ev.slot1_pressed, ev.slot2_pressed], affordable_mask);
        }
        EncounterPhase::PostServiceChat => {
            if ev.slot0_pressed {
                triggers.quick_slot = Some(ServiceTier::Quick); // index 0: Sympathy (continue)
            }
            if ev.cancel_pressed {
                triggers.cancel_pressed = true; // Sarcasm + exit
            }
        }
        EncounterPhase::InService | EncounterPhase::SeekingSeclusion if ev.cancel_pressed => triggers.cancel_pressed = true,
        _ => {}
    }
}

/// Formats localized native prompt labels for each group.
pub fn hail_label(lang: GameLang) -> &'static str {
    match lang {
        GameLang::En => "Hail",
        GameLang::Fr => "Appeler",
        GameLang::Es => "Llamar",
        GameLang::De => "Rufen",
        GameLang::It => "Chiama",
        GameLang::Pt => "Chamar",
        GameLang::Pl => "Zawołaj",
        GameLang::Ru => "Позвать",
        GameLang::Ja => "呼ぶ",
        GameLang::Ko => "부르기",
        GameLang::ZhHans => "招呼",
        GameLang::ZhHant => "招呼",
    }
}

pub fn accept_label(lang: GameLang) -> &'static str {
    match lang {
        GameLang::En => "Accept",
        GameLang::Fr => "Accepter",
        GameLang::Es => "Aceptar",
        GameLang::De => "Annehmen",
        GameLang::It => "Accetta",
        GameLang::Pt => "Aceitar",
        GameLang::Pl => "Zgódź się",
        GameLang::Ru => "Принять",
        GameLang::Ja => "受け入れる",
        GameLang::Ko => "수락하기",
        GameLang::ZhHans => "接受",
        GameLang::ZhHant => "接受",
    }
}

pub fn decline_label(lang: GameLang) -> &'static str {
    match lang {
        GameLang::En => "Decline",
        GameLang::Fr => "Refuser",
        GameLang::Es => "Rechazar",
        GameLang::De => "Ablehnen",
        GameLang::It => "Rifiuta",
        GameLang::Pt => "Recusar",
        GameLang::Pl => "Odmów",
        GameLang::Ru => "Отказаться",
        GameLang::Ja => "断る",
        GameLang::Ko => "거절하기",
        GameLang::ZhHans => "拒绝",
        GameLang::ZhHant => "拒絕",
    }
}

pub fn quit_label(lang: GameLang) -> &'static str {
    match lang {
        GameLang::En => "Quit",
        GameLang::Fr => "Quitter",
        GameLang::Es => "Salir",
        GameLang::De => "Beenden",
        GameLang::It => "Esci",
        GameLang::Pt => "Sair",
        GameLang::Pl => "Zrezygnuj",
        GameLang::Ru => "Прекратить",
        GameLang::Ja => "やめる",
        GameLang::Ko => "그만두기",
        GameLang::ZhHans => "退出",
        GameLang::ZhHant => "退出",
    }
}

pub fn format_service_prompt_label(quote: ServiceQuote, lang: GameLang) -> String {
    format!("{} (${})", quote.tier.label(lang), quote.price)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SyncSignature {
    group: PromptGroup,
    actions: PromptActions,
    lang: GameLang,
    prices: [i64; 3],
    affordable_mask: u8,
}

const MAX_SLOTS: usize = 4;
/// A prompt the game refused is asked for again after this long, a few times.
const RETRY: Duration = Duration::from_secs(1);
/// Interval between handle-validity health checks on live prompts.
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_RETRIES: u8 = 5;

pub struct PromptController {
    active_group: PromptGroup,
    last_sig: Option<SyncSignature>,
    /// Slot roles:
    /// - `WaitingNearby`: `[0]=hail`
    /// - `LeaningAtWindow`: `[0]=accept, [3]=cancel`
    /// - `ServiceMenu`: `[0..=2]=Quick, Standard, Deluxe, [3]=decline`
    /// - `PostServiceChat`: `[0]=sympathy (continue), [3]=sarcasm (exit)`
    /// - `InService`: `[3]=quit`
    handles: [i32; MAX_SLOTS],
    slot_enabled: [bool; MAX_SLOTS],
    slot_actions: [u32; MAX_SLOTS],
    active_action_hashes: Vec<u32>,
    enabled_action_hashes: Vec<u32>,
    logged_init: bool,
    supported: bool,
    /// When the game last refused or dropped one of them.
    refused: Option<Instant>,
    /// Last time live handles were validated via `UI_PROMPT_IS_VALID` / `IS_ENABLED`.
    last_health_check: Option<Instant>,
    retries: u8,
}

impl PromptController {
    pub fn new() -> Self {
        Self {
            active_group: PromptGroup::Hidden,
            last_sig: None,
            handles: [0; MAX_SLOTS],
            slot_enabled: [false; MAX_SLOTS],
            slot_actions: [0; MAX_SLOTS],
            active_action_hashes: Vec::with_capacity(MAX_SLOTS),
            enabled_action_hashes: Vec::with_capacity(MAX_SLOTS),
            logged_init: false,
            supported: true,
            refused: None,
            last_health_check: None,
            retries: 0,
        }
    }

    /// Control action hashes currently bound to visible native prompts (never pass to `DISABLE_CONTROL_ACTION`).
    pub fn active_actions(&self) -> &[u32] {
        &self.active_action_hashes
    }

    /// Control action hashes currently bound to enabled native prompts (safe to claim exclusively in menus).
    pub fn enabled_actions(&self) -> &[u32] {
        &self.enabled_action_hashes
    }

    fn has_required_natives(rt: &NativeRuntime) -> bool {
        rt.has_native(native_id::UI_PROMPT_REGISTER_BEGIN)
            && rt.has_native(native_id::UI_PROMPT_REGISTER_END)
            && rt.has_native(native_id::UI_PROMPT_DELETE)
            && rt.has_native(native_id::UI_PROMPT_SET_CONTROL_ACTION)
            && rt.has_native(native_id::UI_PROMPT_SET_TEXT_HASH)
            && rt.has_native(native_id::UI_PROMPT_SET_ENABLED)
            && rt.has_native(native_id::UI_PROMPT_SET_VISIBLE)
    }

    fn register_prompt(
        rt: &NativeRuntime,
        spec: PromptSpec,
        literal_label: &str,
        prio: i32,
    ) -> (i32, i32, bool) {
        if spec.action_hash == 0 {
            return (0, 0, false);
        }
        let handle = rt.call_i32(native_id::UI_PROMPT_REGISTER_BEGIN, &[]);
        if handle == 0 {
            return (0, 0, false);
        }
        let ctrl_ok = rt.call_i32(
            native_id::UI_PROMPT_SET_CONTROL_ACTION,
            &[handle as u32 as u64, spec.action_hash as u64],
        );
        rt.call_void(
            native_id::UI_PROMPT_SET_TEXT_HASH,
            &[handle as u32 as u64, spec.fallback_hash as u64],
        );
        if rt.has_native(native_id::UI_PROMPT_SET_PRIORITY) {
            rt.call_void(
                native_id::UI_PROMPT_SET_PRIORITY,
                &[handle as u32 as u64, prio as u32 as u64],
            );
        }
        if rt.has_native(native_id::UI_PROMPT_SET_TRANSPORT_MODE) {
            rt.call_void(
                native_id::UI_PROMPT_SET_TRANSPORT_MODE,
                &[handle as u32 as u64, 0],
            );
        }
        if rt.has_native(native_id::UI_PROMPT_SET_STANDARD_MODE) {
            rt.call_void(
                native_id::UI_PROMPT_SET_STANDARD_MODE,
                &[handle as u32 as u64, 1],
            );
        }
        rt.call_void(native_id::UI_PROMPT_REGISTER_END, &[handle as u32 as u64]);
        // Override the GXT2 hash with our exact UTF-8 label (e.g. "Express ($80)"); if the
        // prologue-guarded literal setter is unavailable, the native `IB_*` hash stays cleanly.
        let text_ok = rt.prompt_set_literal_text(handle, literal_label);
        rt.call_void(
            native_id::UI_PROMPT_SET_ENABLED,
            &[handle as u32 as u64, u64::from(spec.enabled)],
        );
        rt.call_void(native_id::UI_PROMPT_SET_VISIBLE, &[handle as u32 as u64, 1]);
        (handle, ctrl_ok, text_ok)
    }

    fn delete_all(&mut self, rt: &NativeRuntime) {
        for h in &mut self.handles {
            if *h != 0 {
                let valid = !rt.has_native(native_id::UI_PROMPT_IS_VALID)
                    || rt.call_bool(native_id::UI_PROMPT_IS_VALID, &[*h as u32 as u64]);
                if valid {
                    rt.call_void(native_id::UI_PROMPT_DELETE, &[*h as u32 as u64]);
                }
                *h = 0;
            }
        }
        self.slot_enabled = [false; MAX_SLOTS];
        self.slot_actions = [0; MAX_SLOTS];
        self.active_action_hashes.clear();
        self.enabled_action_hashes.clear();
    }

    /// Synchronizes the native bottom-right prompt stack whenever the group, actions, language,
    /// prices, or affordability mask changes.
    pub fn sync_phase(
        &mut self,
        rt: &NativeRuntime,
        group: PromptGroup,
        actions: PromptActions,
        lang: GameLang,
        quotes: [ServiceQuote; 3],
        affordable_mask: u8,
    ) {
        if !self.supported {
            return;
        }
        if !self.logged_init {
            self.logged_init = true;
            self.supported = Self::has_required_natives(rt);
            log_line(format_args!(
                "ui_prompts: native _UI_PROMPT_* bridge available={}",
                self.supported
            ));
            if !self.supported {
                return;
            }
        }

        let sig = SyncSignature {
            group,
            actions,
            lang,
            prices: [quotes[0].price, quotes[1].price, quotes[2].price],
            affordable_mask: if group == PromptGroup::ServiceMenu {
                affordable_mask & 0b111
            } else {
                0b111
            },
        };
        if self.last_sig.as_ref() != Some(&sig) {
            self.retries = MAX_RETRIES;
            self.last_health_check = None;
        } else if self.retries > 0 && self.refused.is_some_and(|t| t.elapsed() >= RETRY) {
            self.retries -= 1;
        } else {
            // Periodically re-assert or recover if the game silently invalidated or disabled a live prompt handle.
            let check_due = self
                .last_health_check
                .is_none_or(|t| t.elapsed() >= HEALTH_CHECK_INTERVAL);
            let check_valid = rt.has_native(native_id::UI_PROMPT_IS_VALID);
            let check_enabled = rt.has_native(native_id::UI_PROMPT_IS_ENABLED);
            let mut dropped = false;
            if check_due && group != PromptGroup::Hidden && (check_valid || check_enabled) {
                let mut re_enabled = false;
                for i in 0..MAX_SLOTS {
                    let h = self.handles[i];
                    if h == 0 {
                        continue;
                    }
                    if check_valid && !rt.call_bool(native_id::UI_PROMPT_IS_VALID, &[h as u32 as u64]) {
                        dropped = true;
                        break;
                    }
                    if self.slot_enabled[i]
                        && check_enabled
                        && !rt.call_bool(native_id::UI_PROMPT_IS_ENABLED, &[h as u32 as u64])
                    {
                        re_enabled = true;
                        log_once(
                            0x501A_0020 ^ (i as u64),
                            format_args!("ui_prompts: slot {i} disabled by game (group={group:?}), re-enabling"),
                        );
                        rt.call_void(native_id::UI_PROMPT_SET_ENABLED, &[h as u32 as u64, 1]);
                        rt.call_void(native_id::UI_PROMPT_SET_VISIBLE, &[h as u32 as u64, 1]);
                    }
                }
                if !dropped && !re_enabled {
                    self.last_health_check = Some(Instant::now());
                }
            }
            if dropped {
                let can_retry_now = self.refused.is_none_or(|t| t.elapsed() >= RETRY);
                if self.retries > 0 && can_retry_now {
                    self.retries -= 1;
                    self.last_health_check = None;
                    log_line(format_args!(
                        "ui_prompts: handle dropped by game (group={group:?} handles={:?}), re-registering",
                        self.handles
                    ));
                } else {
                    // Clear dead handles and mark refused so spare keyboard keys activate and backoff applies.
                    self.delete_all(rt);
                    if self.refused.is_none() {
                        self.refused = Some(Instant::now());
                    }
                    return;
                }
            } else {
                return;
            }
        }
        self.refused = None;
        self.last_health_check = None;

        self.delete_all(rt);
        self.active_group = group;
        self.last_sig = Some(sig);

        // Priority enum in game_scarlett_master.exe (`0x61A0AC0`, 5 entries):
        // 0 = -1, 1 = 0 (Low), 2 = 1000 (Normal), 3 = 2000 (High), 4 = 3000 (VeryHigh/Max).
        // Ambient hail stays Normal (2) so world prompts win before an encounter; active
        // encounter menus use Max (4) so Accept/Decline beat competing world prompts (e.g. gas pump).
        let prio = if group == PromptGroup::WaitingNearby { 2 } else { 4 };
        let mut set_ctrl = [0i32; MAX_SLOTS];
        let mut set_text = [false; MAX_SLOTS];
        let mut push_slot = |idx: usize, spec: PromptSpec, text: &str| {
            let (h, ctrl_ok, text_ok) = Self::register_prompt(rt, spec, text, prio);
            self.handles[idx] = h;
            set_ctrl[idx] = ctrl_ok;
            set_text[idx] = text_ok;
            self.slot_enabled[idx] = h != 0 && spec.enabled;
            self.slot_actions[idx] = if h != 0 { spec.action_hash } else { 0 };
            if h == 0 && spec.action_hash != 0 {
                self.refused = Some(Instant::now());
            }
            if h != 0 && spec.action_hash != 0 {
                if !self.active_action_hashes.contains(&spec.action_hash) {
                    self.active_action_hashes.push(spec.action_hash);
                }
                if spec.enabled && !self.enabled_action_hashes.contains(&spec.action_hash) {
                    self.enabled_action_hashes.push(spec.action_hash);
                }
            }
        };

        match group {
            PromptGroup::Hidden => {}
            PromptGroup::WaitingNearby => {
                push_slot(
                    0,
                    PromptSpec {
                        action_hash: actions.horn,
                        fallback_hash: label::IB_ACCEPT,
                        enabled: true,
                    },
                    hail_label(lang),
                );
            }
            PromptGroup::LeaningAtWindow => {
                push_slot(
                    0,
                    PromptSpec {
                        action_hash: actions.accept,
                        fallback_hash: label::IB_ACCEPT,
                        enabled: true,
                    },
                    accept_label(lang),
                );
                push_slot(
                    3,
                    PromptSpec {
                        action_hash: actions.cancel,
                        fallback_hash: label::IB_DECLINE,
                        enabled: true,
                    },
                    decline_label(lang),
                );
            }
            PromptGroup::ServiceMenu => {
                for (i, action_hash) in [actions.accept, actions.standard, actions.deluxe].into_iter().enumerate() {
                    push_slot(
                        i,
                        PromptSpec {
                            action_hash,
                            fallback_hash: label::IB_SELECT,
                            enabled: affordable_mask & (1 << i) != 0,
                        },
                        &format_service_prompt_label(quotes[i], lang),
                    );
                }
                push_slot(
                    3,
                    PromptSpec {
                        action_hash: actions.cancel,
                        fallback_hash: label::IB_DECLINE,
                        enabled: true,
                    },
                    decline_label(lang),
                );
            }
            PromptGroup::PostServiceChat => {
                // 2 options only: Sympathy (`ACCEPT`) continues, Sarcasm (`CANCEL`) replies and exits.
                push_slot(
                    0,
                    PromptSpec {
                        action_hash: actions.accept,
                        fallback_hash: label::IB_SELECT,
                        enabled: true,
                    },
                    chat_tone_label(ChatTone::Sympathy, lang),
                );
                push_slot(
                    3,
                    PromptSpec {
                        action_hash: actions.cancel,
                        fallback_hash: label::IB_QUIT,
                        enabled: true,
                    },
                    chat_tone_label(ChatTone::Sarcasm, lang),
                );
            }
            PromptGroup::InService | PromptGroup::QuitOnly => {
                push_slot(
                    3,
                    PromptSpec {
                        action_hash: actions.cancel,
                        fallback_hash: label::IB_QUIT,
                        enabled: true,
                    },
                    quit_label(lang),
                );
            }
        }

        if group != PromptGroup::Hidden {
            let valid: [Option<bool>; MAX_SLOTS] = self.handles.map(|h| {
                (h != 0 && rt.has_native(native_id::UI_PROMPT_IS_VALID))
                    .then(|| rt.call_bool(native_id::UI_PROMPT_IS_VALID, &[h as u32 as u64]))
            });
            let enabled_q: [Option<bool>; MAX_SLOTS] = self.handles.map(|h| {
                (h != 0 && rt.has_native(native_id::UI_PROMPT_IS_ENABLED))
                    .then(|| rt.call_bool(native_id::UI_PROMPT_IS_ENABLED, &[h as u32 as u64]))
            });
            log_line(format_args!(
                "ui_prompts: group={group:?} handles={:?} enabled={:?} set_ctrl={set_ctrl:?} set_text={set_text:?} valid={valid:?} enabled_q={enabled_q:?} mask={affordable_mask:#05b}",
                self.handles, self.slot_enabled
            ));
        }
    }

    /// The choices are read from the game's actions, on the press. A prompt reports the same press again on its
    /// release: it is only asked when the actions are not read.
    pub fn reads_actions(rt: &NativeRuntime, cfg: &Config) -> bool {
        cfg.use_gamepad_controls && rt.has_native(native_id::IS_CONTROL_JUST_PRESSED)
    }

    /// The menus cannot be answered with the game's own buttons: `cancel_key` and Enter stand in for them.
    pub fn needs_spare_keys(&self, rt: &NativeRuntime, cfg: &Config) -> bool {
        let why = if !self.supported {
            "the native prompts are missing"
        } else if self.refused.is_some() {
            "the game refused a prompt"
        } else if cfg.pad_accept_hash == 0 || cfg.pad_cancel_hash == 0 {
            "no accept or cancel action in the settings"
        } else if !Self::reads_actions(rt, cfg) && !rt.has_native(native_id::UI_PROMPT_IS_JUST_PRESSED) {
            "the prompts cannot be read"
        } else {
            return false;
        };
        log_once(0x501A_0010, format_args!("ui_prompts: {why}; cancel_key and Enter answer the menus"));
        true
    }

    pub fn poll_events(&self, rt: &NativeRuntime, cfg: &Config) -> PromptEvents {
        if Self::reads_actions(rt, cfg) || !self.supported || !rt.has_native(native_id::UI_PROMPT_IS_JUST_PRESSED) {
            return PromptEvents::default();
        }
        let pressed = |idx: usize| -> bool {
            self.handles[idx] != 0
                && self.slot_enabled[idx]
                && rt.call_bool(
                    native_id::UI_PROMPT_IS_JUST_PRESSED,
                    &[self.handles[idx] as u32 as u64],
                )
        };
        if self.active_group == PromptGroup::WaitingNearby {
            PromptEvents {
                hail_pressed: pressed(0),
                ..PromptEvents::default()
            }
        } else {
            PromptEvents {
                hail_pressed: false,
                slot0_pressed: pressed(0),
                slot1_pressed: pressed(1),
                slot2_pressed: pressed(2),
                cancel_pressed: pressed(3),
            }
        }
    }

    pub fn clear(&mut self, rt: &NativeRuntime) {
        if !self.supported {
            self.active_group = PromptGroup::Hidden;
            self.last_sig = None;
            self.active_action_hashes.clear();
            self.enabled_action_hashes.clear();
            return;
        }
        self.delete_all(rt);
        self.active_group = PromptGroup::Hidden;
        self.last_sig = None;
    }
}

