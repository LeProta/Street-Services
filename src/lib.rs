// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Standalone native DLL (`street_services.dll`) for the game.
//!
//! Architecture modules:
//! - `bootstrap`           : Finds the game (scan, DLL notification) + chained one-shot `mainCRTStartup` trampoline,
//!   `VirtualQuery` guards, detour engine, `.pdata`/`.text` native scanner,
//!   script-thread tick hook (`PLAYER_PED_ID`), prompt literal bridge, pool scanner.
//! - `config`              : Hot-reloadable `play\mods\street_services.ini`.
//! - `zones`               : Leonida districts (verified map coordinates), night window & weather filter.
//! - `npc_spawn`           : Non-blocking async `CREATE_PED_ASYNC` pipeline with zone-dressed female models.
//! - `vehicle_interaction` : GTA-style encounter state machine, 64-bit vehicle classifier, seclusion & police tension.
//! - `anim_bridge`         : source -> game skeleton retargeting map, external clip manifest & safe native playback.
//! - `camera_fp`           : Outside shot of the talk at the car window.
//! - `world_watch`         : Police on foot and calibrated line of sight (witnesses, police).
//! - `reputation`          : Client memory kept between sessions (rank, discount, lasting recharge bonus).
//! - `events`              : Mugger ambush around a parked encounter.
//! - `economy`             : Verified wallet read/debit (`local_inventory`/`pay_out`), tier pricing & recovery buffs.

mod acoustics;
mod anim_bridge;
mod bootstrap;
mod camera_fp;
mod clips;
mod config;
mod dialogues;
mod economy;
mod events;
mod held;
mod ini_update;
mod lips;
mod listener;
mod npc_spawn;
mod prompts;
mod reputation;
mod rumble;
mod spots;
mod street_watch;
mod vehicle_interaction;
mod voice_pack;
mod voice_stream;
mod walk;
mod world_watch;
mod zones;

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::anim_bridge::{AnimController, AnimPhase, SceneStage, ScriptedAnimDesc, head_bone_id};
use crate::bootstrap::{Entity, LocalInputTracker, NativeRuntime, Vec3, joaat, native_id};
use crate::camera_fp::WindowShot;
use crate::config::HotConfig;
use crate::dialogues::{
    DialogueDirector, DialogueMoment, GameLang, PlayerLine, StreetScene, Turn, VoiceCue, abort_moment, blow_moment,
    abort_player_line, chat_player_line,
};
use crate::economy::{
    LootTracker, PaymentOutcome, RecoveryTracker, ServiceTier, build_menu_quotes, can_credit_wallet,
    charge_wallet_cash, credit_wallet_cash, loot_base_from_roll, pickpocket_amount, query_wallet_cash,
};
use crate::events::{Ambush, ambush_chance};
use crate::reputation::{ClientEvent, ClientRank, Reputation};
use crate::npc_spawn::{
    ActiveStreetNpc, HEADING_TURN_RATE_RAD_S, HOME_TURN_MAX_SECS, NpcSpawner, TURN_MAX_SPEED_MPS, POST_RETURN_COOLDOWN_SECS, RETURN_HOME_ARRIVE_DIST_M,
    RETURN_HOME_TIMEOUT_SECS, ReturnHomeStep, first_always_comes, is_lean_pose, launch_seed, phone_pose, pose_at_home, release_npc, step_return_home, turn_heading_step, window_lean_heading,
};
use crate::prompts::{PromptActions, PromptController, PromptGroup, apply_prompt_events};
use crate::listener::{Listener, gameplay_camera_axes, is_cabin_muffled};
use crate::street_watch::{Alarm, DamageWatch, PlayerState, Released, StreetDanger, addresses, danger_near, follow_released, scene_near, stares_at, watch_released};
use crate::vehicle_interaction::{
    AbortReason, ChatTone, EncounterPhase, GiveUpReason, InteractionController, MachineCommand, Parting,
    VehicleTier, WarnKind, classify_vehicle_model, compute_window_door_offset,
    pick_best_window_side, suspension_amplitude, suspension_frequency,
    suspension_pulse, tracked_keys, may_hail, would_refuse, EncounterSnapshot,
};
use crate::voice_pack::VoicePack;
use crate::walk::{Order, WALK_MPS, Walk};
use crate::zones::{ZoneDef, resolve_zone, street_closed};

/// Verified `player_lucia` model keys (`name64` variants and `joaat` form).
/// The original game's `mini@prostitutes@sexnorm_veh` `_male` driver clips are anatomically rigged for Jason.
const LUCIA_MODEL_NAME64: u64 = 0xA6B9_10D6_4A40_0959;
const LUCIA_MODEL_NAME64_1021: u64 = 0x6B13_B6B4_3F95_9856;
const LUCIA_MODEL_JOAAT: u64 = 0xD058_819F;

fn is_lucia_model_key(key: u64) -> bool {
    key == LUCIA_MODEL_NAME64 || key == LUCIA_MODEL_NAME64_1021 || key == LUCIA_MODEL_JOAAT
}

/// Detects Lucia via verified model keys, backed up structurally by `PED::IS_PED_MALE`
/// so outfit/model variants remain safely detected.
fn detect_is_lucia(rt: &NativeRuntime, player_ped: Entity, model_key: u64) -> bool {
    is_lucia_model_key(model_key) || rt.is_ped_male(player_ped) == Some(false)
}

/// Maximum distance (m) from `home_pos` after a calm post-service exit within which the NPC
/// walks back to her original street spot instead of wandering off.
const POST_SERVICE_RETURN_HOME_MAX_DIST_M: f32 = 35.0;
/// While waiting for a hail, she turns her head toward a player car closer than this (m).
const HAIL_LOOK_AT_DIST_M: f32 = 18.0;
/// Same for a player on foot.
const FOOT_LOOK_AT_DIST_M: f32 = 6.0;
/// She keeps her eyes on a player who just bumped into her or hangs around her (s).
const STARE_SECS: f32 = 4.0;
/// Player on foot this close: she faces him rather than going back to her pose.
const AT_ARMS_LENGTH_M: f32 = 2.5;
/// Pause between two scans for shocking scenes and animals (one street NPC at a time).
const STREET_SCAN_SECS: f32 = 0.15;
/// A horn or a hail is no shocking scene for this long.
const HORN_GRACE_SECS: f32 = 3.0;
/// Bad hour or storm: one street NPC leaves at each of these checks.
const STREET_CLOSING_SECS: f32 = 2.5;
/// An empty car this long before her, and she goes; looked for this often.
const PARKED_SECS: f32 = 10.0;
const PARKED_SCAN_SECS: f32 = 2.0;
/// The car stands still.
const STOPPED_MPS: f32 = 0.3;

/// She offers once the car stands still, nobody is speaking, and no patrol/ducking/ambush blocks the menu.
fn offer_now(due: &mut bool, phase: EncounterPhase, speed_mps: f32, talking: bool, blocked: bool) -> bool {
    *due &= phase == EncounterPhase::ServiceSelection;
    let now = *due && speed_mps < STOPPED_MPS && !talking && !blocked;
    *due &= !now;
    now
}

/// Height of a standing ped's origin above the ground (m).
const PED_ROOT_M: f32 = 1.0;

/// Options of her way out. 256 hurries her, but never gets her out past someone at the wheel when her own door is blocked;
/// without it the game puts her down outside at once and leaves him his seat (seen in game). Nobody at the wheel: she slides over with both.
fn leave_flags(rt: &NativeRuntime, her: Entity, veh: Entity, flee: bool) -> i32 {
    if flee && !(rt.get_ped_in_vehicle_seat(veh, -1).is_valid() && rt.is_passenger_door_blocked(her, veh)) { 256 } else { 0 }
}

/// If a parked car's passenger door is pinned against a wall and `LeaveVehicle` timed out,
/// step the NPC out onto a clear spot beside or behind the car so she is never stranded inside.
fn eject_if_door_blocked(rt: &NativeRuntime, ped: Entity, veh: Entity, player_ped: Entity, flee: bool) {
    if !veh.is_valid() || !rt.does_entity_exist(veh) {
        return;
    }
    let candidates = [Vec3::new(-1.8, -0.3, 0.0), Vec3::new(1.8, -0.3, 0.0), Vec3::new(0.0, -3.5, 0.0)];
    let mut spot = None;
    for off in candidates {
        let cand = rt.get_offset_from_entity_in_world_coords(veh, off);
        if !cand.is_finite_valid() {
            continue;
        }
        if let Some(safe) = rt.get_safe_coord_for_ped(cand, false)
            && safe.dist_2d(cand) <= 3.5
        {
            spot = Some(safe);
            break;
        }
    }
    // On a road the game has no safe spot near (seen in game): the driver's side, where a ped fits when his door is clear.
    let spot = spot.or_else(|| {
        if rt.is_driver_door_blocked(ped, veh) {
            return None;
        }
        let door = rt.get_offset_from_entity_in_world_coords(veh, compute_window_door_offset(rt, veh, npc_spawn::WindowSide::Left));
        let ground = rt.get_ground_z(Vec3::new(door.x, door.y, door.z + 1.0))?;
        Some(Vec3::new(door.x, door.y, ground + PED_ROOT_M))
    });
    let Some(spot) = spot else {
        log_line(format_args!("exit door blocked after timeout -> no room outside, she stays in the car"));
        return;
    };
    rt.clear_ped_tasks_immediately(ped);
    rt.set_entity_coords_no_offset(ped, spot);
    if flee {
        rt.task_flee_ped(ped, player_ped, true);
    } else {
        rt.task_wander_standard(ped);
    }
    log_line(format_args!(
        "exit door blocked after timeout -> placed NPC outside at ({:.1}, {:.1}, {:.1})",
        spot.x, spot.y, spot.z
    ));
}

/// Whether a standing waiting NPC should turn her body to face a player speaking to her on foot
/// (`Greet` / `Taunt` from behind or far off-axis > ~75°). Leaning poses stay against their wall/pole.
fn should_turn_to_speaker(her_heading_rad: f32, her_pos: Vec3, player_pos: Vec3, scenario: u32) -> bool {
    if is_lean_pose(scenario) {
        return false;
    }
    let (dx, dy) = (player_pos.x - her_pos.x, player_pos.y - her_pos.y);
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist < 0.1 {
        return false;
    }
    let cos = (-her_heading_rad.sin() * dx + her_heading_rad.cos() * dy) / dist;
    cos < 0.26
}

/// Whether the waiting NPC turns her head to the player.
fn looks_at_player(in_vehicle: bool, dist: f32, stare_secs: f32) -> bool {
    let range = if in_vehicle || stare_secs > 0.0 { HAIL_LOOK_AT_DIST_M } else { FOOT_LOOK_AT_DIST_M };
    dist <= range
}
/// Maximum duration (s) for the left-window -> passenger-door walk-around detour before boarding.
const BOARDING_DETOUR_TIMEOUT_SECS: f32 = 12.0;

/// Computes the camera's right unit vector in world XY from camera/player positions (3P)
/// or entity heading radians (1P fallback).
fn cam_right_vector(cam_pos: Vec3, player_pos: Vec3, player_heading_rad: f32) -> Vec3 {
    let dx = player_pos.x - cam_pos.x;
    let dy = player_pos.y - cam_pos.y;
    let d2 = (dx * dx + dy * dy).sqrt();
    if d2.is_finite() && d2 > 0.6 {
        // Horizontal forward x world Z-up (+0,0,1) = right vector (fy, -fx, 0)
        Vec3::new(dy / d2, -dx / d2, 0.0)
    } else {
        Vec3::new(player_heading_rad.cos(), player_heading_rad.sin(), 0.0)
    }
}

/// He picks the cash up on foot this close to her body (m).
const LOOT_PICKUP_DIST_M: f32 = 1.6;
/// Maximum distance (m) tying a live weapon hold-up ("Voler") to a tracked woman.
const HOLDUP_DIST_M: f32 = 10.0;
/// Grace window (s) after intimidation ends so cash handed over or dropped at her feet still counts.
const HOLDUP_GRACE_SECS: f32 = 4.0;
/// Upper bound on native NPC pocket cash jump accepted as a hold-up handover.
const HOLDUP_MAX_POCKET_GAIN: i64 = 200;
/// Wait after a pay-in the game refused.
const LOOT_RETRY_SECS: f32 = 2.0;
/// `GET_VEHICLE_DOOR_LOCK_STATUS`: locked, and the unlocked value written instead (original numbering).
const DOORS_LOCKED: i32 = 2;
const DOORS_UNLOCKED: i32 = 1;
/// Ticks in a row with a stopped game clock before the world counts as paused.
const FROZEN_CLOCK_TICKS: u8 = 2;

/// `GET_GAME_TIMER` stops with the pause menu. Trusted only once it was seen running.
#[derive(Debug, Default)]
struct PauseClock {
    last: Option<i32>,
    ran: bool,
    frozen: u8,
    /// Last logged state (debug).
    logged: bool,
}

impl PauseClock {
    fn is_paused(&mut self, timer: Option<i32>) -> bool {
        let Some(now) = timer else { return false };
        match self.last.replace(now) {
            Some(prev) if prev == now => self.frozen = self.frozen.saturating_add(1),
            Some(_) => {
                self.ran = true;
                self.frozen = 0;
            }
            None => {}
        }
        self.ran && self.frozen >= FROZEN_CLOCK_TICKS
    }
}

/// Script-tick wall-clock gap above which we assume the engine froze ticks (Pause Menu / Alt-Tab).
const PAUSE_GAP_THRESHOLD: Duration = Duration::from_millis(350);
/// After a gap this long the current line is cut instead of going on.
const VOICE_CUT_GAP: Duration = Duration::from_millis(1500);
/// Seconds after unpausing during which cancel and accept are ignored, so closing the Pause Menu
/// with Backspace / Circle (`RETOUR`) never cancels an encounter, nor its "Resume" confirms (and pays) anything.
const POST_PAUSE_GUARD_SECS: f32 = 0.40;
const VK_SHIFT: u8 = 0x10;

fn resolve_player_head_bone_idx(rt: &NativeRuntime, player_ped: Entity) -> i32 {
    let idx = rt.get_entity_bone_index_by_name(player_ped, "SKEL_Head");
    if idx > 0 { idx } else { head_bone_id() }
}
/// Maximum simultaneous street NPCs standing/waiting in distinct poses along the block.
const MAX_STREET_NPCS: usize = 3;

/// No street spawn above this player speed (m/s, ~80 km/h).
const MAX_SPAWN_PLAYER_SPEED_MPS: f32 = 22.0;
/// Gameplay camera farther than this from the player = exterior view (voice muffled).
const EXTERIOR_CAM_DIST_M: f32 = 2.3;
/// Gameplay camera this close to the player's head: first-person view (external `F7`).
const FIRST_PERSON_CAM_MAX_DIST_M: f32 = 0.45;

/// Distance (m) from the gameplay camera to the player's head.
fn gameplay_cam_to_head(rt: &NativeRuntime, player_ped: Entity) -> Option<f32> {
    let idx = rt.get_entity_bone_index_by_name(player_ped, "SKEL_Head");
    if idx <= 0 {
        return None;
    }
    let head = rt.get_world_position_of_entity_bone(player_ped, idx);
    rt.get_gameplay_cam_coord().filter(|_| head.is_finite_valid()).map(|c| c.dist(head))
}

fn is_first_person_dist(dist: Option<f32>) -> bool {
    dist.is_some_and(|d| d < FIRST_PERSON_CAM_MAX_DIST_M)
}

/// Whether the player's own view is first person: the gameplay camera sits at the head. Logged.
fn game_view_is_first_person(rt: &NativeRuntime, player_ped: Entity) -> bool {
    let dist = gameplay_cam_to_head(rt, player_ped);
    log_line(format_args!("view: gameplay cam to head = {dist:?} m"));
    is_first_person_dist(dist)
}
/// Vehicle speed below which the cabin suspension rhythm plays (m/s).
const SUSPENSION_MAX_SPEED_MPS: f32 = 0.6;
/// Lateral offset of the suspension impulse (alternates sides).
const SUSPENSION_SIDE_OFFSET_M: f32 = 0.55;
/// Time seated before `into_proposition`: just in (still closing the door) or just re-seated, her pose
/// is not settled and the scene would cut it short and calibrate on it (head 23 cm).
const SCENE_SETTLE_SECS: f32 = 1.0;

/// `true` when street NPCs may be spawned for the player's current vehicle / speed (A3):
/// never from a rejected class (boats, aircraft, ...) or at high speed.
fn spawn_allowed_for_vehicle(in_vehicle: bool, veh_tier: VehicleTier, speed_mps: f32) -> bool {
    speed_mps.is_finite()
        && speed_mps <= MAX_SPAWN_PLAYER_SPEED_MPS
        && (!in_vehicle || veh_tier != VehicleTier::Rejected)
}

/// None of `women` belongs to that district: those of another one do not count.
fn nobody_in<'a>(zone: &ZoneDef, mut women: impl Iterator<Item = &'a ActiveStreetNpc>) -> bool {
    women.all(|n| n.zone.name != zone.name)
}

fn warn_moment(kind: WarnKind) -> (DialogueMoment, VoiceCue) {
    match kind {
        WarnKind::BadSpot => (DialogueMoment::WarnBadSpot, VoiceCue::SeclusionHint),
        WarnKind::RecklessDriving => (DialogueMoment::WarnRecklessDriving, VoiceCue::AbruptDriveShock),
        WarnKind::Impatient => (DialogueMoment::WarnImpatient, VoiceCue::RefusalAnnoyed),
        WarnKind::MenuIdle => (DialogueMoment::WarnMenuIdle, VoiceCue::RefusalAnnoyed),
        WarnKind::ShockingScene => (DialogueMoment::ShockingScene, VoiceCue::PanicFlee),
    }
}

fn give_up_moment(reason: GiveUpReason) -> (DialogueMoment, VoiceCue) {
    match reason {
        GiveUpReason::Impatient => (DialogueMoment::GiveUpImpatient, VoiceCue::DeclineWalkAway),
        GiveUpReason::MenuIdle => (DialogueMoment::GiveUpMenuIdle, VoiceCue::DeclineWalkAway),
        GiveUpReason::NoFunds => (DialogueMoment::InCarNoFunds, VoiceCue::NoFundsAnnoyed),
    }
}

fn chat_reply_cue(tone: ChatTone) -> VoiceCue {
    match tone {
        ChatTone::Sympathy => VoiceCue::InCarAgree,
        ChatTone::Sarcasm => VoiceCue::RefusalAnnoyed,
    }
}

/// The chat answer: his line first, then hers once he is done.
fn chat_reply_turns(npc: Entity, tone: ChatTone) -> [Turn; 2] {
    [
        Turn::Player(chat_player_line(tone)),
        Turn::Npc(npc, DialogueMoment::PostChatReply(tone), chat_reply_cue(tone)),
    ]
}

static INIT_ONCE: Once = Once::new();
static LOG_FILE: OnceLock<Mutex<std::fs::File>> = OnceLock::new();
static LOGGED_ONCE: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
static MOD_STATE: OnceLock<Mutex<ModState>> = OnceLock::new();

pub(crate) fn log_line(msg: std::fmt::Arguments<'_>) {
    if let Some(lock) = LOG_FILE.get()
        && let Ok(mut f) = lock.lock()
    {
        let _ = writeln!(f, "[street_services] {msg}");
        let _ = f.flush();
    }
}

pub(crate) fn log_once(tag: u64, msg: std::fmt::Arguments<'_>) {
    if let Ok(mut guard) = LOGGED_ONCE.lock() {
        let set = guard.get_or_insert_with(HashSet::new);
        if !set.insert(tag) {
            return;
        }
    }
    log_line(msg);
}

/// Where the settings, the client memory and `street_services\` are: next to the DLL.
fn mods_dir_of(root: &std::path::Path) -> PathBuf {
    bootstrap::dll_dir().unwrap_or_else(|| root.join("mods"))
}

/// Where `logs\` goes: above a `mods\` folder, else next to the DLL.
fn install_root_dir() -> PathBuf {
    let dir = bootstrap::dll_dir().unwrap_or_else(|| PathBuf::from("mods"));
    match dir.parent() {
        Some(parent) if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("mods")) => parent.to_path_buf(),
        _ => dir,
    }
}

fn init_logging(root: &std::path::Path) {
    let log_dir = root.join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_dir.join("street-services.log"))
    {
        let _ = LOG_FILE.set(Mutex::new(file));
    }
}

struct ModState {
    mods_dir: PathBuf,
    hot_cfg: HotConfig,
    spawner: NpcSpawner,
    /// Ambient street NPCs waiting on sidewalks in varied poses (up to `MAX_STREET_NPCS`).
    street_npcs: Vec<ActiveStreetNpc>,
    /// Given back to the game, but her voice stays the mod's.
    released: Vec<Released>,
    /// On their way with what their waiting pose left in their hands.
    held: Vec<held::Held>,
    /// The NPC currently engaged in an active car-side/in-vehicle encounter.
    engaged_npc: Option<ActiveStreetNpc>,
    interaction: InteractionController,
    dialogues: DialogueDirector,
    anim: AnimController,
    prompts: PromptController,
    recovery: RecoveryTracker,
    reputation: Reputation,
    ambush: Ambush,
    /// What the accomplice still has to say over his body.
    last_word: Option<events::LastWord>,
    /// The ambush roll of this encounter was already made.
    ambush_rolled: bool,
    /// He had already hurt her when the encounter started: a new blow of his cannot be told from it.
    hurt_before: bool,
    /// Women whose death or money he has already paid for in his reputation; an accomplice never counts.
    settled: Vec<Entity>,
    /// The women who already hold a blow or a threat of his against him.
    wronged: Vec<Entity>,
    /// Time to the next street scan, and whose turn it is.
    street_scan: (f32, usize),
    street_closing_secs: f32,
    /// Time to the next look at the cars before them.
    parked_scan_secs: f32,
    /// The last car he used: his, even once he is out of it.
    his_car: Entity,
    /// Her offer waits for the car to stand still.
    offer_due: bool,
    horn_grace_secs: f32,
    window_shot: WindowShot,
    /// `GET_GAMEPLAY_CAM_ROT` already gave an angle that only exists in degrees.
    cam_rot_degrees: bool,
    pause_clock: PauseClock,
    /// Everything was torn down and the mod waits (dead, disabled, Lucia with `jason_only`).
    suspended: bool,
    /// No new try before this many seconds after a refused pay-in.
    loot_retry_secs: f32,
    /// Player wallet balance seen on the previous on-foot loot tick (detects live hold-up payouts).
    loot_last_cash: Option<i64>,
    /// The current protagonist is Lucia (client record in use).
    is_lucia: bool,
    /// Car unlocked for her and its former lock status.
    unlocked_doors: Vec<(Entity, i32)>,
    /// Seconds before two street NPCs standing together may chat with each other.
    duo_chat_cooldown: f32,
    /// Alternates which mate opens the next duo conversation.
    duo_chat_flip: bool,
    /// `(opener, responder, secs_left)`: mutual head-IK gaze while a duo chat plays.
    duo_chat_pair: Option<(Entity, Entity, f32)>,
    input: LocalInputTracker,
    last_player_model_key: u64,
    /// Cached `(player_ped, model_key) -> is_lucia` so `IS_PED_MALE` is not called every frame.
    cached_is_lucia: Option<(Entity, u64, bool)>,
    /// Cached `(player_ped, model_key) -> SKEL_Head bone index`.
    cached_player_head_bone: Option<(Entity, u64, i32)>,
    /// Her walk to the window.
    approach: Walk,
    /// Active walk-around detour when boarding was accepted from the driver (left) window.
    boarding_detour_active: bool,
    boarding_detour_elapsed: f32,
    loot: LootTracker,
    /// She just stole from him.
    theft: Option<Theft>,
    /// Makes the banknotes of the theft.
    notes: NpcSpawner,
    /// Player ped of the previous frame (character switch / respawn = new ped, A3).
    last_player_ped: Entity,
    /// `(dir, external_npc_pack, player_source, jason_dir, lucia_dir)` of the loaded pack (reload only on change).
    voice_pack_key: (String, bool, config::PlayerVoiceSource, String, String),
    /// Another folder being read.
    new_voices: Option<Receiver<Voices>>,
    /// Vehicle and window index (`0` = FL, `1` = FR) currently rolled down for car-side talk.
    rolled_down_window: Option<(Entity, i32)>,
    /// Window heading she still turns toward at the car window, and whether the game was told to turn her; else `None`.
    lean_turn_target: Option<(f32, bool)>,
    rumble: rumble::Rumble,
    /// Handbrake currently forced by the mod (only during `InService`).
    handbrake_on: bool,
    /// Headlights forced off by the mod (`lights_off_in_service`).
    lights_forced_off: bool,
    /// Vehicle the handbrake / lights overrides were applied to.
    overrides_veh: Entity,
    /// She already took fright at the current patrol tension / witness alert build-up.
    patrol_tension_warned: bool,
    witness_alert_warned: bool,
    /// District of the accomplice currently fighting/riding with the ambush (for `released` pain/death cries).
    accomplice_zone: Option<std::sync::Arc<zones::ZoneDef>>,
    /// Pool address of the policeman currently registered in the player's awareness manager.
    awareness_ped_addr: Option<usize>,
    suspension_t_prev: f32,
    /// The original scene around the acts was started for this menu (reset when she leaves the car or
    /// the car drives off).
    scene_requested: bool,
    /// Time she has been seated natively (0 in the cabin scene and out of the car).
    npc_seated_secs: f32,
    suspension_side: f32,
    rng_state: u64,
    last_tick_instant: Option<Instant>,
    post_pause_guard_secs: f32,
}

impl ModState {
    fn new(root: &std::path::Path) -> Self {
        let mods_dir = mods_dir_of(root);
        let hot_cfg = HotConfig::load_or_create(&mods_dir);
        let anim = AnimController::new(&mods_dir, hot_cfg.get());
        let mut dialogues = DialogueDirector::default();
        let (pack, lips) = read_voices(&mods_dir, hot_cfg.get());
        dialogues.set_voice_pack(pack);
        dialogues.lips.load(lips);
        let voice_pack_key = (
            hot_cfg.get().voice_pack_dir.clone(),
            hot_cfg.get().external_voice_pack,
            hot_cfg.get().player_voice_source,
            hot_cfg.get().player_jason_dir.clone(),
            hot_cfg.get().player_lucia_dir.clone(),
        );
        let reputation = Reputation::load(&mods_dir);
        Self {
            mods_dir,
            hot_cfg,
            spawner: NpcSpawner::new(),
            street_npcs: Vec::new(),
            released: Vec::new(),
            held: Vec::new(),
            engaged_npc: None,
            interaction: InteractionController::new(),
            dialogues,
            anim,
            prompts: PromptController::new(),
            recovery: RecoveryTracker::default(),
            reputation,
            ambush: Ambush::new(),
            last_word: None,
            ambush_rolled: false,
            hurt_before: false,
            settled: Vec::new(),
            wronged: Vec::new(),
            street_scan: (0.0, 0),
            street_closing_secs: STREET_CLOSING_SECS,
            parked_scan_secs: 0.0,
            his_car: Entity::NONE,
            offer_due: false,
            horn_grace_secs: 0.0,
            window_shot: WindowShot::default(),
            cam_rot_degrees: false,
            pause_clock: PauseClock::default(),
            suspended: false,
            loot_retry_secs: 0.0,
            loot_last_cash: None,
            is_lucia: false,
            unlocked_doors: Vec::new(),
            duo_chat_cooldown: 12.0,
            duo_chat_flip: false,
            duo_chat_pair: None,
            input: LocalInputTracker::default(),
            last_player_model_key: 0,
            cached_is_lucia: None,
            cached_player_head_bone: None,
            approach: Walk::default(),
            boarding_detour_active: false,
            boarding_detour_elapsed: 0.0,
            loot: LootTracker::default(),
            theft: None,
            notes: NpcSpawner::new(),
            last_player_ped: Entity::NONE,
            voice_pack_key,
            new_voices: None,
            rolled_down_window: None,
            lean_turn_target: None,
            rumble: Default::default(),
            handbrake_on: false,
            lights_forced_off: false,
            overrides_veh: Entity::NONE,
            patrol_tension_warned: false,
            witness_alert_warned: false,
            accomplice_zone: None,
            awareness_ped_addr: None,
            suspension_t_prev: 0.0,
            scene_requested: false,
            npc_seated_secs: 0.0,
            suspension_side: 1.0,
            rng_state: launch_seed(),
            last_tick_instant: None,
            post_pause_guard_secs: 0.0,
        }
    }

    fn next_rand(&mut self) -> u64 {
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

    fn roll_window_up_if_needed(&mut self, rt: &NativeRuntime) {
        if let Some((veh, win_idx)) = self.rolled_down_window.take()
            && veh.is_valid()
            && rt.does_entity_exist(veh)
        {
            let _ = rt.roll_up_window(veh, win_idx);
        }
    }

    /// Opens her window. One that does not read intact is left alone, and is not closed afterwards.
    fn open_window(&mut self, rt: &NativeRuntime, veh: Entity, win_idx: i32) -> Option<bool> {
        let intact = rt.is_vehicle_window_intact(veh, win_idx);
        if intact != Some(false) && rt.roll_down_window(veh, win_idx) {
            self.rolled_down_window = Some((veh, win_idx));
        }
        intact
    }

    /// Feeds the watching policeman into the game's own awareness manager (`player_intel + 0x10E0`)
    /// so its native threat indicator runs before any warning line or wanted star.
    fn sync_police_awareness(&mut self, rt: &NativeRuntime, player_ped: Entity) {
        let tension = self.interaction.machine.police_tension;
        let stars = rt.get_player_wanted_level(player_ped);
        let wanted = if tension > 0.0 && stars == 0 {
            self.interaction.watching_police_ped()
        } else {
            None
        };
        match awareness_action(self.awareness_ped_addr, wanted, tension, stars) {
            AwarenessAction::None => {}
            AwarenessAction::Register(addr) => {
                if rt.set_ped_awareness(addr, true) {
                    log_line(format_args!("police awareness on: ped={addr:#x}"));
                    self.awareness_ped_addr = Some(addr);
                }
            }
            AwarenessAction::Switch { old, new } => {
                let _ = rt.set_ped_awareness(old, false);
                if rt.set_ped_awareness(new, true) {
                    log_line(format_args!("police awareness switched: {old:#x} -> {new:#x}"));
                    self.awareness_ped_addr = Some(new);
                } else {
                    self.awareness_ped_addr = None;
                }
            }
            AwarenessAction::Clear(old) => {
                let _ = rt.set_ped_awareness(old, false);
                log_line(format_args!("police awareness cleared: ped={old:#x}"));
                self.awareness_ped_addr = None;
            }
        }
    }

    /// Forces the handbrake / headlights only while `InService` and restores them on change.
    fn sync_vehicle_overrides(&mut self, rt: &NativeRuntime, cfg: &config::Config) {
        let veh = self.interaction.player_veh;
        // The car changed or vanished while overridden: release the old one first.
        if (self.handbrake_on || self.lights_forced_off) && self.overrides_veh != veh {
            self.release_vehicle_overrides(rt);
        }
        let veh_ok = veh.is_valid() && rt.does_entity_exist(veh);
        let in_service = self.interaction.machine.phase == EncounterPhase::InService;
        let want_brake = in_service && veh_ok;
        if want_brake != self.handbrake_on {
            if veh_ok {
                rt.set_vehicle_handbrake(veh, want_brake);
                self.overrides_veh = veh;
            }
            self.handbrake_on = want_brake;
        }
        let want_dark = in_service && veh_ok && cfg.lights_off_in_service;
        if want_dark != self.lights_forced_off {
            if veh_ok {
                if want_dark {
                    let _ = rt.set_vehicle_lights(veh, 1);
                } else {
                    rt.restore_vehicle_lights(veh);
                }
                self.overrides_veh = veh;
            }
            self.lights_forced_off = want_dark;
        }
        let talking = matches!(
            self.interaction.machine.phase,
            EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat
        );
        if talking && veh_ok && cfg.cabin_light_in_menu {
            rt.draw_cabin_light(veh);
        } else {
            rt.clear_cabin_light();
        }
    }

    /// Ends the window shot with the talk, when the car moves off, when the view becomes blocked,
    /// or when the player's own view turns first person (`F7`: cut at once, an eased move would cross the bodywork).
    fn sync_window_shot(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        veh_speed_mps: f32,
        enabled: bool,
        dt: f32,
    ) {
        if !self.window_shot.is_active() {
            return;
        }
        let first_person = is_first_person_dist(gameplay_cam_to_head(rt, player_ped));
        let blocked = self
            .window_shot
            .is_obstructed(rt, self.interaction.player_veh, &self.interaction.los, dt);
        if first_person
            || blocked
            || !enabled
            || veh_speed_mps > 1.0
            || self.interaction.machine.phase != EncounterPhase::LeaningOnCar
        {
            self.window_shot.stop(rt, !first_person);
        }
    }

    /// The engaged NPC walks back to her spot and rejoins the street roster; her body goes back to the
    /// game when she died meanwhile.
    fn return_engaged_to_street(
        &mut self,
        rt: &NativeRuntime,
        cfg: &config::Config,
        cancel_pressed: bool,
        player_pos: Vec3,
    ) {
        if let Some(mut eng) = self.engaged_npc.take() {
            if cancel_pressed {
                eng.refusal_cooldown = eng.refusal_cooldown.max(cfg.refusal_cooldown_secs);
            }
            eng.damage = self.interaction.damage;
            if rt.does_entity_exist(eng.ped) && !rt.is_entity_dead(eng.ped) {
                let pos = rt.get_entity_coords(eng.ped);
                let dist = if eng.home_pos.is_finite_valid() {
                    pos.dist_2d(eng.home_pos)
                } else {
                    0.0
                };
                // Back on the street, she reacts like any pedestrian again.
                rt.set_blocking_non_temp_events(eng.ped, false);
                if send_home(rt, &mut eng, dist) {
                    eng.post_return_cooldown = POST_RETURN_COOLDOWN_SECS;
                }
                if cfg.debug_log {
                    log_line(format_args!(
                        "NPC returning to street (returning_home={}, dist={dist:.2} m, home=({:.1}, {:.1}, {:.1}), hdg={:.2} rad, scen={:#010x}, cooldown={:.1} s)",
                        eng.returning_home,
                        eng.home_pos.x,
                        eng.home_pos.y,
                        eng.home_pos.z,
                        eng.home_heading,
                        eng.waiting_scenario,
                        eng.refusal_cooldown
                    ));
                }
                self.street_npcs.push(eng);
            } else {
                let_go(rt, &mut self.released, &eng, false, player_pos);
            }
        }
    }

    /// Opens locked doors before she gets in; `relock_doors` gives the former status back.
    fn unlock_for_boarding(&mut self, rt: &NativeRuntime, veh: Entity, cfg: &config::Config) {
        let status = rt.get_vehicle_door_lock_status(veh);
        if cfg.debug_log {
            log_line(format_args!("boarding: door lock status={status:?}, convertible={}", rt.is_vehicle_a_convertible(veh)));
        }
        if cfg.unlock_doors_for_boarding && status == Some(DOORS_LOCKED) {
            rt.set_vehicle_doors_locked(veh, DOORS_UNLOCKED);
            self.unlocked_doors.retain(|d| d.0 != veh);
            self.unlocked_doors.push((veh, DOORS_LOCKED));
        }
    }

    /// What the women of the district `zone` think of him.
    fn client_rank(&self, zone: &str) -> ClientRank {
        if self.hot_cfg.get().client_memory { self.reputation.rank(self.is_lucia, zone) } else { ClientRank::Stranger }
    }

    /// `zone`: hers, wherever the car is now.
    fn remember(&mut self, zone: &str, ev: ClientEvent) {
        if self.hot_cfg.get().client_memory {
            self.reputation.record(self.is_lucia, zone, ev);
        }
    }

    /// Her death or the money taken from her body, whichever comes first, and once.
    fn settle(&mut self, ped: Entity, zone: &str, ev: ClientEvent) {
        if !self.settled.contains(&ped) {
            self.settled_with(ped);
            self.remember(zone, ev);
        }
    }

    fn settled_with(&mut self, ped: Entity) {
        if self.settled.len() >= MAX_SETTLED {
            self.settled.remove(0);
        }
        self.settled.push(ped);
    }

    /// She was hit or threatened by him: held against him once.
    fn wrong(&mut self, ped: Entity, zone: &str) {
        if self.wronged.len() >= MAX_SETTLED {
            self.wronged.remove(0);
        }
        self.wronged.push(ped);
        self.remember(zone, ClientEvent::Mistreated);
    }

    /// Outside an encounter: his blows, and his weapon when she has her hands up. Not the weapon he needs against a mugger.
    fn tick_wrongs(&mut self, rt: &NativeRuntime, player_ped: Entity) {
        let defends = self.ambush.suppresses_combat();
        let waiting = self.street_npcs.iter().map(|n| (n.ped, &n.zone, n.alarm));
        let gone = self.released.iter().map(|w| (w.ped, &w.zone, w.alarm));
        let new = waiting.chain(gone).find(|(ped, _, alarm)| {
            let his = match alarm.danger() {
                Some(StreetDanger::Assaulted) => !self.wronged.contains(ped) && rt.was_hurt_by(*ped, player_ped),
                Some(StreetDanger::ArmedPlayer) => !defends && !self.wronged.contains(ped) && rt.is_ped_intimidated(*ped),
                _ => false,
            };
            // Her death counts by itself, and an accomplice or pickpocket returning stolen money is no victim.
            his && !self.settled.contains(ped)
                && !rt.is_entity_dead(*ped)
                && !self.loot.entries().iter().any(|e| e.ped == *ped && e.thief)
        });
        if let Some((ped, zone, _)) = new {
            let zone = zone.clone();
            self.wrong(ped, &zone.name);
        }
    }

    /// Odds that she is with the mugger. Never against a regular, whom she does not rob either.
    fn accomplice_odds(&self, zone: &zones::ZoneDef, base: f32) -> f32 {
        if self.client_rank(&zone.name).is_regular() { 0.0 } else { events::accomplice_chance(base, zone.tier) }
    }

    /// What ended the encounter is his doing, against a woman who is not with the mugger.
    fn mistreats(
        &self,
        rt: &NativeRuntime,
        reason: AbortReason,
        from: EncounterPhase,
        snap: &EncounterSnapshot,
        her: Entity,
        him: Entity,
    ) -> bool {
        match reason {
            // The car slips while they are busy, or somebody runs into it.
            AbortReason::AbruptDrive if from == EncounterPhase::InService => false,
            AbortReason::RecklessDriving if snap.was_parked => false,
            AbortReason::Assaulted => !self.ambush.is_accomplice() && !self.hurt_before && rt.was_hurt_by(her, him),
            AbortReason::PlayerArmed
            | AbortReason::PlayerLeftVehicle
            | AbortReason::AbruptDrive
            | AbortReason::RecklessDriving => !self.ambush.suppresses_combat(),
            _ => false,
        }
    }

    /// Cash she carries: credited once he searches her body OR robs her alive under gunpoint ("Voler").
    fn tick_loot_pickup(&mut self, rt: &NativeRuntime, player_ped: Entity, dt: f32) {
        if self.loot.entries().is_empty() || rt.is_ped_in_any_vehicle(player_ped) {
            self.loot_last_cash = None;
            return;
        }
        let cur_cash = query_wallet_cash(rt, player_ped);
        self.tick_loot_pickup_with_wallet(rt, player_ped, dt, cur_cash);
    }

    /// Core loot detection separated from raw inventory reads for unit testing.
    fn tick_loot_pickup_with_wallet(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        dt: f32,
        cur_cash: Option<i64>,
    ) {
        if self.loot.entries().is_empty() || rt.is_ped_in_any_vehicle(player_ped) {
            self.loot_last_cash = None;
            return;
        }
        let wallet_gain = match (self.loot_last_cash, cur_cash) {
            (Some(prev), Some(now)) if now > prev => Some(now - prev),
            _ => None,
        };
        self.loot_last_cash = cur_cash;
        let pos = rt.get_entity_coords(player_ped);
        let mut body_hit: Option<(Entity, i64, bool, &'static str)> = None;
        let mut retry_hit: Option<(Entity, i64)> = None;
        let mut holdup_hit: Option<(Entity, f32, i64)> = None;

        for e in self.loot.entries_mut().iter_mut() {
            if !rt.does_entity_exist(e.ped) {
                continue;
            }
            e.threatened_secs = (e.threatened_secs - dt.max(0.0)).max(0.0);
            let dead = rt.is_entity_dead(e.ped);
            let her_pos = rt.get_entity_coords(e.ped);
            let dist = her_pos.dist(pos);
            if !dead && rt.is_ped_intimidated(e.ped) && dist <= HOLDUP_DIST_M {
                e.threatened_secs = HOLDUP_GRACE_SECS;
                e.threatened_pos = Some(her_pos);
            }
            if let Some(pending) = e.pending_credit {
                if retry_hit.is_none() {
                    retry_hit = Some((e.ped, pending));
                }
                continue;
            }
            let (taken, reason) = match rt.body_search(e.ped) {
                Some((by, emptied)) => {
                    if !emptied {
                        e.seen_unlooted = true;
                    }
                    if by == player_ped && !e.searched {
                        e.searched = true;
                        log_line(format_args!(
                            "loot: he searches her {} (emptied={emptied})",
                            if dead { "body" } else { "alive" }
                        ));
                    }
                    if dead {
                        (e.searched && emptied, "body_search(dead)")
                    } else if e.searched && emptied {
                        (true, "body_search(alive)")
                    } else if e.seen_unlooted && emptied && e.threatened_secs > 0.0 && dist <= HOLDUP_DIST_M {
                        (true, "intimidated+emptied")
                    } else {
                        (false, "")
                    }
                }
                None => (dead && dist <= LOOT_PICKUP_DIST_M, "distance(dead)"),
            };
            if taken && body_hit.is_none() {
                body_hit = Some((e.ped, e.cash, !dead, reason));
            } else if !dead
                && e.threatened_secs > 0.0
                && let Some(gain) = wallet_gain
                && gain <= e.cash.max(HOLDUP_MAX_POCKET_GAIN)
            {
                let d = e.threatened_pos.map_or(dist, |p| p.dist(pos));
                if d <= HOLDUP_DIST_M && holdup_hit.is_none_or(|(_, best_d, _)| d < best_d) {
                    holdup_hit = Some((e.ped, d, e.cash));
                }
            }
        }

        // If both a dead-body search and a separate live hold-up fire on the same frame,
        // preserve the live hold-up's extra payout on its entry so the next tick credits it.
        if let Some((h_ped, _, h_cash)) = holdup_hit
            && let Some(gain) = wallet_gain
            && body_hit.is_some_and(|(b_ped, ..)| b_ped != h_ped)
            && let Some(e) = self.loot.entries_mut().iter_mut().find(|e| e.ped == h_ped)
        {
            let extra = (h_cash - gain).max(0);
            log_line(format_args!(
                "loot: live hold-up queued (intimidated+wallet), game gave ${gain}, extra=${extra}"
            ));
            e.pending_credit = Some(extra);
        }

        let found = if let Some((ped, cash, live, reason)) = body_hit {
            let amount = if live {
                if let Some(gain) = wallet_gain.filter(|&g| g <= cash.max(HOLDUP_MAX_POCKET_GAIN)) {
                    let extra = (cash - gain).max(0);
                    log_line(format_args!("loot: live hold-up ({reason}), game gave ${gain}, extra=${extra}"));
                    extra
                } else {
                    log_line(format_args!("loot: live hold-up ({reason}), cash=${cash}"));
                    cash
                }
            } else {
                cash
            };
            if live && let Some(e) = self.loot.entries_mut().iter_mut().find(|e| e.ped == ped) {
                e.pending_credit = Some(amount);
            }
            Some((ped, amount))
        } else if let Some((ped, _, cash)) = holdup_hit
            && let Some(gain) = wallet_gain
        {
            let extra = (cash - gain).max(0);
            log_line(format_args!(
                "loot: live hold-up (intimidated+wallet), game gave ${gain}, extra=${extra}"
            ));
            if let Some(e) = self.loot.entries_mut().iter_mut().find(|e| e.ped == ped) {
                e.pending_credit = Some(extra);
            }
            Some((ped, extra))
        } else {
            retry_hit
        };

        if let Some((ped, cash)) = found {
            if cash == 0 {
                self.loot_tried(ped, 0, true);
            } else if self.loot_retry_secs <= 0.0 && can_credit_wallet(rt) {
                let before = query_wallet_cash(rt, player_ped);
                // Paid all the same if the balance went up: never credited twice.
                let credited = credit_wallet_cash(rt, cash)
                    || before.is_some_and(|b| query_wallet_cash(rt, player_ped).is_some_and(|now| now > b));
                self.loot_last_cash = query_wallet_cash(rt, player_ped);
                self.loot_tried(ped, cash, credited);
            }
        }
    }

    /// The cash stays on her until the game took the pay-in.
    fn loot_tried(&mut self, ped: Entity, cash: i64, credited: bool) {
        log_line(format_args!("loot picked up: ${cash} (credited={credited})"));
        if credited {
            if let Some(e) = self.loot.forget(ped).filter(|e| !e.thief) {
                self.settle(ped, &e.zone, ClientEvent::Robbed);
            }
        } else {
            self.loot_retry_secs = LOOT_RETRY_SECS;
        }
    }

    /// Undoes the handbrake / headlights overrides the mod applied, on the car it applied them to.
    fn release_vehicle_overrides(&mut self, rt: &NativeRuntime) {
        rt.clear_cabin_light();
        let veh = std::mem::replace(&mut self.overrides_veh, Entity::NONE);
        let brake = std::mem::take(&mut self.handbrake_on);
        let lights = std::mem::take(&mut self.lights_forced_off);
        if !rt.does_entity_exist(veh) {
            return;
        }
        if brake {
            rt.set_vehicle_handbrake(veh, false);
        }
        if lights {
            rt.restore_vehicle_lights(veh);
        }
    }

    /// Locks the doors the mod opened again, unless somebody changed them since. Not before a thief is done with the car,
    /// nor once he drives it. `in_use`: the car of the encounter that goes on.
    fn relock_doors(&mut self, rt: &NativeRuntime, in_use: Option<Entity>) {
        let ambush = &self.ambush;
        self.unlocked_doors.retain(|&(veh, status)| {
            if ambush.wants(veh) || in_use == Some(veh) {
                return true;
            }
            if !ambush.thief_drives(rt, veh)
                && rt.does_entity_exist(veh)
                && rt.get_vehicle_door_lock_status(veh) == Some(DOORS_UNLOCKED)
            {
                rt.set_vehicle_doors_locked(veh, status);
            }
            false
        });
    }

    fn prune_street_npcs(&mut self, rt: &NativeRuntime, player_pos: Vec3, despawn_dist: f32) {
        self.street_npcs.retain_mut(|npc| {
            if !rt.does_entity_exist(npc.ped) || rt.is_entity_dead(npc.ped) {
                // Her body goes back to the game (else it stays in the world for good).
                let_go(rt, &mut self.released, npc, false, player_pos);
                return false;
            }
            let pos = rt.get_entity_coords(npc.ped);
            if pos.dist(player_pos) > despawn_dist {
                let_go(rt, &mut self.released, npc, true, player_pos);
                return false;
            }
            true
        });
    }

    fn tick_street_dangers_with(
        &mut self,
        rt: &NativeRuntime,
        player: PlayerState,
        player_pos: Vec3,
        dt: f32,
        cfg: &config::Config,
    ) {
        self.horn_grace_secs = (self.horn_grace_secs - dt).max(0.0);
        self.street_scan.0 -= dt;
        if self.street_npcs.is_empty() {
            return;
        }
        let mut scanned = None;
        if self.street_scan.0 <= 0.0 {
            self.street_scan = (STREET_SCAN_SECS, self.street_scan.1.wrapping_add(1));
            scanned = Some(self.street_scan.1 % self.street_npcs.len());
        }
        let mut nearest = (f32::INFINITY, Entity::NONE);
        let mut scared = Vec::new();
        for (i, npc) in self.street_npcs.iter_mut().enumerate() {
            let pos = rt.get_entity_coords(npc.ped);
            let dist = pos.dist(player_pos);
            if dist < nearest.0 {
                nearest = (dist, npc.ped);
            }
            let scan = scanned == Some(i);
            if scan && cfg.los_checks {
                self.interaction.los.calibrate(rt, npc.ped, pos);
            }
            let los = cfg.los_checks.then_some(&self.interaction.los);
            let near = danger_near(rt, npc.ped, pos, &mut npc.damage, player, player_pos, los);
            let calm_car = player.in_vehicle && (dist <= cfg.hail_distance + 2.0 || self.horn_grace_secs > 0.0);
            let seen = near.or_else(|| if scan { scene_near(rt, pos, calm_car, cfg) } else { None });
            npc.alarm.update(seen, dt);
            npc.alarm.loss = npc.damage.loss;
            let flees = rt.is_ped_fleeing(npc.ped);
            if flees || npc.alarm.threatens() || rt.is_ped_intimidated(npc.ped) {
                self.dialogues.frighten(npc.ped);
            }
            if flees {
                scared.push(i);
            } else if !npc.returning_home {
                let busy = rt.is_ped_in_combat(npc.ped)
                    || rt.is_ped_intimidated(npc.ped)
                    || (!player.in_vehicle && dist < AT_ARMS_LENGTH_M)
                    || npc.phone_call != held::PhoneCall::None;
                if npc.alarm.back_to_post(rt.is_ped_in_scenario(npc.ped), busy, dt) {
                    let away = pos.dist_2d(npc.home_pos);
                    send_home(rt, npc, away);
                    if cfg.debug_log {
                        log_line(format_args!("street NPC goes back to her pose ({away:.1} m away)"));
                    }
                }
            }
        }
        if !scared.is_empty() {
            self.spawner.set_cooldown(cfg.spawn_interval_secs);
        }
        for i in scared.into_iter().rev() {
            let npc = self.street_npcs.remove(i);
            let danger = npc.alarm.danger();
            if cfg.debug_log {
                log_line(format_args!(
                    "street NPC flees: {danger:?} (returning={}, nearest={})",
                    npc.returning_home,
                    npc.ped == nearest.1
                ));
            }
            // One voice at a time: the nearest one, without cutting an active encounter line.
            if npc.ped == nearest.1 && (self.engaged_npc.is_none() || !self.dialogues.is_talking()) {
                let eff_phone = if npc.returning_home || (!rt.is_ped_in_scenario(npc.ped) && npc.phone_call == held::PhoneCall::None) {
                    crate::npc_spawn::PhonePose::None
                } else {
                    phone_pose(npc.waiting_scenario)
                };
                self.dialogues.street_panic(rt, npc.ped, nearest.0, &npc.alarm, eff_phone, cfg);
            }
            // The game already makes her go, at her own pace: no task of ours on top of it.
            let_go(rt, &mut self.released, &npc, false, player_pos);
        }
    }

    /// Let go by the mod, or on her way back to her spot (no encounter for now): she only speaks when he
    /// hurts, threatens or shoves her.
    fn tick_released_with(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        player: PlayerState,
        player_pos: Vec3,
        dt: f32,
        cfg: &config::Config,
    ) {
        if self.released.is_empty() && self.street_npcs.iter().all(ActiveStreetNpc::open_to_him) {
            return;
        }
        let mut dead = Vec::new();
        let nearest = self.nearest_out_of_reach(rt, player, player_pos, dt, cfg, &mut dead);
        for w in &self.released {
            if w.alarm.threatens() || rt.is_ped_fleeing(w.ped) || rt.is_ped_intimidated(w.ped) {
                self.dialogues.frighten(w.ped);
            }
        }
        // `last_cry` itself refuses to interrupt an active speaker, so nearby street/released NPCs
        // can still cry out on death even while an encounter is underway.
        for (ped, zone) in dead {
            self.dialogues.last_cry(rt, ped, cfg);
            if rt.was_killed_by(ped, player_ped) {
                self.settle(ped, &zone.name, ClientEvent::Killed);
            }
        }
        let Some((ped, alarm, dist)) = nearest.filter(|_| self.engaged_npc.is_none()) else { return };
        let scene = StreetScene {
            ped,
            dist,
            on_foot: !player.in_vehicle,
            speed_mps: rt.get_entity_speed(player_ped),
            released: true,
            ..Default::default()
        }
        .alarmed(&alarm);
        self.dialogues.tick_released_voice(rt, &scene, cfg, dt);
    }

    /// The nearest of those he cannot call, what alarms her and how far she is.
    fn nearest_out_of_reach(
        &mut self,
        rt: &NativeRuntime,
        player: PlayerState,
        player_pos: Vec3,
        dt: f32,
        cfg: &config::Config,
        dead: &mut Vec<(Entity, std::sync::Arc<zones::ZoneDef>)>,
    ) -> Option<(Entity, Alarm, f32)> {
        let los = cfg.los_checks.then_some(&self.interaction.los);
        let gone = watch_released(rt, &mut self.released, player, player_pos, los, dt, dead);
        // Their alarm is already up to date (`tick_street_dangers`).
        let busy = self.street_npcs.iter().filter(|n| !n.open_to_him() && rt.does_entity_exist(n.ped) && !rt.is_entity_dead(n.ped));
        let busy = busy.map(|n| (n.ped, n.alarm, rt.get_entity_coords(n.ped).dist(player_pos)));
        busy.chain(gone).min_by(|a, b| a.2.total_cmp(&b.2))
    }

    /// Storm or daylight: they leave one by one and become ordinary pedestrians.
    fn tick_street_closing(&mut self, rt: &NativeRuntime, player_pos: Vec3, dt: f32, cfg: &config::Config) {
        self.street_closing_secs -= dt;
        if self.street_closing_secs > 0.0 {
            return;
        }
        self.street_closing_secs = STREET_CLOSING_SECS;
        if self.street_npcs.is_empty() {
            return;
        }
        let Some(why) = street_closed(rt.get_clock_hours(), rt.get_rain_level(), rt.get_prev_weather_hash(), cfg)
        else {
            return;
        };
        if cfg.debug_log {
            log_line(format_args!("street NPC leaves: {why:?}"));
        }
        // Not the thief who is putting his money away, nor someone held at gunpoint or threatened.
        let busy = self.theft.as_ref().and_then(Theft::pocketing);
        if let Some(i) = self
            .street_npcs
            .iter()
            .position(|n| busy != Some(n.ped) && !rt.is_ped_intimidated(n.ped) && !n.alarm.threatens())
        {
            self.walk_off(rt, i, player_pos);
        }
    }

    /// An empty car that stays before her hides her from the road: she walks off, and another may stand elsewhere. Not his
    /// car, not during an encounter, not while she has something else on her mind.
    fn tick_parked_cars(&mut self, rt: &NativeRuntime, player_ped: Entity, player_pos: Vec3, dt: f32, cfg: &config::Config) {
        let car = rt.get_vehicle_ped_is_using(player_ped);
        if car.is_valid() {
            self.his_car = car;
        }
        self.parked_scan_secs -= dt;
        if self.parked_scan_secs > 0.0 {
            return;
        }
        let since = PARKED_SCAN_SECS - self.parked_scan_secs;
        self.parked_scan_secs = PARKED_SCAN_SECS;
        let (his, met) = (self.his_car, self.engaged_npc.is_some());
        let mut hidden = None;
        for (i, npc) in self.street_npcs.iter_mut().enumerate() {
            let car = if met || !npc.open_to_him() || npc.alarm.danger().is_some() {
                Entity::NONE
            } else {
                spots::empty_car_before(rt, npc.home_pos, npc.road, npc.parked.0, his)
            };
            npc.parked = (car, if car.is_valid() && car == npc.parked.0 { npc.parked.1 + since } else { 0.0 });
            if npc.parked.1 >= PARKED_SECS {
                hidden = Some(i);
            }
        }
        if let Some(i) = hidden {
            if cfg.debug_log {
                log_line(format_args!("street NPC leaves: a car parked before her"));
            }
            self.walk_off(rt, i, player_pos);
            self.spawner.set_cooldown(cfg.spawn_interval_secs);
        }
    }

    /// Where no other woman may appear nearby: each one where she is now, and her own place while she is away from it.
    fn kept_apart(&self, rt: &NativeRuntime) -> Vec<Vec3> {
        self.street_npcs.iter().chain(&self.engaged_npc).flat_map(|n| [rt.get_entity_coords(n.ped), n.home_pos]).collect()
    }

    /// She leaves her spot on foot and becomes an ordinary pedestrian.
    fn walk_off(&mut self, rt: &NativeRuntime, i: usize, player_pos: Vec3) {
        let mut npc = self.street_npcs.remove(i);
        leave_spot(rt, &npc);
        let props = npc.phone_call.take_props();
        if props.iter().any(|p| p.is_valid()) {
            held::answer_call_with_saved(rt, &mut self.held, npc.ped, npc.waiting_scenario, player_pos, props);
            if !rt.is_ped_in_scenario(npc.ped) {
                rt.put_ped_phone_away(npc.ped);
            }
        } else {
            held::leave_pose(rt, npc.ped, npc.waiting_scenario, player_pos);
        }
        self.dialogues.stop_npc_line(npc.ped);
        if self.duo_chat_pair.is_some_and(|(a, b, _)| a == npc.ped || b == npc.ped) {
            self.duo_chat_pair = None;
        }
        rt.task_wander_standard(npc.ped);
        let_go(rt, &mut self.released, &npc, false, player_pos);
    }

    fn tick_phone_calls(&mut self, rt: &NativeRuntime, dt: f32) {
        for npc in &mut self.street_npcs {
            let interrupted = !rt.does_entity_exist(npc.ped)
                || rt.is_entity_dead(npc.ped)
                || rt.is_ped_fleeing(npc.ped)
                || rt.is_ped_intimidated(npc.ped);
            let keep_holding = !npc.returning_home
                && !npc.alarm.threatens()
                && self.dialogues.street_on_phone_call(npc.ped);
            held::tick_phone_call(rt, &mut npc.phone_call, npc.ped, keep_holding, interrupted, dt);
        }
    }

    /// Two waiting NPCs standing side by side (`TOGETHER_M`) exchange a short `chat_state` / `chat_resp`
    /// conversation and glance at each other while idle and within earshot of the player.
    fn tick_duo_chat(&mut self, rt: &NativeRuntime, player_pos: Vec3, dt: f32, cfg: &config::Config) {
        if let Some((a, b, left)) = &mut self.duo_chat_pair {
            *left -= dt;
            let keep = *left > 0.0
                && self.engaged_npc.is_none()
                && self.dialogues.is_talking()
                && self.street_npcs.iter().any(|n| n.ped == *a)
                && self.street_npcs.iter().any(|n| n.ped == *b)
                && rt.does_entity_exist(*a)
                && rt.does_entity_exist(*b)
                && !rt.is_entity_dead(*a)
                && !rt.is_entity_dead(*b)
                && !rt.is_ped_fleeing(*a)
                && !rt.is_ped_fleeing(*b)
                && !rt.is_ped_intimidated(*a)
                && !rt.is_ped_intimidated(*b)
                && !self.dialogues.in_danger(*a)
                && !self.dialogues.in_danger(*b);
            if keep {
                let (pa, pb) = (*a, *b);
                rt.set_ped_can_head_ik(pa, true);
                rt.set_head_ik_target_entity(pa, pb, resolve_player_head_bone_idx(rt, pb));
                rt.set_ped_can_head_ik(pb, true);
                rt.set_head_ik_target_entity(pb, pa, resolve_player_head_bone_idx(rt, pa));
            } else {
                self.duo_chat_pair = None;
            }
        }
        self.duo_chat_cooldown = (self.duo_chat_cooldown - dt).max(0.0);
        if self.engaged_npc.is_some()
            || self.street_npcs.len() < 2
            || self.duo_chat_cooldown > 0.0
            || self.dialogues.is_talking()
        {
            return;
        }
        let max_pair = *spots::TOGETHER_M.end();
        let ready = |n: &ActiveStreetNpc| {
            n.open_to_him()
                && n.alarm.danger().is_none()
                && n.phone_call == held::PhoneCall::None
                && phone_pose(n.waiting_scenario) != crate::npc_spawn::PhonePose::Call
                && rt.does_entity_exist(n.ped)
                && !rt.is_entity_dead(n.ped)
                && !rt.is_ped_fleeing(n.ped)
                && !rt.is_ped_intimidated(n.ped)
        };
        for i in 0..self.street_npcs.len() {
            if !ready(&self.street_npcs[i]) {
                continue;
            }
            let pos_i = rt.get_entity_coords(self.street_npcs[i].ped);
            for j in (i + 1)..self.street_npcs.len() {
                if !ready(&self.street_npcs[j]) {
                    continue;
                }
                let pos_j = rt.get_entity_coords(self.street_npcs[j].ped);
                if pos_i.dist_2d(pos_j) <= max_pair && pos_i.dist(player_pos).min(pos_j.dist(player_pos)) <= 22.0 {
                    self.duo_chat_flip = !self.duo_chat_flip;
                    let (a, b) = if self.duo_chat_flip {
                        (self.street_npcs[i].ped, self.street_npcs[j].ped)
                    } else {
                        (self.street_npcs[j].ped, self.street_npcs[i].ped)
                    };
                    if self.dialogues.duo_chat(rt, a, b, cfg) {
                        self.duo_chat_cooldown = 28.0;
                        self.duo_chat_pair = Some((a, b, 6.0));
                    } else {
                        self.duo_chat_cooldown = 8.0;
                    }
                    return;
                }
            }
        }
    }

    fn tick_returning_npcs(&mut self, rt: &NativeRuntime, player_pos: Vec3, dt: f32, debug_log: bool) {
        let pocketing = self.theft.as_ref().and_then(Theft::pocketing);
        self.street_npcs.retain_mut(|npc| {
            if !npc.returning_home || pocketing == Some(npc.ped) || !rt.does_entity_exist(npc.ped) || rt.is_entity_dead(npc.ped) {
                return true;
            }
            // Hands up at gunpoint: an order to walk or turn would put them down.
            if rt.is_ped_intimidated(npc.ped) {
                npc.walk.pause();
                return true;
            }
            let pos = rt.get_entity_coords(npc.ped);
            npc.return_home_elapsed += dt;
            let dist = pos.dist_2d(npc.home_pos);
            if npc.home_turn_secs > 0.0 {
                // She turns to her home heading at a limited rate; the scenario starts once she
                // faces it, never with an instant heading snap while she still moves.
                npc.home_turn_secs -= dt;
                let mut off = f32::INFINITY;
                if rt.get_entity_speed(npc.ped) <= TURN_MAX_SPEED_MPS {
                    off = turn_left(rt, npc.ped, npc.home_heading, dt);
                }
                if npc.home_turn_secs <= 0.0 || off <= TURNED_RAD {
                    npc.home_turn_secs = 0.0;
                    // Not quite turned in time: her pose starts the way she stands, no snap.
                    let heading = if off <= TURNED_RAD { npc.home_heading } else { rt.get_entity_heading(npc.ped) };
                    npc.returning_home = false;
                    held::finish(rt, &mut self.held, npc.ped);
                    npc.waiting_scenario = pose_at_home(held::resumed_pose(npc.waiting_scenario), dist, off <= TURNED_RAD);
                    rt.task_start_scenario_in_place_hash(npc.ped, npc.waiting_scenario, heading);
                    if debug_log {
                        log_line(format_args!(
                            "NPC resumed home scenario {:#010x} at ({:.1}, {:.1}, {:.1}) hdg={:.2} rad (dist={dist:.2} m, elapsed={:.1} s, turn_off={off:.2} rad)",
                            npc.waiting_scenario,
                            npc.home_pos.x,
                            npc.home_pos.y,
                            npc.home_pos.z,
                            npc.home_heading,
                            npc.return_home_elapsed
                        ));
                    }
                }
                return true;
            }
            match step_return_home(dist, npc.return_home_elapsed, npc.return_home_limit) {
                ReturnHomeStep::KeepWalking => walk_her(rt, npc.ped, &mut npc.walk, npc.home_pos, None, dt),
                // She walks up to the exact spot first: the game ignores the order to turn while she moves.
                ReturnHomeStep::Arrived
                    if rt.get_entity_speed(npc.ped) > TURN_MAX_SPEED_MPS && npc.return_home_elapsed < npc.return_home_limit => {}
                ReturnHomeStep::Arrived => {
                    turn_on_her_feet(rt, npc.ped, npc.home_heading);
                    npc.home_turn_secs = HOME_TURN_MAX_SECS;
                }
                ReturnHomeStep::TimedOut => {
                    // Navigation fallback: never strand or play a scenario on an obstacle.
                    rt.set_blocking_non_temp_events(npc.ped, false);
                    rt.clear_ped_tasks(npc.ped);
                    rt.task_wander_standard(npc.ped);
                    let_go(rt, &mut self.released, npc, false, player_pos);
                    if debug_log {
                        log_line(format_args!(
                            "returning NPC timed out (dist={dist:.2} m, elapsed={:.1} s) -> wander + release",
                            npc.return_home_elapsed
                        ));
                    }
                    return false;
                }
            }
            true
        });
    }

    /// The woman who waits beside this one was sent home a moment ago.
    fn other_just_left(&self, i: usize) -> bool {
        let home = self.street_npcs[i].home_pos;
        self.street_npcs.iter().any(|n| !n.open_to_him() && n.home_pos.dist_2d(home) <= *spots::TOGETHER_M.end())
    }

    /// The one who comes when he calls: the closest to him, or to a front window of his car.
    fn find_closest_street_npc(&self, rt: &NativeRuntime, player_pos: Vec3, veh: Entity) -> Option<(usize, f32)> {
        let mut from_buf = [player_pos, player_pos];
        let mut from_len = 1usize;
        if veh.is_valid() && self.street_npcs.len() > 1 {
            let window = |side| rt.get_offset_from_entity_in_world_coords(veh, compute_window_door_offset(rt, veh, side));
            let windows = [npc_spawn::WindowSide::Left, npc_spawn::WindowSide::Right].map(window);
            // No answer: from him, as on foot.
            if windows.iter().all(|w| w.is_finite_valid() && w.dist(player_pos) < 6.0) {
                from_buf = windows;
                from_len = 2;
            }
        }
        let from = &from_buf[..from_len];
        let mut best: Option<(usize, f32)> = None;
        for (i, npc) in self.street_npcs.iter().enumerate() {
            if !npc.open_to_him() {
                continue;
            }
            if !rt.does_entity_exist(npc.ped) || rt.is_entity_dead(npc.ped) {
                continue;
            }
            let at = rt.get_entity_coords(npc.ped);
            let d = from.iter().map(|w| at.dist(*w)).fold(f32::INFINITY, f32::min);
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best
    }

    /// Over two thousand files, too many for one frame: the voices in use go on meanwhile.
    fn read_new_voices(&mut self) {
        let (tx, rx) = channel();
        let (dir, cfg) = (self.mods_dir.clone(), self.hot_cfg.shared());
        let started = std::thread::Builder::new().name("street_services_voices".into()).spawn(move || {
            let _ = tx.send(read_voices(&dir, &cfg));
        });
        match started {
            Ok(_) => self.new_voices = Some(rx),
            Err(e) => log_line(format_args!("voice pack not reloaded: {e}")),
        }
    }

    fn take_new_voices(&mut self) {
        let Some(rx) = &self.new_voices else { return };
        match rx.try_recv() {
            Ok((pack, lips)) => {
                self.dialogues.set_voice_pack(pack);
                self.dialogues.lips.load(lips);
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {}
        }
        self.new_voices = None;
    }

    fn tick(&mut self, rt: &NativeRuntime) {
        // Every VK is read at most once per frame (A2).
        self.input.begin_frame();
        if self.hot_cfg.poll_reload() {
            let key = (
                self.hot_cfg.get().voice_pack_dir.clone(),
                self.hot_cfg.get().external_voice_pack,
                self.hot_cfg.get().player_voice_source,
                self.hot_cfg.get().player_jason_dir.clone(),
                self.hot_cfg.get().player_lucia_dir.clone(),
            );
            if key != self.voice_pack_key {
                self.voice_pack_key = key;
                self.read_new_voices();
            }
        }
        self.take_new_voices();
        let cfg = self.hot_cfg.shared();
        self.anim.poll_manifest(&self.mods_dir, &cfg);

        // Pause menu / loading / character switch: freeze everything (timers, menus, keys).
        let now = Instant::now();
        let gap = self.last_tick_instant.map_or(Duration::ZERO, |prev| now.saturating_duration_since(prev));
        let resumed_from_pause = gap > PAUSE_GAP_THRESHOLD;
        self.last_tick_instant = Some(now);
        if gap > VOICE_CUT_GAP {
            self.dialogues.stop_external_voice();
            self.rumble.stop(rt);
        }
        if resumed_from_pause {
            self.input.sync_keys(&tracked_keys(&cfg));
            self.post_pause_guard_secs = POST_PAUSE_GUARD_SECS;
        }
        let raw_dt = rt.raw_frame_time();
        let clock_paused = self.pause_clock.is_paused(rt.game_timer());
        if cfg.debug_log && clock_paused != self.pause_clock.logged {
            self.pause_clock.logged = clock_paused;
            log_line(format_args!("game clock {}", if clock_paused { "stopped: mod frozen" } else { "running" }));
        }
        if clock_paused || rt.is_world_paused_or_loading(raw_dt) {
            self.input.sync_keys(&tracked_keys(&cfg));
            self.post_pause_guard_secs = POST_PAUSE_GUARD_SECS;
            self.dialogues.stop_external_voice();
            self.rumble.stop(rt);
            // A fade, a loading or a character switch needs the game camera at once.
            if rt.is_world_loading() {
                self.window_shot.stop(rt, false);
                self.prompts.clear(rt);
                rt.clear_cabin_light();
            } else if cfg.cabin_light_in_menu
                && matches!(
                    self.interaction.machine.phase,
                    EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat
                )
            {
                rt.draw_cabin_light_catchup(rt.frame_count());
            }
            return;
        }

        let player_ped = rt.player_ped_id();
        let new_ped = player_ped != self.last_player_ped;
        if new_ped {
            if self.last_player_ped.is_valid() {
                log_line(format_args!("player ped changed: tearing the encounter down"));
                self.suspend(rt, player_ped);
                self.loot = LootTracker::default();
            }
            self.recovery.release(rt);
            self.loot_last_cash = None;
            self.cached_is_lucia = None;
            self.cached_player_head_bone = None;
            self.last_player_ped = player_ped;
        }
        let dt = bootstrap::sanitize_frame_time(raw_dt);
        if !player_ped.is_valid() || !rt.does_entity_exist(player_ped) || rt.is_entity_dead(player_ped) {
            if !self.suspended {
                self.last_word = self.ambush.last_word(rt, player_ped);
            }
            self.recovery.release(rt);
            self.suspend(rt, player_ped);
            self.dialogues.finish_line(rt, dt);
            // Once everything is torn down, which cuts the voices.
            if let Some(says) = self.last_word.as_mut().and_then(|w| w.tick(rt, dt))
                && let Some(her) = self.last_word.take().map(|w| w.her()).filter(|_| says)
            {
                self.dialogues.say(rt, &[Turn::Npc(her, DialogueMoment::AmbushWon, VoiceCue::PanicFlee)], &cfg, true);
            }
            return;
        }

        self.post_pause_guard_secs = (self.post_pause_guard_secs - dt).max(0.0);
        self.loot.tick(rt);
        self.loot_retry_secs = (self.loot_retry_secs - dt).max(0.0);
        let player_pos = rt.get_entity_coords(player_ped);
        let player_in_any_veh = if self.street_npcs.is_empty() && self.engaged_npc.is_none() {
            false
        } else {
            rt.is_ped_in_any_vehicle(player_ped)
        };
        for n in self.street_npcs.iter_mut().chain(self.engaged_npc.iter_mut()) {
            n.refusal_cooldown = (n.refusal_cooldown - dt).max(0.0);
            n.offended_secs = (n.offended_secs - dt).max(0.0);
            n.post_return_cooldown = (n.post_return_cooldown - dt).max(0.0);
            n.stare_secs = (n.stare_secs - dt).max(0.0);
            n.waits_for_a_call = n.waits_for_a_call
                && !(player_in_any_veh
                    && rt.get_entity_coords(n.ped).dist(player_pos) > cfg.hail_distance + 2.0);
        }
        self.recovery.tick_buff(rt, player_ped, dt);
        self.dialogues.tick(dt);
        self.dialogues.retain_npc_voices(|ped| {
            self.street_npcs.iter().chain(&self.engaged_npc).any(|n| n.ped == ped) || self.released.iter().any(|w| w.ped == ped)
                || self.ambush.her() == Some(ped)
        });
        let lang = GameLang::resolve(rt, &cfg);

        if !cfg.enabled {
            self.suspend(rt, player_ped);
            self.recovery.release(rt);
            return;
        }

        let model_key = rt.get_entity_model_key(player_ped);
        let is_lucia = match self.cached_is_lucia {
            Some((p, k, v)) if p == player_ped && k == model_key => v,
            _ => {
                let v = detect_is_lucia(rt, player_ped, model_key);
                self.cached_is_lucia = Some((player_ped, model_key, v));
                v
            }
        };
        self.is_lucia = is_lucia;
        let best = if cfg.client_memory { self.reputation.best_rank(is_lucia) } else { ClientRank::Stranger };
        self.recovery.sync_base_recharge(rt, player_ped, best.recharge_base());
        if cfg.client_memory {
            self.reputation.tick(is_lucia, dt);
        }
        if model_key != 0 && model_key != self.last_player_model_key {
            self.last_player_model_key = model_key;
            log_line(format_args!(
                "player model key changed: {model_key:#x} (lucia={is_lucia}, male={:?})",
                rt.is_ped_male(player_ped)
            ));
        }
        if cfg.jason_only && is_lucia {
            log_once(
                0x501A_0002,
                format_args!("player is Lucia and jason_only=true; street encounters paused for anatomical fit"),
            );
            self.suspend(rt, player_ped);
            return;
        }
        self.tick_loot_pickup(rt, player_ped, dt);

        self.suspended = false;

        let pveh = rt.get_vehicle_ped_is_using(player_ped);
        let in_veh = pveh.is_valid() && rt.does_entity_exist(pveh);
        let pveh_model_key = if in_veh { rt.get_entity_model_key(pveh) } else { 0 };
        // Before any early return: a goodbye outlives the encounter that started it.
        let voices_possible = self.dialogues.is_talking()
            || !self.street_npcs.is_empty()
            || self.engaged_npc.is_some()
            || !self.released.is_empty()
            || self.ambush.is_active();
        if voices_possible {
            let listener = self.listener_with(rt, player_ped, player_pos, pveh, pveh_model_key, &cfg);
            self.dialogues.tick_exchange(rt, player_ped, is_lucia, listener, &cfg, dt);
        }

        if !player_pos.is_finite_valid() {
            return;
        }

        // 1. Prune dead/distant ambient street NPCs, advance walk-home returns.
        self.prune_street_npcs(rt, player_pos, cfg.despawn_distance);
        let need_player_state = !self.street_npcs.is_empty() || !self.released.is_empty();
        let player_state = if need_player_state {
            PlayerState::read(rt, player_ped)
        } else {
            PlayerState::default()
        };
        self.tick_street_dangers_with(rt, player_state, player_pos, dt, &cfg);
        self.tick_street_closing(rt, player_pos, dt, &cfg);
        self.tick_parked_cars(rt, player_ped, player_pos, dt, &cfg);
        self.tick_returning_npcs(rt, player_pos, dt, cfg.debug_log);
        self.tick_released_with(rt, player_ped, player_state, player_pos, dt, &cfg);
        self.tick_wrongs(rt, player_ped);
        self.tick_theft(rt, player_pos, dt, &cfg);
        self.tick_phone_calls(rt, dt);
        self.tick_duo_chat(rt, player_pos, dt, &cfg);
        held::tick(rt, &mut self.held, dt);

        // 2. Poll pending async NPC spawn into the street roster (varied waiting poses).
        if let Some(spawned) = self.spawner.poll_pending(rt, &cfg) {
            self.street_npcs.push(spawned);
        }
        let mut homes_buf = [Vec3::default(); MAX_STREET_NPCS + 1];
        let mut homes_len = 0usize;
        for n in self.street_npcs.iter().chain(&self.engaged_npc) {
            if homes_len < homes_buf.len() {
                homes_buf[homes_len] = n.home_pos;
                homes_len += 1;
            }
        }
        self.spawner.give_back(rt, &homes_buf[..homes_len]);

        // 3. When below MAX_STREET_NPCS (and not mid-service), populate sidewalks in the current zone.
        let total_managed = self.street_npcs.len() + usize::from(self.engaged_npc.is_some());
        let spawn_ok = {
            let (veh_tier, speed) = if in_veh {
                (classify_vehicle_model(pveh_model_key), rt.get_entity_speed(pveh))
            } else {
                (VehicleTier::Standard, rt.get_entity_speed(player_ped))
            };
            spawn_allowed_for_vehicle(in_veh, veh_tier, speed)
        };
        // Whatever he does meanwhile.
        self.spawner.wait(dt);
        if total_managed < MAX_STREET_NPCS
            && spawn_ok
            && matches!(
                self.interaction.machine.phase,
                EncounterPhase::Idle | EncounterPhase::WaitingForHail
            )
            && let Some(zone) = resolve_zone(player_pos.x, player_pos.y, &cfg)
        {
            let mut env: Option<(u8, f32, u32)> = None;
            let mut read_env = || *env.get_or_insert_with(|| (rt.get_clock_hours(), rt.get_rain_level(), rt.get_prev_weather_hash()));
            let mut first_val: Option<bool> = None;
            let mut is_first = || {
                *first_val.get_or_insert_with(|| {
                    if !nobody_in(&zone, self.street_npcs.iter().chain(&self.engaged_npc)) {
                        return false;
                    }
                    let (h, r, w) = read_env();
                    first_always_comes(h, r, w, &cfg)
                })
            };
            if self.spawner.is_ready(&mut is_first) {
                let first = is_first();
                let (hour, rain, weather_hash) = read_env();
                let heading_rad = rt.get_entity_heading(player_ped);
                let existing_positions = self.kept_apart(rt);
                let mut used_scenarios = [0u32; MAX_STREET_NPCS + 1];
                let mut used_len = 0usize;
                for n in self.street_npcs.iter().chain(&self.engaged_npc) {
                    if used_len < used_scenarios.len() {
                        used_scenarios[used_len] = n.waiting_scenario;
                        used_len += 1;
                    }
                }
                let _ = self.spawner.try_begin_spawn(
                    rt,
                    &zone,
                    player_pos,
                    heading_rad,
                    if in_veh { pveh } else { Entity::NONE },
                    &existing_positions,
                    MAX_STREET_NPCS - total_managed,
                    first,
                    &used_scenarios[..used_len],
                    hour,
                    rain,
                    weather_hash,
                    &cfg,
                );
            }
        }

        // A mugger comes for the parked car. Ticked before any return: he may outlive the encounter.
        let with_them = self.ambush.her();
        let mugger_threat =
            self.ambush.tick(rt, player_ped, self.interaction.player_veh, self.interaction.machine.phase, dt);
        if let Some(her) = with_them.filter(|_| self.ambush.her().is_none()) {
            self.dialogues.stop_npc_line(her);
        }
        // Keep dropped accomplices tracked in `released` so their pain/death cries still play (0 rep penalty: already settled).
        for ped in self.ambush.drain_dropped_accomplices() {
            if let Some(zone) = self.accomplice_zone.clone()
                && !self.released.iter().any(|w| w.ped == ped)
            {
                self.released.push(Released {
                    ped,
                    zone,
                    damage: DamageWatch::now(rt, ped),
                    alarm: Alarm::default(),
                });
            }
        }
        if !self.ambush.is_active() && self.ambush.her().is_none() {
            self.accomplice_zone = None;
        }
        self.relock_doors(rt, self.engaged_npc.is_some().then_some(self.interaction.player_veh));
        if let Some((her, moment)) = self.ambush.her_line(rt, player_ped, self.dialogues.is_talking(), dt) {
            self.dialogues.say(rt, &[Turn::Npc(her, moment, VoiceCue::PanicFlee)], &cfg, true);
        }

        self.sync_police_awareness(rt, player_ped);

        // 4. Select active candidate: either the already engaged NPC, or the nearest waiting street NPC.
        let (target_ped, zone, candidate_street_idx) = if let Some(ref eng) = self.engaged_npc {
            (eng.ped, eng.zone.clone(), None)
        } else if let Some((idx, _)) = self.find_closest_street_npc(rt, player_pos, if in_veh { pveh } else { Entity::NONE }) {
            if self.interaction.machine.phase == EncounterPhase::Idle {
                self.interaction.machine.arm_npc();
            }
            let n = &self.street_npcs[idx];
            (n.ped, n.zone.clone(), Some(idx))
        } else {
            if self.interaction.machine.phase != EncounterPhase::Idle {
                self.interaction.cleanup();
            }
            // No candidate: hide a stale prompt and keep the key states current (A2).
            self.prompts.clear(rt);
            self.input.sync_keys(&tracked_keys(&cfg));
            return;
        };
        let rank = self.client_rank(&zone.name);
        self.interaction.price_factor = rank.price_factor();

        let spare_keys = self.prompts.needs_spare_keys(rt, &cfg);
        let mut triggers = self.interaction.poll_triggers(rt, &cfg, &mut self.input, spare_keys, dt);
        // While the mod's own camera shows the window, the loader takes the car as in a cutscene: it draws Shift, the
        // first key of the A button by default, but keeps Shift for leaning. Read every frame: held before is no press.
        let shift = self.input.key_just_pressed(VK_SHIFT);
        if self.interaction.machine.phase == EncounterPhase::LeaningOnCar && self.window_shot.is_active() {
            triggers.menu_confirm |= shift;
        }
        let mut prompt_ev = self.prompts.poll_events(rt, &cfg);
        prompt_ev.hail_pressed = self.interaction.horn(prompt_ev.hail_pressed, &cfg);
        if !PromptController::reads_actions(rt, &cfg) {
            apply_prompt_events(
                self.interaction.machine.phase,
                self.interaction.affordable_mask(),
                prompt_ev,
                &mut triggers,
            );
        }
        if self.post_pause_guard_secs > 0.0 {
            triggers.cancel_pressed = false;
            triggers.menu_confirm = false;
            triggers.quick_slot = None;
        }
        if triggers.hail_pressed {
            self.horn_grace_secs = HORN_GRACE_SECS;
        }
        let mut snap = self
            .interaction
            .sample_snapshot(rt, player_ped, target_ped, dt, &cfg);
        // While attached directly to the vehicle's `seat_pside_f` bone (the original game's `SYNCHRONIZED_SCENE`
        // mode), `CLEAR_PED_TASKS_IMMEDIATELY` drops the native seat flag — keep the encounter alive.
        // Only while she is really attached to the player's (existing) car and alive (A3).
        if self.anim.is_scene_attached()
            && self.interaction.player_veh.is_valid()
            && rt.does_entity_exist(self.interaction.player_veh)
            && snap.npc_alive
        {
            snap.npc_in_player_veh = true;
        }
        snap.cabin_scene_busy = self.anim.scene_active();
        snap.dialogue_busy = self.dialogues.is_talking();
        snap.blacklisted = rank == ClientRank::Blacklisted;
        // She treats the mugger like any intruder.
        if mugger_threat && self.interaction.machine.phase.is_in_car() {
            snap.intruder = true;
        }
        // With him, nothing he does scares her: she waits until the player is out, then hits him too (a thief at
        // the driver's door: she keeps her seat, and leaves with him). He drives off: she runs.
        let accomplice = self.ambush.is_accomplice() && self.interaction.machine.phase.is_in_car();
        if accomplice {
            snap.gunfire_or_explosion = false;
            snap.shocking_event = false;
            (snap.light_impact, snap.violent_shock, snap.reckless_driving) = (false, false, false);
            snap.eligibility.armed_or_shooting = false;
            snap.intruder |= snap.veh_speed_mps > ACCOMPLICE_LEAVES_MPS;
            if self.ambush.is_active() && (!snap.player_in_same_veh || self.ambush.takes_the_wheel()) && snap.npc_alive {
                if let Some(active) = self.engaged_npc.take() {
                    self.settled_with(active.ped);
                    self.accomplice_zone = Some(active.zone.clone());
                    let spent = self.interaction.machine.total_cash_spent_session;
                    if spent > 0 {
                        let base = loot_base_from_roll(self.next_rand(), cfg.loot_base_cash_min, cfg.loot_base_cash_max);
                        // Thief flag = true so recovering paid money from an ambush accomplice incurs no reputation penalty.
                        self.loot.register(active.ped, &active.zone.name, spent, base, true);
                    }
                }
                self.anim.stop_sequence(rt, player_ped, target_ped);
                self.dialogues.stop_external_voice();
                self.teardown_engaged(rt, player_ped, false, false);
                self.ambush.join(rt, target_ped);
                self.dialogues.embolden(target_ped);
                return;
            }
        }
        snap.accomplice = self.ambush.is_accomplice();
        snap.attacked = self.ambush.is_active();
        snap.pulled_out = self.ambush.pulls_her_out(rt) || self.ambush.keeps_her_in(rt, player_ped, target_ped);
        snap.mugged = self.ambush.suppresses_combat() || snap.accomplice;
        // The fight he starts is not the client's doing (but nobody is hailed during it).
        if self.ambush.suppresses_combat() && self.interaction.machine.phase != EncounterPhase::WaitingForHail {
            snap.eligibility.in_combat = false;
        }
        snap.npc_refusal_cooldown = match (candidate_street_idx, self.engaged_npc.as_ref()) {
            (Some(i), _) => self.street_npcs.get(i).map_or(0.0, |n| n.refusal_cooldown),
            (None, Some(eng)) => eng.refusal_cooldown,
            (None, None) => 0.0,
        };
        if let Some(n) = candidate_street_idx.and_then(|i| self.street_npcs.get(i)) {
            snap.offended = n.offended_secs > 0.0;
            snap.had_enough = n.had_enough_of == Some(self.is_lucia);
            snap.waits_for_a_call = n.waits_for_a_call;
        }
        snap.other_just_left = candidate_street_idx.is_some_and(|i| self.other_just_left(i));
        snap.service_clock_running = self.anim.clock_ready();
        if let Some(active_tier) = self.interaction.machine.active_service {
            snap.service_duration_secs = self.anim.effective_service_duration(active_tier);
            snap.witness_pace = self.anim.witness_pace(active_tier);
        }
        if self.interaction.active_window_side == crate::npc_spawn::WindowSide::Left {
            snap.boarding_timeout_bonus = BOARDING_DETOUR_TIMEOUT_SECS;
        }
        snap.passenger_door_blocked = self.interaction.machine.phase == EncounterPhase::BoardingVehicle
            && rt.is_seat_entry_blocked(target_ped, self.interaction.player_veh, 0);
        snap.post_chat_roll = self.next_rand_unit();
        snap.npc_crossing_vehicle_path = self.boarding_detour_active && {
            let veh = self.interaction.player_veh;
            let (car, she, heading) = (rt.get_entity_coords(veh), rt.get_entity_coords(target_ped), rt.get_entity_heading(veh));
            let half_w = rt.get_model_dimensions(rt.get_entity_model_key(veh)).map_or(1.0, |(_, max_d)| max_d.x.clamp(0.7, 1.6));
            (she.x - car.x) * heading.cos() + (she.y - car.y) * heading.sin() < half_w
        };

        let prev_phase = self.interaction.machine.phase;
        let cmd = self
            .interaction
            .machine
            .step(&snap, &triggers, &zone, &cfg);
        let phase_now = self.interaction.machine.phase;
        // Police close or the player ducking while she is inside: she keeps quiet (one police warning).
        let in_car_now = phase_now.is_in_car();
        self.dialogues.set_police_hush((snap.police_nearby || snap.player_ducking) && in_car_now);
        if phase_now == EncounterPhase::FleeingAbort && !self.ambush.is_accomplice() {
            self.dialogues.frighten(target_ped);
        }
        // Light / medium bump while moving (never while parked & hit from outside, nor mid-service): shock/curse lines.
        let hushed = snap.police_nearby || snap.player_ducking;
        if snap.light_impact && in_car_now && !hushed && !snap.was_parked && phase_now != EncounterPhase::InService {
            self.dialogues.say(
                rt,
                &[
                    Turn::Npc(target_ped, DialogueMoment::LightBump, VoiceCue::AbruptDriveShock),
                    Turn::Player(PlayerLine::Sorry),
                ],
                &cfg,
                false,
            );
        }
        if prev_phase == EncounterPhase::SeekingSeclusion
            && phase_now == EncounterPhase::ServiceSelection
            && !self.ambush_rolled
        {
            self.ambush_rolled = true;
            if self.next_rand_unit() < ambush_chance(cfg.ambush_chance, zone.tier) {
                let delay = 5.0 + 7.0 * self.next_rand_unit();
                let roll = self.next_rand();
                let accomplice = self.next_rand_unit() < self.accomplice_odds(&zone, cfg.accomplice_chance);
                self.ambush.plan(delay, roll, target_ped, accomplice);
            }
        }
        // Police patrol tension / witness alert halfway to the wanted level: warn once per build-up independently.
        let patrol_t = self.interaction.machine.police_tension;
        let witness_t = self.interaction.machine.witness_alert;
        if patrol_t <= 0.0 {
            self.patrol_tension_warned = false;
        }
        if witness_t <= 0.0 {
            self.witness_alert_warned = false;
        }
        let patrol_warn = patrol_t >= POLICE_TENSION_WARN_LEVEL && !self.patrol_tension_warned;
        let witness_warn = witness_t >= POLICE_TENSION_WARN_LEVEL && !self.witness_alert_warned;
        if patrol_warn || witness_warn {
            if patrol_warn {
                self.patrol_tension_warned = true;
            }
            if witness_warn {
                self.witness_alert_warned = true;
            }
            self.dialogues.say(
                rt,
                &[
                    Turn::Npc(target_ped, DialogueMoment::PoliceTensionWarning, VoiceCue::InCarPoliceWarn),
                    Turn::Player(PlayerLine::CalmDown),
                ],
                &cfg,
                true,
            );
        }
        // No payment with a patrol around: she says why once, and not again as the tension grows.
        if phase_now == EncounterPhase::ServiceSelection
            && snap.police_nearby
            && cfg.police_mode != config::PoliceMode::Off
            && self.dialogues.take_police_warning()
        {
            self.patrol_tension_warned = true;
            let her = Turn::Npc(target_ped, DialogueMoment::InCarPoliceNearby, VoiceCue::InCarPoliceWarn);
            self.dialogues.say(rt, &[her], &cfg, true);
        }
        // Refresh price quotes & cash balance when entering ServiceSelection.
        // (Handbrake is forced only during `InService`: see `sync_vehicle_overrides`.)
        if prev_phase != EncounterPhase::ServiceSelection
            && phase_now == EncounterPhase::ServiceSelection
        {
            self.interaction.quotes =
                build_menu_quotes(zone.tier, self.interaction.veh_tier, cfg.price_multiplier * self.interaction.price_factor);
            self.interaction.cached_cash = query_wallet_cash(rt, player_ped);
            if cfg.debug_log {
                log_line(format_args!("service menu: mask={:#05b}", self.interaction.affordable_mask()));
            }
            self.offer_due = true;
        }

        let offer_blocked = (snap.police_nearby && cfg.police_mode != config::PoliceMode::Off)
            || snap.player_ducking
            || snap.attacked;
        if offer_now(&mut self.offer_due, phase_now, snap.veh_speed_mps, self.dialogues.is_talking(), offer_blocked) {
            let moment = if self.interaction.machine.services_completed_count == 0 {
                DialogueMoment::InCarSecludedReady
            } else {
                DialogueMoment::InCarOfferAgain
            };
            self.dialogues.trigger(
                rt, target_ped, moment, VoiceCue::InCarAgree,
                zone.tier, lang, &cfg, true,
            );
        }

        let npc_ped = target_ped;
        // Car compliments (`nice_car*`) only for a Sport / LuxuryVip car.
        self.dialogues.set_vehicle_tier(self.interaction.veh_tier);

        // 1. The waiting NPC: callouts to a slow car, phone call, reactions to the player.
        let hail_unanswered = triggers.hail_pressed
            && matches!(cmd, MachineCommand::None)
            && !self.interaction.machine.remembers_hail()
            && !snap.had_enough
            && !snap.mugged;
        let roll = self.next_rand_unit();
        if phase_now == EncounterPhase::WaitingForHail
            && matches!(cmd, MachineCommand::None)
            && let Some(npc) = candidate_street_idx.and_then(|i| self.street_npcs.get_mut(i))
        {
            let eff_phone = if npc.returning_home || (!rt.is_ped_in_scenario(npc.ped) && npc.phone_call == held::PhoneCall::None) {
                crate::npc_spawn::PhonePose::None
            } else {
                phone_pose(npc.waiting_scenario)
            };
            let scene = StreetScene {
                ped: npc_ped,
                dist: snap.dist_player_npc,
                hail_range: cfg.hail_distance,
                on_foot: !snap.eligibility.in_vehicle,
                address: if snap.eligibility.in_vehicle { None } else { addresses(rt, npc_ped) },
                he_speaks: rt.is_any_speech_playing(player_ped),
                stares: snap.dist_player_npc < 4.0 && stares_at(rt, player_ped, player_pos, rt.get_entity_coords(npc_ped)),
                speed_mps: if snap.eligibility.in_vehicle {
                    snap.veh_speed_mps
                } else {
                    rt.get_entity_speed(player_ped)
                },
                unanswered_hail: hail_unanswered && snap.player_drives && snap.dist_player_npc <= cfg.hail_distance,
                phone: eff_phone,
                refuses: would_refuse(&snap, &zone, &cfg),
                cold: snap.offended || snap.blacklisted,
                roll,
                ..Default::default()
            }
            .alarmed(&npc.alarm);
            let said = self.dialogues.tick_street_voice(rt, &scene, &cfg, dt);
            if said.is_some_and(offends) {
                npc.offended_secs = cfg.refusal_cooldown_secs;
            }
            match said {
                Some(m) if m.is_ongoing_phone_call() => {
                    held::begin_phone_call(rt, &mut npc.phone_call, npc.waiting_scenario, npc.ped, player_pos);
                }
                Some(DialogueMoment::Greeted(_) | DialogueMoment::Taunted(_)) => {
                    npc.stare_secs = STARE_SECS;
                    let her_pos = rt.get_entity_coords(npc.ped);
                    let her_hdg = rt.get_entity_heading(npc.ped);
                    if should_turn_to_speaker(her_hdg, her_pos, player_pos, npc.waiting_scenario) {
                        if rt.is_ped_in_scenario(npc.ped) {
                            if held::holds(npc.waiting_scenario) {
                                held::answer_call_with_saved(
                                    rt,
                                    &mut self.held,
                                    npc.ped,
                                    npc.waiting_scenario,
                                    player_pos,
                                    npc.phone_call.take_props(),
                                );
                            } else {
                                held::leave_pose(rt, npc.ped, npc.waiting_scenario, player_pos);
                            }
                        }
                        rt.task_turn_ped_to_face_entity(npc.ped, player_ped, 3500);
                    }
                }
                Some(
                    DialogueMoment::BumpedOnFoot(_)
                    | DialogueMoment::Loitering
                    | DialogueMoment::PhoneLoitering,
                ) => {
                    npc.stare_secs = STARE_SECS;
                }
                _ => {}
            }
        }

        // 2. In-car chatter while driving around looking for a discreet spot.
        if self.interaction.machine.phase == EncounterPhase::SeekingSeclusion
            && matches!(cmd, MachineCommand::None)
            && self.interaction.machine.state_elapsed > 3.5
        {
            self.dialogues.maybe_in_car_chatter(
                rt,
                npc_ped,
                snap.seclusion,
                zone.tier,
                lang,
                &cfg,
            );
        }

        match cmd {
            MachineCommand::None => {}
            MachineCommand::ShowRefusal(reason) => {
                if cfg.debug_log {
                    log_line(format_args!(
                        "NPC refused hail: {reason:?} (cooldown={:.1}s)",
                        snap.npc_refusal_cooldown
                    ));
                }
                if self.dialogues.street_on_phone_call(npc_ped) {
                    self.dialogues.leave_street();
                }
                self.dialogues.trigger(
                    rt,
                    npc_ped,
                    DialogueMoment::NpcRefused(reason),
                    VoiceCue::RefusalAnnoyed,
                    zone.tier,
                    lang,
                    &cfg,
                    true,
                );
                // Per-NPC cooldown before she can refuse again (B5).
                if let Some(n) = candidate_street_idx.and_then(|i| self.street_npcs.get_mut(i)) {
                    n.refusal_cooldown = cfg.refusal_cooldown_secs;
                } else if let Some(eng) = self.engaged_npc.as_mut() {
                    eng.refusal_cooldown = cfg.refusal_cooldown_secs;
                }
            }
            MachineCommand::BeginApproach => {
                // Promote selected street NPC into the active encounter slot.
                if let Some(idx) = candidate_street_idx
                    && idx < self.street_npcs.len()
                {
                    let mut picked = self.street_npcs.swap_remove(idx);
                    picked.returning_home = false;
                    // The encounter watches her from here; afterwards the watch starts afresh.
                    self.interaction.damage = std::mem::take(&mut picked.damage);
                    picked.alarm = Default::default();
                    self.engaged_npc = Some(picked);
                }
                self.hurt_before = rt.was_hurt_by(npc_ped, player_ped);
                let veh = rt.get_vehicle_ped_is_using(player_ped);
                self.interaction.player_veh = veh;
                // Choose left (driver) or right (passenger) front window preferring sidewalk / curb.
                let side = pick_best_window_side(rt, veh, npc_ped);
                self.interaction.active_window_side = side;
                // From here on the encounter decides what she does.
                rt.set_blocking_non_temp_events(npc_ped, true);
                let (pose, saved_props) = if let Some(eng) = self.engaged_npc.as_mut() {
                    (eng.waiting_scenario, eng.phone_call.take_props())
                } else {
                    (0, [Entity::NONE; 2])
                };
                self.duo_chat_pair = None;
                self.dialogues.embolden(npc_ped);
                held::answer_call_with_saved(rt, &mut self.held, npc_ped, pose, player_pos, saved_props);
                self.dialogues.leave_street();
                self.dialogues.stop_npc_line(npc_ped);
                self.dialogues.say(
                    rt,
                    &[
                        Turn::Player(PlayerLine::Greeting),
                        Turn::Npc(npc_ped, DialogueMoment::ApproachingCar, VoiceCue::ApproachCar),
                    ],
                    &cfg,
                    true,
                );
                let door_off = compute_window_door_offset(rt, veh, side);
                self.approach = Walk::default();
                walk_her(rt, npc_ped, &mut self.approach, rt.get_offset_from_entity_in_world_coords(veh, door_off), Some((veh, door_off)), 0.0);
                if cfg.debug_log {
                    log_line(format_args!(
                        "NPC approaching {:?} window in {} (veh_tier={:?}, door_off=({:.2}, {:.2}))",
                        side, zone.name, self.interaction.veh_tier, door_off.x, door_off.y
                    ));
                }
            }
            MachineCommand::BeginCarLean => {
                let veh = self.interaction.player_veh;
                if veh.is_valid() && rt.does_entity_exist(veh) {
                    let side = self.interaction.active_window_side;
                    let win_idx = side.window_index();
                    let intact = self.open_window(rt, veh, win_idx);
                    let veh_hdg = rt.get_entity_heading(veh);
                    let stand_hdg = window_lean_heading(veh_hdg, side);
                    let door_off = compute_window_door_offset(rt, veh, side);
                    // Turned to the window by the game, or at a limited rate (per frame below), not snapped.
                    rt.clear_ped_tasks(npc_ped);
                    self.lean_turn_target = Some((stand_hdg, false));
                    rt.set_ped_can_head_ik(npc_ped, true);
                    rt.set_head_ik_target_entity(
                        npc_ped,
                        player_ped,
                        resolve_player_head_bone_idx(rt, player_ped),
                    );
                    if cfg.window_shot && !game_view_is_first_person(rt, player_ped) {
                        let s = if side == crate::npc_spawn::WindowSide::Left { -1.0 } else { 1.0 };
                        self.window_shot.start(rt, veh, s, &cfg, &mut self.interaction.los);
                    }
                    self.dialogues.trigger(
                        rt,
                        npc_ped,
                        if rank.is_regular() { DialogueMoment::RegularAtWindow } else { DialogueMoment::AtCarWindow },
                        VoiceCue::AtWindow,
                        zone.tier,
                        lang,
                        &cfg,
                        true,
                    );
                    if cfg.debug_log {
                        log_line(format_args!(
                            "NPC standing at {:?} window (win_idx={win_idx}, intact={intact:?}, hdg={stand_hdg:.2} rad, door_off=({:.2}, {:.2}))",
                            side, door_off.x, door_off.y
                        ));
                    }
                }
            }
            MachineCommand::ReturnToStreet => {
                self.roll_window_up_if_needed(rt);
                self.relock_doors(rt, None);
                self.lean_turn_target = None;
                rt.clear_ped_tasks(npc_ped);
                // On foot: the player walked away from her (distinct line, A3).
                // Left at the window / on her way without a word: `shout_ignored`.
                // Her 18 s approach timeout with the car still stopped near her is not his doing (something in
                // her way): she goes back without a word.
                let approach_timed_out = prev_phase == EncounterPhase::ApproachingVehicle
                    && snap.veh_speed_mps <= 3.5
                    && snap.dist_player_npc <= 28.0
                    && snap.eligibility.passenger_seat_free;
                if let Some(moment) = walking_away_line(prev_phase, snap.eligibility.in_vehicle, triggers.cancel_pressed, approach_timed_out) {
                    let her = Turn::Npc(npc_ped, moment, VoiceCue::DeclineWalkAway);
                    if moment == DialogueMoment::PlayerDeclined && triggers.cancel_pressed {
                        self.dialogues.say(rt, &[Turn::Player(PlayerLine::Refuse), her], &cfg, true);
                    } else {
                        self.dialogues.say(rt, &[her], &cfg, true);
                    }
                }
                if let Some(her) = &mut self.engaged_npc {
                    her.waits_for_a_call = snap.player_in_same_veh
                        && (triggers.cancel_pressed
                            || matches!(prev_phase, EncounterPhase::LeaningOnCar | EncounterPhase::BoardingVehicle)
                            || approach_timed_out);
                }
                self.return_engaged_to_street(rt, &cfg, triggers.cancel_pressed, player_pos);
                self.interaction.player_veh = Entity::NONE;
            }
            MachineCommand::BeginBoarding => {
                self.roll_window_up_if_needed(rt);
                let veh = self.interaction.player_veh;
                if veh.is_valid() {
                    self.unlock_for_boarding(rt, veh, &cfg);
                    rt.clear_ped_tasks(npc_ped);
                    self.dialogues.say(
                        rt,
                        &[
                            Turn::Player(PlayerLine::Accept),
                            Turn::Npc(npc_ped, DialogueMoment::PlayerAccepted, VoiceCue::AcceptBoard),
                        ],
                        &cfg,
                        true,
                    );
                    // When accepted at the left/driver window, walk around the front bumper to the
                    // passenger (`Right`) door FIRST so `TASK_ENTER_VEHICLE(..., seat=0)` never
                    // yanks the player out of the driver seat.
                    if self.interaction.active_window_side == crate::npc_spawn::WindowSide::Left {
                        self.boarding_detour_active = true;
                        self.boarding_detour_elapsed = 0.0;
                        self.approach = Walk::default();
                        if cfg.debug_log {
                            log_line(format_args!("NPC accepted on Left window -> walking around to the passenger door"));
                        }
                    } else {
                        self.boarding_detour_active = false;
                        rt.task_enter_vehicle(npc_ped, veh, 9000, 0, 1.0);
                        if cfg.debug_log {
                            log_line(format_args!(
                                "NPC boarding seat 0 (npc_dist={:.2} m, veh_speed={:.2} m/s, seat_free={})",
                                snap.dist_player_npc,
                                snap.veh_speed_mps,
                                rt.is_vehicle_seat_free(veh, 0)
                            ));
                        }
                    }
                }
            }
            MachineCommand::RequestPayment(tier) => {
                match self
                    .interaction
                    .execute_payment(rt, player_ped, tier)
                {
                    PaymentOutcome::Paid {
                        transaction_id,
                        amount,
                    } => {
                        log_line(format_args!(
                            "paid ${amount} (tx={transaction_id}) for {:?} in {}",
                            tier,
                            zone.name
                        ));
                        if !self.interaction.machine.confirm_payment_succeeded(tier, amount) {
                            log_line(format_args!(
                                "payment confirmation ignored (already paid / phase changed)"
                            ));
                        } else {
                            self.recovery.reset_service_progress();
                            self.remember(&zone.name, ClientEvent::Paid(amount));
                            // His rank may have changed: what he can still afford is counted at her new prices.
                            self.interaction.price_factor = self.client_rank(&zone.name).price_factor();
                            self.interaction.quotes =
                                build_menu_quotes(zone.tier, self.interaction.veh_tier, cfg.price_multiplier * self.interaction.price_factor);
                            // The view is the player's (external F7): only read whether it is first person.
                            let fps_view = game_view_is_first_person(rt, player_ped);
                            // Never play `_male` driver clips on Lucia even when `jason_only = false`.
                            self.anim.begin_sequence(
                                rt,
                                player_ped,
                                npc_ped,
                                self.interaction.player_veh,
                                tier,
                                &cfg,
                                !is_lucia,
                                fps_view,
                            );
                            self.suspension_t_prev = 0.0;
                            self.dialogues.say(
                                rt,
                                &[
                                    Turn::Player(PlayerLine::Payment),
                                    Turn::Npc(npc_ped, DialogueMoment::InCarPaid, VoiceCue::PaymentAccepted),
                                ],
                                &cfg,
                                true,
                            );
                        }
                    }
                    PaymentOutcome::InsufficientFunds { .. } => {
                        self.dialogues.say(
                            rt,
                            &[
                                Turn::Npc(npc_ped, DialogueMoment::InCarNoFunds, VoiceCue::NoFundsAnnoyed),
                                Turn::Player(PlayerLine::Refuse),
                            ],
                            &cfg,
                            true,
                        );
                        if self.interaction.affordable_mask() == 0 {
                            self.interaction.machine.exit_no_funds();
                        } else if !self.anim.scene_active() {
                            rt.task_turn_ped_to_face_entity(npc_ped, player_ped, 1500);
                        }
                    }
                    PaymentOutcome::Unavailable => {
                        log_once(
                            1,
                            format_args!("wallet debit helper unavailable on this session; refused payment safely"),
                        );
                    }
                }
            }
            MachineCommand::ServiceRoundDone { tier, final_round } => {
                // The original game: after the act both loop `proposition_loop` (menu, reply, or the outro).
                if !self.anim.hold_end_pose(rt, player_ped, npc_ped, tier) {
                    self.anim.stop_sequence(rt, player_ped, npc_ped);
                }
                self.recovery.grant_completion_buff(rt, player_ped, tier);
                let (moment, cue) = if phase_now == EncounterPhase::PostServiceChat {
                    (Some(DialogueMoment::PostChatAnecdote), VoiceCue::InCarAgree)
                } else if final_round {
                    let enough = self.interaction.machine.services_completed_count >= cfg.max_services_per_session;
                    if let Some(her) = self.engaged_npc.as_mut().filter(|_| enough) {
                        her.had_enough_of = Some(is_lucia);
                    }
                    let bye = if enough {
                        DialogueMoment::HadEnough
                    } else if self.dialogues.finished_vocal_played() {
                        DialogueMoment::ServedGoodbye
                    } else {
                        DialogueMoment::PostServiceGoodbye
                    };
                    (Some(bye), VoiceCue::Goodbye)
                } else {
                    (None, VoiceCue::InCarAgree)
                };
                if let Some(moment) = moment {
                    let her = Turn::Npc(npc_ped, moment, cue);
                    if final_round {
                        self.dialogues.say_after_exit(rt, &[her, Turn::Player(PlayerLine::Goodbye)], &cfg);
                    } else {
                        self.dialogues.say_after_exit(rt, &[her], &cfg);
                    }
                }
            }
            MachineCommand::PostChatReply(tone) => {
                self.dialogues.say(rt, &chat_reply_turns(npc_ped, tone), &cfg, true);
            }
            MachineCommand::Farewell => {
                // After sarcasm her reply already closed the exchange: no friendly goodbye on top.
                if self.interaction.machine.post_chat_reply != Some(ChatTone::Sarcasm) {
                    let her = Turn::Npc(npc_ped, DialogueMoment::PostChatFarewell, VoiceCue::Goodbye);
                    self.dialogues.say(rt, &[her, Turn::Player(PlayerLine::Goodbye)], &cfg, true);
                }
            }
            MachineCommand::GiveUp(reason) => {
                if cfg.debug_log {
                    log_line(format_args!("encounter GiveUp({reason:?}) from {prev_phase:?}"));
                }
                self.roll_window_up_if_needed(rt);
                // In the scene she first sits back (`prop_to_sit`) in `ExitingPostService`.
                if !self.anim.scene_active() {
                    self.anim.stop_sequence(rt, player_ped, npc_ped);
                }
                let (moment, cue) = give_up_moment(reason);
                self.dialogues.trigger(
                    rt, npc_ped, moment, cue, zone.tier, lang, &cfg, true,
                );
            }
            MachineCommand::Warn(kind) => {
                if cfg.debug_log {
                    log_line(format_args!("encounter Warn({kind:?}) (speed={:.1})", snap.veh_speed_mps));
                }
                let (moment, cue) = warn_moment(kind);
                let her = Turn::Npc(npc_ped, moment, cue);
                if kind == WarnKind::RecklessDriving {
                    self.dialogues.say(rt, &[her, Turn::Player(PlayerLine::CalmDown)], &cfg, true);
                } else if kind == WarnKind::ShockingScene {
                    if !self.dialogues.is_quiet() {
                        // Do not burn the one-shot remark when someone else holds the floor.
                        self.interaction.machine.has_warned_shocking_scene = false;
                    } else {
                        self.dialogues.say(rt, &[her], &cfg, false);
                    }
                } else {
                    self.dialogues.say(rt, &[her], &cfg, true);
                }
            }
            MachineCommand::CancelCalmly => {
                if cfg.debug_log {
                    log_line(format_args!("encounter CancelCalmly from {prev_phase:?}"));
                }
                self.roll_window_up_if_needed(rt);
                // The exit task is sent by `LeaveVehicle` on a later frame (never with a re-seat).
                // In the scene she first sits back (`prop_to_sit`) in `ExitingPostService`.
                if !self.anim.scene_active() {
                    self.anim.stop_sequence(rt, player_ped, npc_ped);
                }
                let machine = &self.interaction.machine;
                let (moment, cue) = calm_leave_moment(machine.services_completed_count, machine.parting);
                let her = Turn::Npc(npc_ped, moment, cue);
                if triggers.cancel_pressed {
                    self.dialogues.say(rt, &[Turn::Player(PlayerLine::Refuse), her], &cfg, true);
                } else {
                    self.dialogues.say(rt, &[her], &cfg, true);
                }
            }
            MachineCommand::LeaveVehicle { flee } => {
                if rt.does_entity_exist(npc_ped)
                    && !rt.is_entity_dead(npc_ped)
                    && rt.is_ped_in_any_vehicle(npc_ped)
                {
                    rt.task_leave_any_vehicle(npc_ped, leave_flags(rt, npc_ped, self.interaction.player_veh, flee));
                }
            }
            MachineCommand::StartFlee { run } => {
                if rt.does_entity_exist(npc_ped) && !rt.is_entity_dead(npc_ped) {
                    // She reacts like any pedestrian once clear of the car (`Ambush::runs_from`): sooner, she takes it.
                    rt.set_blocking_non_temp_events(npc_ped, true);
                    rt.clear_ped_tasks(npc_ped);
                    rt.task_flee_ped(npc_ped, player_ped, run);
                }
            }
            MachineCommand::AbortAndFlee(reason) => {
                if cfg.debug_log {
                    log_line(format_args!(
                        "encounter AbortAndFlee({reason:?}) from {prev_phase:?} (speed={:.2}, wanted={}, gunfire={}, same_veh={}, alive={})",
                        snap.veh_speed_mps,
                        snap.wanted_level,
                        snap.gunfire_or_explosion,
                        snap.player_in_same_veh,
                        snap.npc_alive
                    ));
                }
                self.roll_window_up_if_needed(rt);
                if self.mistreats(rt, reason, prev_phase, &snap, npc_ped, player_ped) {
                    self.wrong(npc_ped, &zone.name);
                    // Once per encounter: a blow as she leaves does not count again.
                    self.hurt_before = true;
                }
                // Exit (and flee once out) are issued on later frames by the machine. From the menu
                // scene she first sits back quickly (the machine waits), unless the seat is contested.
                let no_act = self.interaction.machine.services_completed_count == 0;
                if !snap.npc_alive
                    || reason == AbortReason::Intruder
                    || self.anim.scene_stage() == SceneStage::Outro
                    || !self.anim.begin_outro(rt, player_ped, npc_ped, no_act, true)
                {
                    self.anim.stop_sequence(rt, player_ped, npc_ped);
                }
                let (moment, cue) = abort_moment(reason);
                // The car moved while she crossed in front of the hood: she jumps aside.
                let moment = if reason == AbortReason::AbruptDrive && snap.npc_crossing_vehicle_path {
                    DialogueMoment::EmergencyDodge
                } else if reason == AbortReason::Assaulted {
                    blow_moment(self.interaction.damage.loss)
                } else {
                    moment
                };
                let her = Turn::Npc(npc_ped, moment, cue);
                if self.ambush.is_accomplice() {
                    if reason == AbortReason::Assaulted {
                        self.dialogues.say(rt, &[her], &cfg, true);
                    } else if reason != AbortReason::Intruder
                        && let Some(line) = abort_player_line(reason)
                    {
                        self.dialogues.say(rt, &[Turn::Player(line)], &cfg, true);
                    }
                } else {
                    match abort_player_line(reason) {
                        Some(line) => self.dialogues.say(rt, &[her, Turn::Player(line)], &cfg, true),
                        None => self.dialogues.say(rt, &[her], &cfg, true),
                    }
                }
            }
            MachineCommand::RaiseWantedByPolice => {
                log_line(format_args!(
                    "police called (patrol tension={:.2}, witness alert={:.2})",
                    self.interaction.machine.police_tension, self.interaction.machine.witness_alert
                ));
                self.roll_window_up_if_needed(rt);
                let no_act = self.interaction.machine.services_completed_count == 0;
                if !snap.npc_alive
                    || self.anim.scene_stage() == SceneStage::Outro
                    || !self.anim.begin_outro(rt, player_ped, npc_ped, no_act, true)
                {
                    self.anim.stop_sequence(rt, player_ped, npc_ped);
                }
                rt.raise_player_wanted_level(player_ped, 1);
                if !self.ambush.is_accomplice() {
                    let her = Turn::Npc(npc_ped, DialogueMoment::EmergencyPoliceReport, VoiceCue::PanicFlee);
                    self.dialogues.say(rt, &[her, Turn::Player(PlayerLine::Danger)], &cfg, true);
                }
            }
            MachineCommand::FinishCleanly => {
                // A dead NPC must not keep talking (her goodbye / panic line is cut).
                if !snap.npc_alive {
                    self.dialogues.stop_external_voice();
                }
                let calm_exit = prev_phase == EncounterPhase::ExitingPostService;
                if snap.npc_alive
                    && matches!(prev_phase, EncounterPhase::ExitingPostService | EncounterPhase::FleeingAbort)
                    && rt.is_ped_in_any_vehicle(npc_ped)
                    && !(calm_exit && snap.veh_speed_mps > 3.5)
                {
                    eject_if_door_blocked(rt, npc_ped, self.interaction.player_veh, player_ped, !calm_exit);
                }
                self.teardown_engaged(rt, player_ped, false, calm_exit);
                return;
            }
        }
        self.sync_vehicle_overrides(rt, &cfg);
        self.sync_window_shot(rt, player_ped, snap.veh_speed_mps, cfg.window_shot, dt);

        // To the chosen front window, wherever the car is now — never slide her position manually with `set_entity_coords_no_offset`.
        if self.interaction.machine.phase == EncounterPhase::ApproachingVehicle
            && self.interaction.player_veh.is_valid()
            && rt.does_entity_exist(self.interaction.player_veh)
            && npc_ped.is_valid()
        {
            let veh = self.interaction.player_veh;
            let door_off = compute_window_door_offset(rt, veh, self.interaction.active_window_side);
            walk_her(rt, npc_ped, &mut self.approach, rt.get_offset_from_entity_in_world_coords(veh, door_off), Some((veh, door_off)), dt);
        }

        // Advance Left-window walk-around detour before issuing `TASK_ENTER_VEHICLE(..., seat=0)`.
        if self.boarding_detour_active
            && self.interaction.machine.phase == EncounterPhase::BoardingVehicle
            && self.interaction.player_veh.is_valid()
            && rt.does_entity_exist(self.interaction.player_veh)
            && npc_ped.is_valid()
        {
            let veh = self.interaction.player_veh;
            self.boarding_detour_elapsed += dt;
            let right_off = compute_window_door_offset(rt, veh, crate::npc_spawn::WindowSide::Right);
            let right_w = rt.get_offset_from_entity_in_world_coords(veh, right_off);
            let left_w = rt.get_offset_from_entity_in_world_coords(veh, compute_window_door_offset(rt, veh, crate::npc_spawn::WindowSide::Left));
            let npc_cur = rt.get_entity_coords(npc_ped);

            // From the driver's side `TASK_ENTER_VEHICLE` would pull the player out of the seat.
            let on_right_side = npc_cur.dist_2d(right_w) < npc_cur.dist_2d(left_w);
            if npc_cur.dist_2d(right_w) <= 1.35 || (on_right_side && self.boarding_detour_elapsed >= BOARDING_DETOUR_TIMEOUT_SECS)
            {
                self.boarding_detour_active = false;
                rt.clear_ped_tasks(npc_ped);
                rt.task_enter_vehicle(npc_ped, veh, 9000, 0, 1.0);
                if cfg.debug_log {
                    log_line(format_args!(
                        "NPC finished Left->Right detour (elapsed={:.1}s, dist_r={:.2}m) -> boarding seat 0",
                        self.boarding_detour_elapsed,
                        npc_cur.dist_2d(right_w)
                    ));
                }
            } else {
                walk_her(rt, npc_ped, &mut self.approach, right_w, Some((veh, right_off)), dt);
            }
        } else if self.interaction.machine.phase != EncounterPhase::BoardingVehicle {
            self.boarding_detour_active = false;
        }

        // Keep head IK directed at the player while leaning at the car window or seated.
        if matches!(
            self.interaction.machine.phase,
            EncounterPhase::LeaningOnCar | EncounterPhase::ServiceSelection
        ) && npc_ped.is_valid()
            // In the original scene her gaze comes from `proposition_loop` (no head IK in `pb_prostitute`).
            && !self.anim.scene_active()
        {
            if self.interaction.machine.phase == EncounterPhase::LeaningOnCar
                && let Some((target, asked)) = self.lean_turn_target
                && rt.get_entity_speed(npc_ped) <= TURN_MAX_SPEED_MPS
            {
                if !asked {
                    // Once she has stopped: the game ignores it while she moves.
                    turn_on_her_feet(rt, npc_ped, target);
                    self.lean_turn_target = Some((target, true));
                }
                if turn_left(rt, npc_ped, target, snap.dt) <= TURNED_RAD {
                    self.lean_turn_target = None;
                }
            }
            let head_bone = self.player_head_bone_idx(rt, player_ped, model_key);
            rt.set_head_ik_target_entity(npc_ped, player_ped, head_bone);
        } else if self.interaction.machine.phase == EncounterPhase::WaitingForHail
            && npc_ped.is_valid()
            && snap.npc_alive
            && !self.duo_chat_pair.is_some_and(|(a, b, _)| a == npc_ped || b == npc_ped)
            && looks_at_player(
                snap.eligibility.in_vehicle,
                snap.dist_player_npc,
                candidate_street_idx.and_then(|i| self.street_npcs.get(i)).map_or(0.0, |n| n.stare_secs),
            )
        {
            // Track the approaching driver or passer-by before she moves.
            rt.set_ped_can_head_ik(npc_ped, true);
            let head_bone = self.player_head_bone_idx(rt, player_ped, model_key);
            rt.set_head_ik_target_entity(npc_ped, player_ped, head_bone);
        }

        // Per-frame updates during active InService (animations + recovery + alternating moans)
        if self.interaction.machine.phase == EncounterPhase::InService {
            let tier = self
                .interaction
                .machine
                .active_service
                .unwrap_or(ServiceTier::Standard);
            let t_now = self.interaction.machine.service_elapsed;
            let eff_dur = self.anim.effective_service_duration(tier);
            if self.anim.moves_the_driver() && is_first_person_dist(gameplay_cam_to_head(rt, player_ped)) {
                self.anim.stop_the_driver(rt, player_ped);
            }
            self.anim.update_sequence(
                rt,
                player_ped,
                npc_ped,
                tier,
                t_now,
                eff_dur,
                dt,
            );
            // Cabin rhythm (B4): alternating side impulses, only parked and during the Loop.
            let veh = self.interaction.player_veh;
            let pulse = suspension_pulse(self.suspension_t_prev, t_now, suspension_frequency(tier));
            if cfg.pad_rumble {
                self.rumble.follow(rt, tier, self.anim.current_phase(), pulse == Some(1.0), dt);
            }
            if cfg.suspension_enabled
                && cfg.suspension_strength > 0.0
                && self.anim.current_phase() == AnimPhase::Loop
                && veh.is_valid()
                && rt.does_entity_exist(veh)
                && rt.get_entity_speed(veh) < SUSPENSION_MAX_SPEED_MPS
                && let Some(sign) = pulse
            {
                let amp = suspension_amplitude(tier) * cfg.suspension_strength;
                self.suspension_side = -self.suspension_side;
                rt.apply_relative_impulse(
                    veh,
                    Vec3::new(0.0, 0.0, -sign * amp),
                    Vec3::new(self.suspension_side * SUSPENSION_SIDE_OFFSET_M, 0.0, 0.0),
                );
            }
            self.suspension_t_prev = t_now;
            self.recovery
                .tick_service_recovery_for_duration(rt, player_ped, tier, eff_dur, dt);
            if t_now > 0.8 {
                self.dialogues.maybe_in_service_vocal(
                    rt,
                    player_ped,
                    npc_ped,
                    tier,
                    self.anim.current_phase(),
                    &cfg,
                );
            }
        } else {
            self.rumble.stop(rt);
        }

        // Original scene around the acts (`pb_prostitute`): `into_proposition` then `proposition_loop`
        // from the menu on, `proposition_loop` between acts and during the reply, `prop_to_sit`
        // before she gets out or when the car drives off. Any other phase (abort) ends it at once.
        let phase_scene = self.interaction.machine.phase;
        let seated = npc_ped.is_valid()
            && !self.anim.is_scene_attached()
            && self.interaction.player_veh.is_valid()
            && rt.is_ped_sitting_in_vehicle(npc_ped, self.interaction.player_veh);
        self.npc_seated_secs = if seated { self.npc_seated_secs + dt } else { 0.0 };
        match phase_scene {
            EncounterPhase::ServiceSelection
                if !self.scene_requested
                    && self.npc_seated_secs >= SCENE_SETTLE_SECS
                    && !self.anim.scene_active()
                    && !self.anim.is_scene_attached()
                    && npc_ped.is_valid()
                    && self.interaction.player_veh.is_valid()
                    && rt.is_ped_in_vehicle(npc_ped, self.interaction.player_veh) =>
            {
                self.scene_requested = true;
                let fps_view = game_view_is_first_person(rt, player_ped);
                self.anim.begin_scene(
                    rt,
                    player_ped,
                    npc_ped,
                    self.interaction.player_veh,
                    self.interaction.machine.selected_tier,
                    &cfg,
                    !is_lucia,
                    fps_view,
                );
            }
            EncounterPhase::ServiceSelection | EncounterPhase::InService | EncounterPhase::PostServiceChat => {}
            _ => self.scene_requested = false,
        }
        if self.anim.scene_active() {
            match phase_scene {
                EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat => {
                    if self.anim.tick_scene(rt, player_ped, npc_ped, dt) {
                        self.anim.stop_sequence(rt, player_ped, npc_ped);
                    }
                }
                // Car driven off from the menu: she sits back the same way instead of snapping to the seat.
                EncounterPhase::ExitingPostService | EncounterPhase::SeekingSeclusion => {
                    let no_act = self.interaction.machine.services_completed_count == 0;
                    if (self.anim.scene_stage() != SceneStage::Outro
                        && !self.anim.begin_outro(rt, player_ped, npc_ped, no_act, false))
                        || self.anim.tick_scene(rt, player_ped, npc_ped, dt)
                    {
                        self.anim.stop_sequence(rt, player_ped, npc_ped);
                    }
                }
                EncounterPhase::FleeingAbort if self.anim.scene_stage() == SceneStage::Outro => {
                    if self.anim.tick_scene(rt, player_ped, npc_ped, dt) {
                        self.anim.stop_sequence(rt, player_ped, npc_ped);
                    }
                }
                EncounterPhase::InService => {}
                _ => self.anim.stop_sequence(rt, player_ped, npc_ped),
            }
        }

        // Sync native bottom-right UI prompts BEFORE applying `DISABLE_CONTROL_ACTION` so we can
        // guarantee no active prompt's control action is ever blocked.
        // Attacked with a menu up: his car obeys him again.
        let under_attack = snap.attacked
            && matches!(
                self.interaction.machine.phase,
                EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat | EncounterPhase::SeekingSeclusion
            );
        self.interaction.quit_shown = !under_attack && self.interaction.machine.offers_to_quit(snap.veh_speed_mps);
        let prompt_group = if self.interaction.machine.post_chat_reply.is_some() && phase_now == EncounterPhase::PostServiceChat {
            // Answered: the two lines have nothing left to offer.
            PromptGroup::Hidden
        } else if under_attack {
            PromptGroup::Hidden
        } else if self.interaction.quit_shown {
            PromptGroup::QuitOnly
        } else {
            PromptGroup::for_phase(self.interaction.machine.phase, may_hail(&snap, &zone, &cfg))
        };
        self.prompts.sync_phase(
            rt,
            prompt_group,
            PromptActions::from_config(&cfg),
            lang,
            self.interaction.quotes,
            // Nothing is paid while a patrol is around.
            if snap.police_nearby && cfg.police_mode != config::PoliceMode::Off { 0 } else { self.interaction.affordable_mask() },
        );
        for &h in prompt_group.blocked_controls() {
            if !self.prompts.active_actions().contains(&h) {
                rt.disable_control_action(h);
            }
        }
        // Keep our interactive menu buttons enabled and exclusive over competing world prompts (e.g. gas stations).
        if matches!(
            prompt_group,
            PromptGroup::LeaningAtWindow | PromptGroup::ServiceMenu | PromptGroup::PostServiceChat
        ) {
            for &h in self.prompts.enabled_actions() {
                rt.enable_control_action(h);
                rt.set_input_exclusive(h);
            }
        }

        // Menus and service: block configured game controls, never conflicting with active prompts.
        if !under_attack
            && (self.interaction.quit_shown
                || matches!(
                    phase_now,
                    EncounterPhase::LeaningOnCar
                        | EncounterPhase::ServiceSelection
                        | EncounterPhase::InService
                        | EncounterPhase::PostServiceChat
                ))
        {
            let active_actions = self.prompts.active_actions();
            for h in cfg.effective_disabled_controls(active_actions) {
                rt.disable_control_action(h);
            }
            if !active_actions.contains(&cfg.pad_horn_hash) {
                rt.disable_control_action(cfg.pad_horn_hash);
            }
        }
    }

    /// Cached `SKEL_Head` bone index for `player_ped` (constant for a given ped + model).
    fn player_head_bone_idx(&mut self, rt: &NativeRuntime, player_ped: Entity, model_key: u64) -> i32 {
        if let Some((p, k, idx)) = self.cached_player_head_bone
            && p == player_ped
            && k == model_key
        {
            return idx;
        }
        let idx = resolve_player_head_bone_idx(rt, player_ped);
        self.cached_player_head_bone = Some((player_ped, model_key, idx));
        idx
    }

    /// Where the voices are heard from this frame: the camera on screen, and who sits in a closed car.
    fn listener_with(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        player_pos: Vec3,
        pveh: Entity,
        pveh_model_key: u64,
        cfg: &config::Config,
    ) -> Listener {
        let cam = rt.get_gameplay_cam_coord();
        let (pos, (right, forward)) = if let Some(view) = self.window_shot.view() {
            view
        } else {
            let pos = cam.unwrap_or(player_pos);
            let known = self.window_shot.rot_units(cfg);
            let axes = gameplay_camera_axes(rt, known, &mut self.cam_rot_degrees).unwrap_or_else(|| {
                let right = cam_right_vector(pos, player_pos, rt.get_entity_heading(player_ped));
                (right, Vec3::new(-right.y, right.x, 0.0))
            });
            (pos, axes)
        };
        // Her scene attaches her to the car and drops her seat flag.
        let scene = self.anim.is_scene_attached();
        let (veh, veh_model_key) = if self.interaction.machine.phase.is_in_car() {
            let v = self.interaction.player_veh;
            let k = if v == pveh { pveh_model_key } else if v.is_valid() { rt.get_entity_model_key(v) } else { 0 };
            (v, k)
        } else {
            (pveh, pveh_model_key)
        };
        let cam_dist = pos.dist(player_pos);
        let in_car = cfg.muffle_when_exterior
            && cam_dist > EXTERIOR_CAM_DIST_M
            && veh.is_valid()
            && (scene || rt.is_ped_in_vehicle(player_ped, veh))
            && classify_vehicle_model(veh_model_key) != VehicleTier::Rejected;
        let window_open = !in_car
            || self.rolled_down_window.is_some()
            || (0..=1).any(|w| rt.is_vehicle_window_intact(veh, w) == Some(false));
        let muffled =
            is_cabin_muffled(cfg.muffle_when_exterior, in_car, cam_dist, window_open);
        let her = if muffled {
            self.engaged_npc.as_ref().map(|n| n.ped).filter(|&ped| scene || rt.is_ped_in_vehicle(ped, veh))
        } else {
            None
        };
        Listener {
            pos,
            right,
            forward,
            volume: cfg.voice_volume,
            behind_glass: if muffled { [player_ped, her.unwrap_or(Entity::NONE)] } else { [Entity::NONE; 2] },
        }
    }

    /// `calm_exit`: she left after a normal end (`ExitingPostService`), not an abort / teardown.
    fn teardown_engaged(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        delete_if_far: bool,
        calm_exit: bool,
    ) {
        self.roll_window_up_if_needed(rt);
        self.release_vehicle_overrides(rt);
        self.relock_doors(rt, None);
        self.lean_turn_target = None;
        self.rumble.stop(rt);
        self.rumble.new_client();
        self.window_shot.stop(rt, false);
        if let Some(old) = self.awareness_ped_addr.take() {
            let _ = rt.set_ped_awareness(old, false);
        }
        self.ambush_rolled = false;
        if let Some(eng) = self.engaged_npc.as_ref().filter(|_| self.ambush.is_accomplice()) {
            self.settled_with(eng.ped);
        }
        self.ambush.no_accomplice();
        self.duo_chat_pair = None;
        let spent = self.interaction.machine.total_cash_spent_session;
        let ppos = if player_ped.is_valid() && rt.does_entity_exist(player_ped) {
            rt.get_entity_coords(player_ped)
        } else {
            Vec3::new(0.0, 0.0, 0.0)
        };
        if let Some(mut active) = self.engaged_npc.take() {
            let active_ped = active.ped;
            active.damage = self.interaction.damage.all_told(rt, active_ped);
            self.anim.stop_sequence(rt, player_ped, active_ped);
            let there = rt.does_entity_exist(active_ped);
            let alive = there && !rt.is_entity_dead(active_ped);
            let mut stole = false;
            let parting = self.interaction.machine.parting;
            // She carries the session's cash, dead or alive.
            // Taken from her body by `tick_loot_pickup`.
            if there && spent > 0 {
                let cfg = self.hot_cfg.get();
                let (min, max) = (cfg.loot_base_cash_min, cfg.loot_base_cash_max);
                let theft = ambush_chance(cfg.pickpocket_chance, active.zone.tier);
                let mut base = loot_base_from_roll(self.next_rand(), min, max);
                if alive && calm_exit {
                    if parting != Parting::WalkedOff && !self.client_rank(&active.zone.name).is_regular() && self.next_rand_unit() < theft {
                        let cash = query_wallet_cash(rt, player_ped).unwrap_or(0);
                        let amount = pickpocket_amount(self.next_rand(), cash);
                        if amount > 0
                            && let PaymentOutcome::Paid { .. } = charge_wallet_cash(rt, player_ped, amount)
                        {
                            base += amount;
                            stole = true;
                            log_line(format_args!("she stole ${amount} on her way out"));
                        }
                    }
                    if parting == Parting::Friendly {
                        self.remember(&active.zone.name, ClientEvent::CalmGoodbye);
                    }
                }
                self.loot.register(active_ped, &active.zone.name, spent, base, stole);
            }
            if stole {
                let theft = Theft::new(rt, active_ped);
                if theft.pocketing().is_some() {
                    self.notes.begin_prop(rt, NOTES_MODEL, rt.get_entity_coords(active_ped));
                }
                self.theft = Some(theft);
            }
            if alive {
                if rt.is_ped_in_any_vehicle(active_ped) {
                    // Never leave an NPC stranded inside the player's car on character switch / disable.
                    rt.task_leave_any_vehicle(active_ped, 0);
                    let_go(rt, &mut self.released, &active, delete_if_far, ppos);
                } else if calm_exit {
                    if stole && self.theft.as_ref().is_some_and(|t| t.pocketing().is_some()) {
                        // Out of his reach as on her way home, but watched, until `tick_theft` lets her leave.
                        rt.set_blocking_non_temp_events(active_ped, false);
                        active.returning_home = true;
                        self.street_npcs.push(active);
                    } else {
                        self.leave_him(rt, active, delete_if_far, ppos);
                    }
                } else {
                    let_go(rt, &mut self.released, &active, delete_if_far, ppos);
                    self.ambush.runs_from(rt, active_ped, self.interaction.player_veh);
                }
            } else {
                let_go(rt, &mut self.released, &active, delete_if_far, ppos);
            }
        }
        self.boarding_detour_active = false;
        self.prompts.clear(rt);
        self.interaction.cleanup();
        self.dialogues.reset_session();
        self.suspension_t_prev = 0.0;
        self.spawner.set_cooldown(self.hot_cfg.get().spawn_interval_secs);
    }

    /// Out of his car after a normal end: back to her spot when it is near, else she walks off.
    fn leave_him(&mut self, rt: &NativeRuntime, mut npc: ActiveStreetNpc, delete_if_far: bool, player_pos: Vec3) {
        let pos = rt.get_entity_coords(npc.ped);
        let home_ok = npc.home_pos.is_finite_valid()
            && pos.is_finite_valid()
            && pos.dist_2d(npc.home_pos) <= POST_SERVICE_RETURN_HOME_MAX_DIST_M;
        if home_ok && !delete_if_far {
            // Hybrid FinishCleanly: walk back to `home_pos` when parked within ~35 m.
            rt.set_blocking_non_temp_events(npc.ped, false);
            send_home(rt, &mut npc, f32::INFINITY);
            npc.post_return_cooldown = POST_RETURN_COOLDOWN_SECS;
            if self.hot_cfg.get().debug_log {
                log_line(format_args!(
                    "FinishCleanly hybrid: returning home (dist={:.1} m <= {POST_SERVICE_RETURN_HOME_MAX_DIST_M:.0} m, cooldown={POST_RETURN_COOLDOWN_SECS:.0} s)",
                    pos.dist_2d(npc.home_pos)
                ));
            }
            self.street_npcs.push(npc);
        } else {
            rt.task_wander_standard(npc.ped);
            let_go(rt, &mut self.released, &npc, delete_if_far, player_pos);
        }
    }

    /// The banknotes go to her hand once made; too late, they are removed.
    fn tick_notes(&mut self, rt: &NativeRuntime) {
        self.notes.sweep_abandoned(rt);
        if let Some(Ok(notes)) = self.notes.poll_plain(rt) {
            match self.theft.as_mut().filter(|t| t.pocketing().is_some()) {
                Some(theft) => theft.hold(rt, notes),
                None => rt.delete_prop(notes),
            }
        }
    }

    /// She pockets his money and leaves, then he notices, once. Neither when she is dead, gone or in danger.
    fn tick_theft(&mut self, rt: &NativeRuntime, player_pos: Vec3, dt: f32, cfg: &config::Config) {
        self.tick_notes(rt);
        let Some(mut theft) = self.theft.take() else { return };
        let ped = theft.ped;
        theft.secs += dt;
        let spoiled = !rt.does_entity_exist(ped) || rt.is_entity_dead(ped) || self.dialogues.in_danger(ped);
        if theft.pocketing().is_some() {
            let at = self.street_npcs.iter().position(|n| n.ped == ped);
            if !spoiled && at.is_some() && theft.tick_pocket(rt, dt) {
                self.theft = Some(theft);
                return;
            }
            if let Some(i) = at {
                let npc = self.street_npcs.remove(i);
                if spoiled {
                    // The game already makes her react: no task of ours on top of it.
                    let_go(rt, &mut self.released, &npc, false, player_pos);
                } else {
                    self.leave_him(rt, npc, false, player_pos);
                }
            }
            theft.end_pocket(rt);
        }
        if spoiled || self.engaged_npc.is_some() || theft.secs > THEFT_FORGOTTEN_SECS {
            return;
        }
        if theft.secs >= THEFT_NOTICED_SECS && self.dialogues.is_quiet() {
            self.dialogues.say(rt, &[Turn::Player(PlayerLine::Danger)], cfg, false);
            return;
        }
        self.theft = Some(theft);
    }

    /// Nothing of the mod stays in the world. Called every frame while it waits: torn down once, then
    /// only the peds still in creation are followed.
    fn suspend(&mut self, rt: &NativeRuntime, player_ped: Entity) {
        self.spawner.cancel_pending(rt);
        if std::mem::replace(&mut self.suspended, true) {
            self.ambush.stop(rt, Vec3::default());
        } else {
            self.teardown_all(rt, player_ped, false);
        }
        self.tick_notes(rt);
        self.spawner.give_back(rt, &[]);
        // She still empties her hands, and the game gets its face clip back once her face has left it.
        held::tick(rt, &mut self.held, rt.frame_time());
        self.dialogues.lips.tick(rt, false, None, rt.frame_time());
    }

    fn teardown_all(&mut self, rt: &NativeRuntime, player_ped: Entity, delete_if_far: bool) {
        // Not in `teardown_engaged`: `FinishCleanly` fires as soon as she exits the car and
        // must not cut her goodbye / panic line.
        self.dialogues.stop_external_voice();
        self.teardown_engaged(rt, player_ped, delete_if_far, false);
        let ppos = if player_ped.is_valid() && rt.does_entity_exist(player_ped) {
            rt.get_entity_coords(player_ped)
        } else {
            Vec3::new(0.0, 0.0, 0.0)
        };
        self.ambush.stop(rt, ppos);
        self.relock_doors(rt, None);
        if let Some(mut theft) = self.theft.take() {
            theft.end_pocket(rt);
        }
        for npc in self.street_npcs.drain(..) {
            let_go(rt, &mut self.released, &npc, delete_if_far, ppos);
        }
    }
}

/// Enough for the women around him.
const MAX_SETTLED: usize = 16;

/// He insulted or shoved her: she does not come to him for a while.
fn offends(said: DialogueMoment) -> bool {
    matches!(said, DialogueMoment::Taunted(_) | DialogueMoment::BumpedOnFoot(_))
}

/// Her word when the encounter ends calmly before its time, `done` services after it started.
fn calm_leave_moment(done: u8, parting: Parting) -> (DialogueMoment, VoiceCue) {
    if parting == Parting::WalkedOff {
        (DialogueMoment::PlayerWalkedOff, VoiceCue::DeclineWalkAway)
    } else if done > 0 {
        (DialogueMoment::ServedGoodbye, VoiceCue::Goodbye)
    } else {
        (DialogueMoment::PlayerDeclined, VoiceCue::DeclineWalkAway)
    }
}

/// The player drives off (m/s) with an accomplice on board: she gets out as soon as she can.
const ACCOMPLICE_LEAVES_MPS: f32 = 3.0;
/// Police tension (`0..=1`, wanted level at `1`) at which she threatens to call the cops.
const POLICE_TENSION_WARN_LEVEL: f32 = 0.5;

/// What to send to the game's awareness manager as `police_tension` rises and falls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AwarenessAction {
    None,
    Register(usize),
    Switch { old: usize, new: usize },
    Clear(usize),
}

fn awareness_action(tracked: Option<usize>, wanted: Option<usize>, tension: f32, stars: i32) -> AwarenessAction {
    if stars > 0 || tension <= 0.0 {
        return tracked.map_or(AwarenessAction::None, AwarenessAction::Clear);
    }
    match (tracked, wanted) {
        (None, Some(addr)) => AwarenessAction::Register(addr),
        (Some(old), Some(new)) if old != new => AwarenessAction::Switch { old, new },
        _ => AwarenessAction::None,
    }
}

/// Back to the game, except her voice: the one the game gives her stays off until she is gone.
fn let_go(rt: &NativeRuntime, released: &mut Vec<Released>, npc: &ActiveStreetNpc, delete_if_far: bool, player_pos: Vec3) {
    release_npc(rt, npc.ped, delete_if_far, player_pos);
    // One too far to be heard would push a near one out of the list.
    if rt.does_entity_exist(npc.ped)
        && (rt.is_entity_dead(npc.ped) || rt.get_entity_coords(npc.ped).dist(player_pos) <= crate::street_watch::RELEASED_RADIUS_M)
    {
        follow_released(released, Released { ped: npc.ped, zone: npc.zone.clone(), damage: npc.damage, alarm: npc.alarm });
    }
}

/// Standing, her right hand goes from before her chest to her pocket. Read in the game's `anim.rpf`, like the
/// name of the clip and its 2.8 s.
const POCKET_DICT: &str = "gameplay@interaction_ped@handover@robbery@catch@unarmed@rh@pocket";
const POCKET_CLIP: &str = "front_0";
/// Phase from which it is played: before it (0.4 s) she catches something in the air.
const POCKET_FROM: f32 = 0.15;
/// From there, her hand is back at her side.
const POCKET_SECS: f32 = 1.6;
/// For the clip to load and for her to stand still; past this she leaves without the gesture.
const POCKET_WAIT_SECS: f32 = 1.5;
/// `prop_am_cs_cash_folded_01a`, in her right hand until it reaches the pocket, `NOTES_SECS` after the clip started.
const NOTES_MODEL: u64 = 0xDBFB_63BD_2BFF_9B7C;
const NOTES_SECS: f32 = 0.8;
/// From `SKEL_R_Hand` (metres, radians): between her thumb and forefinger. Not from `PH_R_Hand`: attached there, they were once seen floating by her wrist.
const NOTES_AT: (Vec3, Vec3) = (Vec3::new(0.117, 0.0353, -0.067), Vec3::new(-0.955, 0.583, -1.347));
/// He notices this long after the theft, or as soon as nobody speaks, but not after `THEFT_FORGOTTEN_SECS`.
const THEFT_NOTICED_SECS: f32 = 5.0;
const THEFT_FORGOTTEN_SECS: f32 = 12.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pocket {
    Waiting,
    /// Seconds since the clip started.
    Playing(f32),
    Done,
}

struct Theft {
    ped: Entity,
    secs: f32,
    pocket: Pocket,
    notes: Entity,
}

impl Theft {
    fn new(rt: &NativeRuntime, ped: Entity) -> Self {
        let dict = u64::from(joaat(POCKET_DICT));
        let known = [native_id::PLAY_ENTITY_SCRIPTED_ANIM, native_id::REQUEST_ANIM_DICT, native_id::HAS_ANIM_DICT_LOADED]
            .iter()
            .all(|&id| rt.has_native(id))
            && !rt.is_ped_in_any_vehicle(ped)
            && rt.call_bool(native_id::DOES_ANIM_DICT_EXIST, &[dict]);
        if known {
            rt.call_void(native_id::REQUEST_ANIM_DICT, &[dict]);
        }
        Self { ped, secs: 0.0, pocket: if known { Pocket::Waiting } else { Pocket::Done }, notes: Entity::NONE }
    }

    /// She stays for the gesture.
    fn pocketing(&self) -> Option<Entity> {
        (self.pocket != Pocket::Done).then_some(self.ped)
    }

    fn hold(&mut self, rt: &NativeRuntime, notes: Entity) {
        let late = match self.pocket {
            Pocket::Waiting => false,
            Pocket::Playing(t) => t >= NOTES_SECS,
            Pocket::Done => true,
        };
        let hand = if late { -1 } else { rt.get_entity_bone_index_by_name(self.ped, "SKEL_R_Hand") };
        if hand < 0 {
            rt.delete_prop(notes);
            return;
        }
        self.put_notes_away(rt);
        rt.attach_entity_to_entity(notes, self.ped, hand, NOTES_AT.0, NOTES_AT.1, false, false, true, 2);
        self.notes = notes;
    }

    fn put_notes_away(&mut self, rt: &NativeRuntime) {
        let notes = std::mem::replace(&mut self.notes, Entity::NONE);
        if notes.is_valid() {
            rt.delete_prop(notes);
        }
    }

    /// `false` once it is over.
    fn tick_pocket(&mut self, rt: &NativeRuntime, dt: f32) -> bool {
        let (dict, clip) = (joaat(POCKET_DICT), joaat(POCKET_CLIP));
        match &mut self.pocket {
            Pocket::Waiting => {
                let loaded = rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[u64::from(dict)]);
                if loaded && rt.get_entity_speed(self.ped) <= TURN_MAX_SPEED_MPS {
                    let mut desc = ScriptedAnimDesc::seated_with_flags(dict, clip, 1.0, false, 0, 0);
                    desc.start_phase = POCKET_FROM;
                    rt.call_void(
                        native_id::PLAY_ENTITY_SCRIPTED_ANIM,
                        &[self.ped.a, self.ped.b, (&mut desc as *mut ScriptedAnimDesc) as u64],
                    );
                    self.pocket = Pocket::Playing(0.0);
                } else if self.secs >= POCKET_WAIT_SECS {
                    log_line(format_args!("theft gesture skipped (loaded={loaded})"));
                    return false;
                }
                true
            }
            Pocket::Playing(t) => {
                *t += dt;
                let (in_pocket, over) = (*t >= NOTES_SECS, *t >= POCKET_SECS);
                if over {
                    let args = [self.ped.a, self.ped.b, u64::from(dict), u64::from(clip), 3];
                    log_line(format_args!("theft gesture done (playing={})", rt.call_bool(native_id::IS_ENTITY_PLAYING_ANIM, &args)));
                }
                if in_pocket {
                    self.put_notes_away(rt);
                }
                !over
            }
            Pocket::Done => false,
        }
    }

    fn end_pocket(&mut self, rt: &NativeRuntime) {
        self.put_notes_away(rt);
        if std::mem::replace(&mut self.pocket, Pocket::Done) != Pocket::Done {
            rt.call_void(native_id::REMOVE_ANIM_DICT, &[u64::from(joaat(POCKET_DICT))]);
        }
    }
}

/// She stops being managed: no pose, free to react to the world.
/// `tick_returning_npcs` walks her to her spot, turns her and restarts her scenario. `false` when she is
/// already there.
fn send_home(rt: &NativeRuntime, npc: &mut ActiveStreetNpc, dist: f32) -> bool {
    let far = npc.home_pos.is_finite_valid() && dist > RETURN_HOME_ARRIVE_DIST_M;
    npc.returning_home = true;
    npc.return_home_elapsed = 0.0;
    if far {
        // From 35 m away the walk alone takes longer than the time allowed for what is in her way.
        npc.return_home_limit = RETURN_HOME_TIMEOUT_SECS + dist.min(POST_SERVICE_RETURN_HOME_MAX_DIST_M) / WALK_MPS;
        npc.walk = Walk::default();
        walk_her(rt, npc.ped, &mut npc.walk, npc.home_pos, None, 0.0);
    } else {
        turn_on_her_feet(rt, npc.ped, npc.home_heading);
        npc.home_turn_secs = HOME_TURN_MAX_SECS;
    }
    far
}

/// Close enough to the heading asked for.
const TURNED_RAD: f32 = 0.05;

/// The game turns her with steps; without that native she only stops here, and `turn_left` turns her.
fn turn_on_her_feet(rt: &NativeRuntime, ped: Entity, heading: f32) {
    if !rt.task_achieve_heading(ped, heading, (HOME_TURN_MAX_SECS * 1000.0) as i32) {
        rt.clear_ped_tasks(ped);
    }
}

/// What is left to turn (radians), after this frame's step when the game does not do it.
fn turn_left(rt: &NativeRuntime, ped: Entity, target: f32, dt: f32) -> f32 {
    let step = if rt.has_native(native_id::TASK_ACHIEVE_HEADING) { 0.0 } else { HEADING_TURN_RATE_RAD_S * dt };
    let (hdg, left) = turn_heading_step(rt.get_entity_heading(ped), target, step);
    if step > 0.0 {
        rt.set_entity_heading(ped, hdg);
    }
    left
}

fn leave_spot(rt: &NativeRuntime, npc: &ActiveStreetNpc) {
    rt.set_blocking_non_temp_events(npc.ped, false);
}

/// Her lines and his, and her lips.
type Voices = (VoicePack, Option<std::sync::Arc<lips::Table>>);

fn read_voices(mods_dir: &std::path::Path, cfg: &config::Config) -> Voices {
    (load_voice_pack(mods_dir, cfg), lips::read(&mods_dir.join(&cfg.voice_pack_dir)))
}

fn load_voice_pack(mods_dir: &std::path::Path, cfg: &config::Config) -> VoicePack {
    let dir = mods_dir.join(&cfg.voice_pack_dir);
    let load_player_packs = cfg.player_voice_source == config::PlayerVoiceSource::Pack;
    let pack = if cfg.external_voice_pack || load_player_packs {
        VoicePack::load_with_players(
            &dir,
            cfg.external_voice_pack,
            if load_player_packs { &cfg.player_jason_dir } else { "" },
            if load_player_packs { &cfg.player_lucia_dir } else { "" },
        )
    } else {
        VoicePack::default()
    };
    log_line(format_args!(
        "voice pack {} (npc_pack={}, player_source={:?}, npc_banks={} (white={}, black={}), npc_lines={}, jason_wavs={}, lucia_wavs={})",
        dir.display(),
        cfg.external_voice_pack,
        cfg.player_voice_source,
        pack.bank_count(),
        pack.pool_bank_count(voice_pack::VoicePool::White),
        pack.pool_bank_count(voice_pack::VoicePool::Black),
        pack.line_count(),
        pack.player_line_count(false),
        pack.player_line_count(true),
    ));
    pack
}

pub(crate) fn on_script_frame(rt: &NativeRuntime) {
    if let Some(lock) = MOD_STATE.get()
        && let Ok(mut state) = lock.lock()
    {
        state.tick(rt);
    }
}

/// `false`: another copy of the DLL (a renamed backup left in `mods`) already runs in this process.
/// Two mods would spawn twice and undo each other's changes to the car, the camera and the client file.
fn claim_process(key: &str) -> bool {
    let pid = std::process::id().to_string();
    if std::env::var(key).is_ok_and(|owner| owner == pid) {
        return false;
    }
    // SAFETY: `SetEnvironmentVariableW` is thread-safe on Windows.
    unsafe { std::env::set_var(key, pid) };
    true
}

/// Entry invoked by `bootstrap.rs`'s one-shot `mainCRTStartup` trampoline right before
/// The game's executable executes its first instruction.
pub(crate) fn street_services_init(base: usize) {
    INIT_ONCE.call_once(|| {
        if !claim_process("STREET_SERVICES_OWNER_PID") {
            return;
        }
        let root = install_root_dir();
        init_logging(&root);
        log_line(format_args!(
            "v{} initializing (standalone zero-VISE/VISF, title_base={base:#x})",
            env!("CARGO_PKG_VERSION")
        ));

        let state = ModState::new(&root);
        clips::install(base, &state.mods_dir);
        let _ = MOD_STATE.set(Mutex::new(state));

        if bootstrap::install_runtime(base) {
            log_line(format_args!(
                "ready — waiting for game world & elected script thread"
            ));
        }
    });
}

/// What she says as she goes back to the street. `None`: she could not get to the car, he did nothing wrong.
fn walking_away_line(from: EncounterPhase, in_vehicle: bool, refused: bool, approach_timed_out: bool) -> Option<DialogueMoment> {
    if !in_vehicle {
        Some(DialogueMoment::EmergencyPlayerLeft)
    } else if refused {
        Some(DialogueMoment::PlayerDeclined)
    } else if approach_timed_out {
        None
    } else if matches!(from, EncounterPhase::ApproachingVehicle | EncounterPhase::LeaningOnCar) {
        Some(DialogueMoment::PlayerIgnored)
    } else {
        Some(DialogueMoment::PlayerDeclined)
    }
}

/// One frame of her walk to `goal`: a window or a door of `car` (its offset), or her spot.
fn walk_her(rt: &NativeRuntime, ped: Entity, walk: &mut Walk, goal: Vec3, car: Option<(Entity, Vec3)>, dt: f32) {
    send(rt, ped, walk, goal, car, 1.0, dt);
}

/// `speed`: 1 walks, 3 runs, up to the last steps.
fn send(rt: &NativeRuntime, ped: Entity, walk: &mut Walk, goal: Vec3, car: Option<(Entity, Vec3)>, speed: f32, dt: f32) {
    if rt.is_ped_intimidated(ped) {
        // Hands up at gunpoint: an order to walk would put them down.
        return walk.pause();
    }
    let pos = rt.get_entity_coords(ped);
    if !pos.is_finite_valid() || !goal.is_finite_valid() {
        return;
    }
    let clear = || {
        car.is_some()
            && rt.has_native(native_id::TASK_GO_STRAIGHT_TO_COORD_RELATIVE_TO_ENTITY)
            && rt.has_clear_los_to_coord(ped, goal, true, false) != Some(false)
    };
    match (walk.next(pos, rt.get_entity_heading(ped), goal, dt, clear), car) {
        (Some(Order::LastSteps), Some((veh, off))) => rt.task_go_straight_to_coord_relative_to_entity(ped, veh, off, 1.0, 10_000, 0),
        (Some(Order::Goal | Order::LastSteps), _) => rt.task_go_to_coord(ped, goal, speed),
        (Some(Order::Aside(to)), _) => rt.task_go_to_coord(ped, to, speed),
        (None, _) => {}
    }
}

