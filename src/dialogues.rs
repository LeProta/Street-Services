// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Voice lines of the encounters: original external bank for the prostitute, spoken game lines for
//! Jason / Lucia, one speaker at a time (`Exchange`), and in-game language detection for native
//! bottom-right UI prompts.
//!
//! The prostitute speaks only through the external original voice pack
//! (`play\mods\street_services\voices\`), from the one bank locked to her (pool matching her
//! model). Never a native game voice: a missing context, an inaudible gain or an empty pack
//! means silence. Jason / Lucia say their own recorded game lines (`player_line_contexts`),
//! never a breath / effort / pleasure sound: they stay silent during the act.
//! No bottom-center subtitle text is rendered on screen.

use std::collections::VecDeque;

use crate::anim_bridge::AnimPhase;
use crate::bootstrap::{Entity, NativeRuntime, joaat};
use crate::config::{Config, PlayerVoiceSource};
use crate::economy::ServiceTier;
use crate::npc_spawn::{PhonePose, voice_pool_for_model};
use crate::acoustics::Acoustics;
use crate::listener::Listener;
use crate::street_watch::{Alarm, StreetDanger};
use crate::vehicle_interaction::{AbortReason, ChatTone, RefusalReason, SeclusionStatus, VehicleTier};
use crate::lips::Lips;
use crate::voice_pack::{VoicePack, matches_voice_filter};
use crate::voice_stream::Mix;
use crate::zones::ZoneTier;
use crate::{log_line, log_once};

/// Supported UI prompt languages mapped from the game's `GET_CURRENT_LANGUAGE()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameLang {
    En,
    Fr,
    Es,
    De,
    It,
    Pt,
    Pl,
    Ru,
    Ja,
    Ko,
    ZhHans,
    ZhHant,
}

impl GameLang {
    /// The code whose JOAAT `GET_CURRENT_LANGUAGE()` returns, for each of the game's 13 written languages
    /// (compared by its own scripts; verified: `joaat("fr") == 0xAA17_6149`).
    pub const GAME_CODES: [(&'static str, Self); 13] = [
        ("en", Self::En),
        ("fr", Self::Fr),
        ("es", Self::Es),
        ("es-mx", Self::Es),
        ("de", Self::De),
        ("it", Self::It),
        ("pt", Self::Pt),
        ("pl", Self::Pl),
        ("ru", Self::Ru),
        ("ja", Self::Ja),
        ("ko", Self::Ko),
        ("zh-hans", Self::ZhHans),
        ("zh-hant", Self::ZhHant),
    ];

    pub fn from_game_hash(hash: u32) -> Self {
        Self::GAME_CODES.iter().find(|(code, _)| joaat(code) == hash).map_or(Self::En, |(_, lang)| *lang)
    }

    pub fn from_ini_override(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "en-us" | "en-gb" | "english" => Some(Self::En),
            "fr" | "fr-fr" | "french" => Some(Self::Fr),
            "es" | "es-es" | "es-mx" | "spanish" => Some(Self::Es),
            "de" | "de-de" | "german" => Some(Self::De),
            "it" | "it-it" | "italian" => Some(Self::It),
            "pt" | "pt-br" | "portuguese" => Some(Self::Pt),
            "pl" | "polish" => Some(Self::Pl),
            "ru" | "russian" => Some(Self::Ru),
            "ja" | "japanese" => Some(Self::Ja),
            "ko" | "korean" => Some(Self::Ko),
            "zh-hans" | "zh-cn" => Some(Self::ZhHans),
            "zh-hant" | "zh-tw" => Some(Self::ZhHant),
            _ => None,
        }
    }

    pub fn resolve(rt: &NativeRuntime, cfg: &Config) -> Self {
        Self::pick(Self::from_ini_override(&cfg.subtitle_language), Self::from_game_hash(rt.get_current_language_hash()))
    }

    /// The game only has the letters of its own language, on top of the Latin ones: any other alphabet
    /// forced by the settings would leave empty lines (seen in game).
    fn pick(forced: Option<Self>, game: Self) -> Self {
        match forced {
            Some(Self::Ru | Self::Ja | Self::Ko | Self::ZhHans | Self::ZhHant) | None => game,
            Some(latin) => latin,
        }
    }
}

/// Live-verified English ambient voice cue categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCue {
    StreetFlirt,
    ApproachCar,
    AtWindow,
    AcceptBoard,
    DeclineWalkAway,
    RefusalAnnoyed,
    InCarPoliceWarn,
    InCarAgree,
    PaymentAccepted,
    SeclusionHint,
    NoFundsAnnoyed,
    Goodbye,
    PanicFlee,
    AbruptDriveShock,
}

impl VoiceCue {
    /// Original street voice bank contexts (external voice pack, `s_f_y_hooker_*` banks). The contexts
    /// of a line take turns inside her own bank (`VoicePack::pick_npc_line`): none masks another.
    pub fn pack_contexts(self) -> &'static [&'static str] {
        match self {
            Self::StreetFlirt => {
                &["solicit_generic", "generic_hi", "generic_hows_it_going", "chat_across_street_state"]
            }
            // `nice_car` only for an upscale car: see `pack_contexts_for`.
            Self::ApproachCar => &["generic_hi", "generic_hows_it_going"],
            Self::AtWindow => &["solicit_generic"],
            Self::AcceptBoard => &["generic_yes", "hooker_secluded"],
            Self::SeclusionHint => &["hooker_secluded"],
            Self::InCarAgree => &["hooker_offer_service"],
            Self::PaymentAccepted => &["generic_thanks", "generic_yes"],
            Self::DeclineWalkAway => &[
                "hooker_declined",
                "generic_whatever",
                "generic_no",
                "apology_no_trouble",
                "generic_curse_med",
            ],
            Self::RefusalAnnoyed => &[
                "generic_no",
                "hooker_declined",
                "generic_insult_med",
                "shout_insult",
                "generic_insult_high",
            ],
            Self::NoFundsAnnoyed => &["hooker_leaves_angry", "generic_curse_med", "shout_insult"],
            Self::InCarPoliceWarn => &["generic_frightened_med", "generic_shocked_med"],
            Self::Goodbye => &["sex_finished", "generic_bye"],
            Self::PanicFlee => &["generic_frightened_high", "gun_beg"],
            Self::AbruptDriveShock => &["generic_shocked_high", "generic_curse_high"],
        }
    }
}

/// Her contexts during `InService`, per tier (aligned with `street_services_anims.ini`:
/// Express = `bj_*`, Standard/Deluxe = `sex_*`); `Exit` moves on to `sex_finished`.
/// `sex_hj` is unused: no tier and no clip shows that act. `_fem`: said to a woman (the original game).
pub fn npc_in_service_contexts(tier: ServiceTier, phase: AnimPhase, is_lucia: bool) -> &'static [&'static str] {
    match (phase, tier, is_lucia) {
        (AnimPhase::Exit, ..) => &["sex_finished"],
        (_, ServiceTier::Quick, false) => &["sex_oral"],
        (_, ServiceTier::Quick, true) => &["sex_oral_fem"],
        (.., false) => &["sex_generic"],
        (.., true) => &["sex_generic_fem"],
    }
}

/// Situations in which the protagonist speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerLine {
    Greeting,
    Accept,
    Refuse,
    Payment,
    /// He settles her down (police close, reckless driving).
    CalmDown,
    /// He bumped something with her on board.
    Sorry,
    /// Gunfire, crash, police raid...
    Danger,
    /// `PostServiceChat`, friendly answer.
    Sympathy,
    /// `PostServiceChat`, dry answer.
    Sarcasm,
    Goodbye,
}

impl PlayerLine {
}

/// The protagonist's answer to her anecdote.
pub const fn chat_player_line(tone: ChatTone) -> PlayerLine {
    match tone {
        ChatTone::Sympathy => PlayerLine::Sympathy,
        ChatTone::Sarcasm => PlayerLine::Sarcasm,
    }
}

/// Spoken game contexts of Jason / Lucia, for both tracks (native speech and extracted WAVs).
/// Each one was found by its wave ids `joaat("<context>_NN")` in his and in her own bank of
/// `story000.rpf / sfx/story000.speech.player`. The wording was not transcribed.
pub fn player_line_contexts(is_lucia: bool, line: PlayerLine) -> &'static [&'static str] {
    match (line, is_lucia) {
        (PlayerLine::Greeting, false) => &["greet_whats_up", "greet_friendly_female", "greet_general_female"],
        (PlayerLine::Greeting, true) => &["greet_friendly_female", "greet_whats_up"],
        (PlayerLine::Accept, false) => &["generic_agree"],
        (PlayerLine::Accept, true) => &["generic_agree", "generic_interested"],
        (PlayerLine::Refuse, false) => &["defuse_nevermind", "defuse_whatever"],
        (PlayerLine::Refuse, true) => &["defuse_nevermind"],
        (PlayerLine::Payment, _) => &["tip_dancer"],
        (PlayerLine::CalmDown, _) => &["defuse_generic_low"],
        (PlayerLine::Sorry, _) => &["excuse_me"],
        (PlayerLine::Danger, _) => &["generic_curse_med"],
        (PlayerLine::Sympathy, false) => &["generic_interested", "greet_compliment_general"],
        (PlayerLine::Sympathy, true) => &["greet_compliment_general", "generic_agree"],
        (PlayerLine::Sarcasm, false) => &["insult_subtle", "defuse_whatever"],
        (PlayerLine::Sarcasm, true) => &["insult_subtle", "whatever"],
        (PlayerLine::Goodbye, false) => &["goodbye_friendly"],
        (PlayerLine::Goodbye, true) => &["goodbye_friendly", "goodbye_stranger"],
    }
}

/// Filters candidate protagonist contexts against `[voices]` whitelist & blacklist.
pub fn filter_player_contexts<'a>(
    contexts: &[&'a str],
    whitelist: &[String],
    blacklist: &[String],
) -> Vec<&'a str> {
    contexts
        .iter()
        .copied()
        .filter(|ctx| matches_voice_filter(ctx, None, whitelist, blacklist))
        .collect()
}

/// Rotates a candidate slice so consecutive calls try a different leading context without immediate repeats.
pub fn rotate_contexts<'a>(contexts: &[&'a str], cursor: usize) -> Vec<&'a str> {
    if contexts.is_empty() {
        return Vec::new();
    }
    let shift = cursor % contexts.len();
    let mut out = Vec::with_capacity(contexts.len());
    out.extend_from_slice(&contexts[shift..]);
    out.extend_from_slice(&contexts[..shift]);
    out
}

/// A line of the protagonist's that has no place in danger.
fn is_calm(line: PlayerLine) -> bool {
    !matches!(line, PlayerLine::Danger | PlayerLine::CalmDown | PlayerLine::Sorry)
}

/// Longest clip (seconds) of a spoken context, measured on the game's own files.
pub fn longest_native_line_secs(ctx: &str, is_lucia: bool) -> f32 {
    let (jason, lucia) = match ctx {
        "insult_subtle" => (2.10, 2.49),
        "greet_compliment_general" => (1.73, 2.10),
        "generic_interested" => (1.50, 1.65),
        "generic_agree" => (1.44, 1.24),
        "defuse_generic_low" => (1.34, 1.38),
        "defuse_nevermind" => (1.25, 1.84),
        "generic_curse_med" => (1.09, 1.31),
        "defuse_whatever" => (1.03, 1.70),
        "goodbye_friendly" => (0.93, 0.67),
        "goodbye_stranger" => (0.90, 1.27),
        "whatever" => (0.83, 1.49),
        "tip_dancer" => (0.80, 1.16),
        "greet_whats_up" => (0.73, 1.20),
        "excuse_me" => (0.70, 1.30),
        "greet_general_female" => (0.66, 1.05),
        "greet_friendly_female" => (0.61, 1.36),
        _ => (2.5, 2.5),
    };
    if is_lucia { lucia } else { jason }
}

/// One turn of a conversation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Npc(Entity, DialogueMoment, VoiceCue),
    Player(PlayerLine),
}

/// Delay seen between a native speech request and its sound (0.8 s), with a margin.
const NATIVE_START_SECS: f32 = 1.1;
/// Max time `Exchange` waits for the audio worker to start submitting the first chunk before counting down anyway.
const AUDIO_START_WAIT_SECS: f32 = 0.35;
/// Silence kept between two turns.
const TURN_GAP_SECS: f32 = 0.25;

/// Who holds the floor.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Speaking {
    /// `calm`: cut as soon as she is in danger; `phone`: `PhoneTalk` line (keeps holding the phone);
    /// `dying`: final death cry (only case allowed while dead); `in_service_exit`: `Exit` `sex_finished`
    /// clip (subsequent goodbye/anecdote queues after it instead of cutting it); `wait_left`: max wait for worker start.
    Npc { ped: Entity, left: f32, calm: bool, phone: bool, dying: bool, in_service_exit: bool, wait_left: f32 },
    /// Extracted WAV: known duration.
    PlayerClip { left: f32, calm: bool, wait_left: f32 },
    /// Native speech: ends when `IS_AMBIENT_SPEECH_PLAYING` drops, bounded by the clip length.
    PlayerNative { elapsed: f32, longest: f32, heard: bool, calm: bool },
    Gap { left: f32 },
}

/// Strict one-at-a-time sequence of turns (pure: unit-testable without runtime).
#[derive(Debug, Default)]
struct Exchange {
    queue: VecDeque<Turn>,
    speaking: Option<Speaking>,
}

impl Exchange {
    /// Who says a line of the voice pack.
    fn speaker(&self, player_ped: Entity) -> Option<Entity> {
        match self.speaking {
            Some(Speaking::Npc { ped, .. }) => Some(ped),
            Some(Speaking::PlayerClip { .. }) => Some(player_ped),
            _ => None,
        }
    }

    /// Somebody speaks, or still has to.
    fn is_busy(&self) -> bool {
        self.speaking.is_some() || !self.queue.is_empty()
    }

    /// Replaces the pending turns. Her new line may cut her own current one (same channel), never his;
    /// his line always waits for the end of hers. Returns `true` when an active NPC clip was cut.
    fn replace(&mut self, turns: &[Turn]) -> bool {
        self.queue = turns.iter().copied().collect();
        if matches!(self.speaking, Some(Speaking::Npc { .. } | Speaking::Gap { .. }))
            && matches!(turns.first(), Some(Turn::Npc(..)))
        {
            let cut_npc = matches!(self.speaking, Some(Speaking::Npc { .. }));
            self.speaking = None;
            return cut_npc;
        }
        false
    }

    /// Next turn to start, once nobody speaks.
    fn next_turn(&mut self) -> Option<Turn> {
        if self.speaking.is_some() { None } else { self.queue.pop_front() }
    }

    fn tick(&mut self, dt: f32, native_playing: bool, audio_started: bool) {
        let dt = dt.max(0.0);
        let done = match &mut self.speaking {
            None => return,
            Some(Speaking::Gap { left }) => {
                *left -= dt;
                if *left <= 0.0 {
                    self.speaking = None;
                }
                return;
            }
            Some(Speaking::Npc { left, wait_left, .. } | Speaking::PlayerClip { left, wait_left, .. }) => {
                if audio_started || *wait_left <= 0.0 {
                    *wait_left = 0.0;
                    *left -= dt;
                } else {
                    let used = dt.min(*wait_left);
                    *wait_left -= used;
                    *left -= dt - used;
                }
                *left <= 0.0
            }
            Some(Speaking::PlayerNative { elapsed, longest, heard, .. }) => {
                *elapsed += dt;
                *heard |= native_playing;
                if *heard {
                    !native_playing || *elapsed >= *longest + NATIVE_START_SECS + 3.0
                } else {
                    *elapsed >= *longest + NATIVE_START_SECS
                }
            }
        };
        if done {
            self.speaking = Some(Speaking::Gap { left: TURN_GAP_SECS });
        }
    }

    fn involves(&self, ped: Entity) -> bool {
        matches!(self.speaking, Some(Speaking::Npc { ped: p, .. }) if p == ped)
            || self.queue.iter().any(|t| matches!(t, Turn::Npc(p, ..) if *p == ped))
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// All she may still say in danger and shortly after: fear, threat, pain (as the original game uses them).
/// Everything else (calm lines, insults, shoves, threats to call cops) belongs to a calm moment.
const DANGER_CONTEXTS: [&str; 18] = [
    "generic_frightened_high", "generic_frightened_med", "generic_shocked_high", "generic_shocked_med", "gun_beg",
    "phone_surprise_gunfire", "phone_surprise_explosion",
    "shout_threaten_cop", "dodge", "fight_run", "fight", "shout_threaten_ped",
    "generic_curse_high",
    "pain_medium_generic", "pain_high_generic", "death_low_generic", "death_high_short", "death_gargle",
];
/// From the last sign of danger to her next calm line. A cause stays 8 s on her mind first (`Alarm`).
const CALM_AFTER_SECS: f32 = 8.0;

/// Paces her vocals during `InService`: never a new one while the previous clip and its breath gap
/// still run (unit-testable without runtime).
#[derive(Debug, Clone, Default)]
pub struct MoanScheduler {
    busy_remaining: f32,
}

impl MoanScheduler {
    pub fn reset(&mut self) {
        self.busy_remaining = 0.0;
    }

    pub fn tick(&mut self, dt: f32) {
        self.busy_remaining = (self.busy_remaining - dt.max(0.0)).max(0.0);
    }

    pub fn is_busy(&self) -> bool {
        self.busy_remaining > 0.0
    }

    /// Natural breath gap (seconds) appended after a clip finishes, paced by animation phase & tier.
    pub fn breath_gap(phase: AnimPhase, tier: ServiceTier, counter: usize) -> f32 {
        let jitter = (counter % 3) as f32 * 0.25;
        match phase {
            AnimPhase::Enter => 1.5 + jitter,
            AnimPhase::Loop => match tier {
                ServiceTier::Quick => 0.75 + jitter,
                ServiceTier::Standard => 0.60 + jitter,
                ServiceTier::Deluxe => 0.50 + jitter,
            },
            AnimPhase::Exit => 0.90 + jitter,
            AnimPhase::Idle => 2.0,
        }
    }

    /// Locks the channel until a clip of `clip_duration_secs` and its breath gap are over.
    pub fn record_played(&mut self, clip_duration_secs: f32, phase: AnimPhase, tier: ServiceTier, counter: usize) {
        let dur = if clip_duration_secs.is_finite() {
            clip_duration_secs.clamp(0.35, crate::voice_pack::MAX_LINE_SECS)
        } else {
            2.0
        };
        self.busy_remaining = dur + Self::breath_gap(phase, tier, counter);
    }
}

/// Logical encounter dialogue moments (audio cues only — zero bottom-center HUD rendering).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogueMoment {
    StreetNearby,
    ApproachingCar,
    AtCarWindow,
    /// At the window of a client she knows well.
    RegularAtWindow,
    PlayerAccepted,
    PlayerDeclined,
    NpcRefused(RefusalReason),
    InCarOnRoad,
    InCarWitnesses,
    InCarPoliceNearby,
    InCarSecludedReady,
    /// Re-offering in the car after at least one service completed this session.
    InCarOfferAgain,
    InCarPaid,
    InCarNoFunds,
    PostServiceGoodbye,
    /// One of them ends the evening, after a service.
    ServedGoodbye,
    /// He got out of the car and left her there, no service going on.
    PlayerWalkedOff,
    /// Her goodbye after the last service she does (`max_services_per_session`).
    HadEnough,
    EmergencyGunfire,
    EmergencyPolice,
    EmergencyAbruptDrive,
    EmergencyPlayerLeft,
    EmergencyPlayerArmed,
    EmergencyVehicleDisabled,
    EmergencyIntruder,
    /// She sees people react to something: no flight.
    ShockingScene,
    EmergencyHostileAnimal,
    /// She runs, the mod does not know from what.
    Frightened,
    /// She jumps aside in front of the hood (car moved while she crossed its path).
    EmergencyDodge,
    /// Police are on their way for him (`RaiseWantedByPolice`): she is afraid.
    EmergencyPoliceReport,
    /// Police tension reached its warning threshold.
    PoliceTensionWarning,
    /// Light / medium body impact with her on board.
    LightBump,
    /// The player left her at the window or on the way without a word (no cancel pressed).
    PlayerIgnored,
    WarnBadSpot,
    WarnRecklessDriving,
    WarnImpatient,
    WarnMenuIdle,
    GiveUpImpatient,
    GiveUpMenuIdle,
    PostChatAnecdote,
    PostChatReply(ChatTone),
    /// Her goodbye after the chat.
    PostChatFarewell,
    /// Repeated honks / hails she already answered.
    PlayerInsistent,
    /// The player on foot walks into her, for the n-th time of this argument.
    BumpedOnFoot(u8),
    /// The player on foot hangs around her.
    Loitering,
    /// She was hit.
    Assaulted,
    /// Badly hurt: she cries, says nothing.
    Hurt { severe: bool },
    /// Her last cry.
    Dying,
    /// The player drives away after an argument with her.
    DisputeWon,
    /// With the mugger: she gets out to hit the player, hits him, he is down or gone.
    AmbushJoin,
    AmbushFight,
    AmbushWon,
    /// He greets her on foot, for the nth time in a row: hello, a word, an answer, goodbye.
    Greeted(u8),
    /// He taunts her on foot, for the nth time in a row.
    Taunted(u8),
    /// She talks to herself while waiting.
    StreetSoliloquy,
    /// Two waiting NPCs standing side by side chat with each other (opener and answer).
    DuoChatState,
    DuoChatResp,
    StreetGunfire,
    StreetExplosion,
    /// Line `step` (0 intro, 1-3 chat, 4 outro) of phone conversation `conv` (0-7).
    PhoneTalk { conv: u8, step: u8 },
    /// She reads / scrolls her phone.
    PhoneIdle,
    PhoneLoitering,
    PhoneGunfire,
    PhoneExplosion,
}

impl DialogueMoment {
    fn is_cry(self) -> bool {
        matches!(self, Self::Hurt { .. } | Self::Dying)
    }

    /// `true` for phone conversation lines before the outro (`step < PHONE_OUTRO`).
    pub fn is_ongoing_phone_call(self) -> bool {
        matches!(self, Self::PhoneTalk { step, .. } if step < PHONE_OUTRO)
    }
}

/// Health lost to one blow (she has 150) from which she cries instead of protesting. Measured: a punch
/// takes 20 or 30, a pistol 46 or 102. The original game's own thresholds were not found.
const HURT_LOSS: i32 = 31;
const SEVERE_LOSS: i32 = 50;

/// What a blow that cost her `loss` points of health makes her say.
pub fn blow_moment(loss: i32) -> DialogueMoment {
    if loss >= HURT_LOSS { DialogueMoment::Hurt { severe: loss >= SEVERE_LOSS } } else { DialogueMoment::Assaulted }
}

/// `phone_conv<N>_*`: each conversation is played in this order, from one bank.
const PHONE_CONVS: [[&str; 5]; 8] = [
    ["phone_conv1_intro", "phone_conv1_chat1", "phone_conv1_chat2", "phone_conv1_chat3", "phone_conv1_outro"],
    ["phone_conv2_intro", "phone_conv2_chat1", "phone_conv2_chat2", "phone_conv2_chat3", "phone_conv2_outro"],
    ["phone_conv3_intro", "phone_conv3_chat1", "phone_conv3_chat2", "phone_conv3_chat3", "phone_conv3_outro"],
    ["phone_conv4_intro", "phone_conv4_chat1", "phone_conv4_chat2", "phone_conv4_chat3", "phone_conv4_outro"],
    ["phone_conv5_intro", "phone_conv5_chat1", "phone_conv5_chat2", "phone_conv5_chat3", "phone_conv5_outro"],
    ["phone_conv6_intro", "phone_conv6_chat1", "phone_conv6_chat2", "phone_conv6_chat3", "phone_conv6_outro"],
    ["phone_conv7_intro", "phone_conv7_chat1", "phone_conv7_chat2", "phone_conv7_chat3", "phone_conv7_outro"],
    ["phone_conv8_intro", "phone_conv8_chat1", "phone_conv8_chat2", "phone_conv8_chat3", "phone_conv8_outro"],
];
const PHONE_OUTRO: u8 = 4;

/// What he just said to her on foot, by the game's own "Greet" and "Antagonize".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Address {
    Greet,
    Taunt,
}

/// What the nearest waiting NPC perceives this frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct StreetScene {
    pub ped: Entity,
    pub dist: f32,
    /// Distance at which the player can hail her.
    pub hail_range: f32,
    pub on_foot: bool,
    /// On foot, unarmed and turned to her.
    pub stares: bool,
    /// What he is telling her (lasts half a second), and whether he is still speaking.
    pub address: Option<Address>,
    pub he_speaks: bool,
    /// Player's speed (his car's when driving), m/s.
    pub speed_mps: f32,
    /// Hail key / horn pressed near her without any answer from the encounter machine.
    pub unanswered_hail: bool,
    pub player_armed: bool,
    /// She would not come to him (`would_refuse`).
    pub refuses: bool,
    /// Offended by him, or she remembers how he behaved: no friendly talk.
    pub cold: bool,
    /// `0..1`, drawn every frame.
    pub roll: f32,
    pub gunfire: bool,
    pub explosion: bool,
    /// Blows received so far, while one is on her mind.
    pub hits: u32,
    /// Health the last one cost her.
    pub loss: i32,
    /// She runs from an attacking animal.
    pub animal: bool,
    /// Something people around react to: cry, alarm, crash.
    pub shocking: bool,
    pub phone: PhonePose,
    /// Let go by the mod: she only reacts to what he does to her.
    pub released: bool,
    /// In danger, or just was (`DialogueDirector::frighten`): she only reacts too.
    pub tense: bool,
}

impl StreetScene {
    /// The same scene with what alarms her.
    pub fn alarmed(self, alarm: &Alarm) -> Self {
        let danger = alarm.danger();
        Self {
            player_armed: self.player_armed || danger == Some(StreetDanger::ArmedPlayer),
            gunfire: danger == Some(StreetDanger::Gunfire),
            explosion: danger == Some(StreetDanger::Explosion),
            hits: alarm.hits(),
            loss: alarm.loss,
            shocking: matches!(danger, Some(StreetDanger::ShockingEvent(_))),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    /// She called out to him.
    Ignored,
    /// They argued.
    Dispute,
}

/// He greets or taunts her again within this time: the same talk goes on.
const TALK_SECS: f32 = 30.0;
/// From his words to her answer (a passer-by takes 0.2 to 1 s, once he is done); how long she remembers them.
const ANSWER_SECS: f32 = 0.5;
const PENDING_SECS: f32 = 6.0;

/// From this greeting on she only shrugs him off.
const COLD_GREETING: u8 = 4;

/// From one soliloquy of hers to the next, at random.
const SOLILOQUY_SECS: (f32, f32) = (90.0, 150.0);

/// Beyond this distance a street line is hardly audible (gain fades out at 30 m).
pub const STREET_EARSHOT_M: f32 = 25.0;

/// Picks what the nearest waiting NPC says on her own: reactions first, then her phone call or a
/// soliloquy. Pure state machine (no runtime), fed once per frame while `WaitingForHail`.
#[derive(Debug, Clone, Default)]
struct StreetBrain {
    ped: Entity,
    callout_cooldown: f32,
    hails: u8,
    hail_window: f32,
    bump_cooldown: f32,
    bumps: u8,
    loiter_secs: f32,
    follow_up: Option<(FollowUp, f32)>,
    /// What he said and she has yet to answer, since when.
    heard: Option<(Address, f32)>,
    /// `StreetScene::address` of the last frame.
    address: Option<Address>,
    /// The talk so far: how many answers to that, seconds since the last one.
    talk: Option<(Address, u8, f32)>,
    answered_hits: u32,
    reacted_armed: bool,
    reacted_alarm: bool,
    /// Limits urgent reactions when two NPCs keep swapping as the nearest one.
    urgent_cooldown: f32,
    /// From one cry of pain to the next.
    cry_cooldown: f32,
    /// People react to each other all night long on a busy street: she comments on it now and then.
    shocking_cooldown: f32,
    /// She already called out to the car standing there (a phone user then resumes her call).
    called_this_car: bool,
    /// Conversation in progress: `(conversation, next step)`.
    call: Option<(u8, u8)>,
    next_conv: u8,
    /// Silence left before her next unprompted line.
    idle_gap: f32,
    looked_at_phone: bool,
    /// Who talked to herself, and the time left before she does it again.
    soliloquies: Vec<(Entity, f32)>,
}

impl StreetBrain {
    /// Forgets the current NPC (engaged, gone or replaced); the conversation rotation goes on.
    fn reset(&mut self) {
        *self = Self {
            next_conv: self.next_conv,
            callout_cooldown: self.callout_cooldown,
            urgent_cooldown: self.urgent_cooldown,
            cry_cooldown: self.cry_cooldown,
            shocking_cooldown: self.shocking_cooldown,
            soliloquies: std::mem::take(&mut self.soliloquies),
            idle_gap: 4.0,
            ..Self::default()
        };
    }

    /// The other one followed her until now: she does not cry again at what she just cried at.
    fn take_over(&mut self, other: &mut Self, ped: Entity) {
        if self.ped != ped && other.ped == ped {
            let mut merged = std::mem::take(&mut self.soliloquies);
            let moved = std::mem::take(&mut other.soliloquies);
            *self = other.clone();
            for (p, left) in moved {
                if let Some((_, cur)) = merged.iter_mut().find(|(ep, _)| *ep == p) {
                    *cur = cur.max(left);
                } else {
                    merged.push((p, left));
                }
            }
            self.soliloquies = merged;
            other.reset();
        }
    }

    /// `true` from the second unanswered hail within 6 s.
    fn insistent_hail(&mut self) -> bool {
        self.hails = if self.hail_window > 0.0 { self.hails.saturating_add(1) } else { 1 };
        self.hail_window = 6.0;
        self.hails >= 2
    }

    fn tick(&mut self, dt: f32) {
        self.callout_cooldown = (self.callout_cooldown - dt).max(0.0);
        self.hail_window = (self.hail_window - dt).max(0.0);
        if self.loiter_secs < 0.0 {
            self.loiter_secs = (self.loiter_secs + dt).min(0.0);
        }
        self.bump_cooldown = (self.bump_cooldown - dt).max(0.0);
        self.urgent_cooldown = (self.urgent_cooldown - dt).max(0.0);
        self.cry_cooldown = (self.cry_cooldown - dt).max(0.0);
        self.shocking_cooldown = (self.shocking_cooldown - dt).max(0.0);
        self.soliloquies.retain_mut(|(_, left)| {
            *left -= dt;
            *left > 0.0
        });
        if let Some((_, since)) = &mut self.heard {
            *since += dt;
        }
        self.heard = self.heard.filter(|h| h.1 < PENDING_SECS);
        if let Some((_, _, since)) = &mut self.talk {
            *since += dt;
        }
        self.talk = self.talk.filter(|t| t.2 < TALK_SECS);
        if let Some((_, left)) = &mut self.follow_up {
            *left -= dt;
            if *left <= 0.0 {
                self.follow_up = None;
            }
        }
    }

    /// Her next line and whether it is urgent (cuts a line of hers). `busy`: somebody speaks.
    fn step(&mut self, s: &StreetScene, dt: f32, busy: bool) -> Option<(DialogueMoment, bool)> {
        use DialogueMoment as M;
        let line = self.pick_line(s, dt, busy);
        if let Some((m, _)) = line
            && !matches!(m, M::StreetSoliloquy | M::PhoneIdle | M::PhoneTalk { .. })
        {
            // After reacting to him she does not go straight back to her own business.
            self.idle_gap = self.idle_gap.max(8.0);
        }
        line
    }

    fn pick_line(&mut self, s: &StreetScene, dt: f32, busy: bool) -> Option<(DialogueMoment, bool)> {
        use DialogueMoment as M;
        if s.ped != self.ped {
            self.reset();
            self.ped = s.ped;
        }
        if !s.dist.is_finite() || s.dist > STREET_EARSHOT_M {
            return None;
        }
        let on_phone = s.phone != PhonePose::None;
        let pick = |phone: M, other: M| if on_phone { phone } else { other };

        // Reactions.
        let can_react = self.urgent_cooldown <= 0.0;
        let blow = blow_moment(s.loss);
        // The shot is heard before the wound shows: her cry cuts the word she had for it.
        let can_react_to_it = if blow.is_cry() { self.cry_cooldown <= 0.0 } else { can_react };
        if s.hits != 0 && s.hits != self.answered_hits && can_react_to_it {
            self.answered_hits = s.hits;
            self.urgent_cooldown = 3.0;
            if blow.is_cry() {
                self.cry_cooldown = 3.0;
            }
            self.call = None;
            self.follow_up = None;
            return Some((blow, true));
        }
        if !s.gunfire && !s.explosion {
            self.reacted_alarm = false;
        } else if !self.reacted_alarm && can_react {
            self.reacted_alarm = true;
            self.urgent_cooldown = 3.0;
            self.call = None;
            self.follow_up = None;
            return Some((
                if s.explosion {
                    pick(M::PhoneExplosion, M::StreetExplosion)
                } else {
                    pick(M::PhoneGunfire, M::StreetGunfire)
                },
                true,
            ));
        }
        if !s.player_armed {
            self.reacted_armed = false;
        } else if !self.reacted_armed && s.dist <= 12.0 && can_react {
            self.reacted_armed = true;
            self.urgent_cooldown = 3.0;
            self.call = None;
            self.follow_up = None;
            return Some((M::EmergencyPlayerArmed, true));
        }
        if s.animal && can_react {
            self.urgent_cooldown = 3.0;
            self.call = None;
            self.follow_up = None;
            return Some((M::EmergencyHostileAnimal, true));
        }
        // Taunted, she comes and pushes him: the game's own reaction, not a shove of his.
        let pushes_him = matches!(self.talk, Some((Address::Taunt, ..)));
        if s.on_foot && s.dist < 0.95 && s.speed_mps > 0.8 && self.bump_cooldown <= 0.0 && !pushes_him {
            self.bump_cooldown = 6.0;
            self.call = None;
            let again = matches!(self.follow_up, Some((FollowUp::Dispute, _)));
            self.bumps = if again { self.bumps.saturating_add(1) } else { 1 };
            // Shoved by an armed man, or in danger: afraid, neither angry nor insulting.
            if s.tense || s.player_armed {
                self.follow_up = None;
                return Some((M::Frightened, true));
            }
            self.follow_up = Some((FollowUp::Dispute, 20.0));
            return Some((M::BumpedOnFoot(self.bumps), true));
        }
        let address = std::mem::replace(&mut self.address, s.address);
        if s.released || s.tense {
            self.heard = None;
            if s.tense {
                self.follow_up = None;
            }
            return None;
        }
        if s.shocking && self.shocking_cooldown <= 0.0 && !busy {
            self.shocking_cooldown = 30.0;
            return Some((M::ShockingScene, false));
        }
        if s.unanswered_hail && self.insistent_hail() && !busy {
            self.follow_up = Some((FollowUp::Dispute, 20.0));
            return Some((M::PlayerInsistent, false));
        }
        if s.address.is_some() && s.address != address {
            self.heard = s.address.map(|a| (a, 0.0));
        }
        if busy {
            return None;
        }
        if let Some((a, _)) = self.heard.filter(|h| h.1 >= ANSWER_SECS && !s.he_speaks) {
            self.heard = None;
            let n = self.talk.filter(|t| t.0 == a).map_or(0, |t| t.1.saturating_add(1));
            self.talk = Some((a, n, 0.0));
            self.call = None;
            // Not a stranger who stares any more.
            self.loiter_secs = -25.0;
            if a == Address::Taunt {
                self.follow_up = Some((FollowUp::Dispute, 20.0));
            }
            let greeted = if s.cold { n.max(COLD_GREETING) } else { n };
            return Some((if a == Address::Greet { M::Greeted(greeted) } else { M::Taunted(n) }, false));
        }
        if s.dist > s.hail_range + 2.0
            && let Some((kind, _)) = self.follow_up.take()
        {
            return Some((
                match kind {
                    FollowUp::Ignored => M::PlayerIgnored,
                    FollowUp::Dispute => M::DisputeWon,
                },
                false,
            ));
        }
        // A stared-at passer-by speaks after 2-11 s.
        if s.stares && s.dist < 4.0 {
            if self.loiter_secs >= 0.0 {
                self.loiter_secs += dt;
            }
            if self.loiter_secs >= 7.0 {
                self.loiter_secs = -25.0;
                return Some((pick(M::PhoneLoitering, M::Loitering), false));
            }
        } else {
            self.loiter_secs = self.loiter_secs.min(0.0);
        }

        // Callout to a slow car close to her; she first hangs up if she is on a call.
        let car_close = !s.on_foot && s.dist <= s.hail_range + 2.0 && s.speed_mps < 6.0;
        if !car_close {
            self.called_this_car = false;
        } else if self.callout_cooldown <= 0.0 && !s.refuses && !(on_phone && self.called_this_car) {
            if let Some((conv, 1..=PHONE_OUTRO)) = self.call {
                self.call = None;
                self.idle_gap = 15.0;
                return Some((M::PhoneTalk { conv, step: PHONE_OUTRO }, false));
            }
            self.call = None;
            self.callout_cooldown = 14.0;
            self.called_this_car = true;
            self.follow_up.get_or_insert((FollowUp::Ignored, 15.0));
            return Some((M::StreetNearby, false));
        }

        // Unprompted lines.
        self.idle_gap -= dt;
        if self.idle_gap > 0.0 || (car_close && !on_phone) {
            return None;
        }
        match s.phone {
            PhonePose::None => {
                if self.soliloquies.iter().any(|(ped, _)| *ped == s.ped) {
                    return None;
                }
                self.soliloquies.push((s.ped, SOLILOQUY_SECS.0 + (SOLILOQUY_SECS.1 - SOLILOQUY_SECS.0) * s.roll));
                Some((M::StreetSoliloquy, false))
            }
            PhonePose::Screen => {
                self.idle_gap = 22.0;
                Some((M::PhoneIdle, false))
            }
            PhonePose::Call => {
                let (conv, step) = match self.call {
                    Some(c) => c,
                    None if !self.looked_at_phone => {
                        self.looked_at_phone = true;
                        self.idle_gap = 6.0;
                        return Some((M::PhoneIdle, false));
                    }
                    None => {
                        let conv = self.next_conv;
                        self.next_conv = (conv + 1) % PHONE_CONVS.len() as u8;
                        (conv, 0)
                    }
                };
                if step >= PHONE_OUTRO {
                    self.call = None;
                    self.looked_at_phone = false;
                    self.idle_gap = 14.0;
                } else {
                    self.call = Some((conv, step + 1));
                    // The other party speaks.
                    self.idle_gap = 2.0;
                }
                Some((M::PhoneTalk { conv, step }, false))
            }
        }
    }
}


/// Her reaction to an interruption, using only the existing cues / WAV contexts:
/// threat (armed intruder, scripted scene, gunfire) = `generic_frightened_high` / `gun_beg`,
/// crash / rollover / dead car = `generic_shocked_high` / `generic_curse_high`,
/// police = `generic_frightened_med` / `generic_shocked_med` / `shout_threaten_cop`.
pub fn abort_moment(reason: AbortReason) -> (DialogueMoment, VoiceCue) {
    match reason {
        AbortReason::Gunfire => (DialogueMoment::EmergencyGunfire, VoiceCue::PanicFlee),
        AbortReason::Police => (DialogueMoment::EmergencyPolice, VoiceCue::InCarPoliceWarn),
        AbortReason::PlayerLeftVehicle => (DialogueMoment::EmergencyPlayerLeft, VoiceCue::PanicFlee),
        AbortReason::PlayerArmed => (DialogueMoment::EmergencyPlayerArmed, VoiceCue::PanicFlee),
        AbortReason::PlayerInCombat => (DialogueMoment::Frightened, VoiceCue::PanicFlee),
        AbortReason::AbruptDrive | AbortReason::RecklessDriving => {
            (DialogueMoment::EmergencyAbruptDrive, VoiceCue::AbruptDriveShock)
        }
        AbortReason::VehicleDisabled | AbortReason::VehicleOverturned | AbortReason::VehicleTowed => {
            (DialogueMoment::EmergencyVehicleDisabled, VoiceCue::AbruptDriveShock)
        }
        AbortReason::Intruder => (DialogueMoment::EmergencyIntruder, VoiceCue::PanicFlee),
        AbortReason::Assaulted => (DialogueMoment::Assaulted, VoiceCue::PanicFlee),
        AbortReason::HostileAnimal => (DialogueMoment::EmergencyHostileAnimal, VoiceCue::PanicFlee),
    }
}

/// The protagonist swears after her when the danger is not his own doing.
pub fn abort_player_line(reason: AbortReason) -> Option<PlayerLine> {
    match reason {
        AbortReason::Gunfire
        | AbortReason::Police
        | AbortReason::VehicleDisabled
        | AbortReason::VehicleOverturned
        | AbortReason::VehicleTowed
        | AbortReason::Intruder
        | AbortReason::HostileAnimal => Some(PlayerLine::Danger),
        AbortReason::Assaulted
        | AbortReason::PlayerLeftVehicle
        | AbortReason::PlayerArmed
        | AbortReason::PlayerInCombat
        | AbortReason::AbruptDrive
        | AbortReason::RecklessDriving => None,
    }
}

/// `nice_car` / `nice_car_shout` are reserved to these tiers (never a `Standard` car).
pub fn is_upscale_vehicle(tier: VehicleTier) -> bool {
    matches!(tier, VehicleTier::Sport | VehicleTier::LuxuryVip)
}

/// Pack contexts of a line: `cue.pack_contexts`, except for moments that share a cue but have a
/// closer context in the banks. `upscale_car` (`is_upscale_vehicle`) unlocks the car compliments.
/// Contexts, then the files of a context, rotate without repeat in `VoicePack`.
pub fn pack_contexts_for(moment: DialogueMoment, cue: VoiceCue, upscale_car: bool) -> &'static [&'static str] {
    match moment {
        DialogueMoment::StreetNearby if upscale_car => &[
            "nice_car_shout",
            "solicit_generic",
            "generic_hi",
            "generic_hows_it_going",
            "chat_across_street_state",
        ],
        DialogueMoment::ApproachingCar if upscale_car => {
            &["nice_car", "generic_hi", "generic_hows_it_going"]
        }
        DialogueMoment::RegularAtWindow => &["hooker_offer_again", "generic_hows_it_going"],
        DialogueMoment::InCarOfferAgain => &["hooker_offer_again"],
        DialogueMoment::NpcRefused(RefusalReason::BadReputation | RefusalReason::InCombatOrArmed) => &[
            "generic_no",
            "generic_insult_med",
            "shout_insult",
            "generic_insult_high",
        ],
        DialogueMoment::NpcRefused(
            RefusalReason::Wanted
            | RefusalReason::VehicleOnFire
            | RefusalReason::VehicleOverturned
            | RefusalReason::VehicleInWater,
        ) => &["generic_no", "hooker_declined", "generic_shocked_med"],
        DialogueMoment::NpcRefused(RefusalReason::HadEnough) => &["generic_no", "hooker_declined"],
        DialogueMoment::NpcRefused(_) => &[
            "generic_no",
            "hooker_declined",
            "generic_whatever",
            "apology_no_trouble",
        ],
        DialogueMoment::WarnMenuIdle | DialogueMoment::WarnImpatient | DialogueMoment::PlayerWalkedOff => &["generic_whatever"],
        DialogueMoment::GiveUpImpatient => &["hooker_leaves_angry", "generic_whatever"],
        DialogueMoment::HadEnough => &["hooker_had_enough"],
        DialogueMoment::PostChatAnecdote => &["chat_state", "hooker_chat_solo"],
        DialogueMoment::PostChatReply(ChatTone::Sympathy) => &["chat_resp", "generic_thanks"],
        // Annoyed, not insulting: he only made a dry remark.
        DialogueMoment::PostChatReply(ChatTone::Sarcasm) => &["generic_whatever", "generic_curse_med"],
        DialogueMoment::PostChatFarewell => &["generic_bye"],
        DialogueMoment::PlayerIgnored | DialogueMoment::GiveUpMenuIdle => &["shout_ignored", "generic_whatever"],
        DialogueMoment::WarnRecklessDriving | DialogueMoment::LightBump => &["generic_shocked_med", "generic_curse_med"],
        DialogueMoment::EmergencyDodge => &["dodge"],
        // He only got out of the car: no weapon to beg about.
        DialogueMoment::EmergencyPlayerLeft if cue == VoiceCue::PanicFlee => &["generic_frightened_high"],
        // Nor has the intruder, as far as she knows.
        DialogueMoment::EmergencyIntruder => &["generic_frightened_high"],
        DialogueMoment::EmergencyPlayerArmed => &["generic_frightened_high", "gun_beg"],
        DialogueMoment::ShockingScene => &["generic_shocked_med"],
        DialogueMoment::EmergencyHostileAnimal | DialogueMoment::Frightened => {
            &["generic_frightened_high", "generic_shocked_high"]
        }
        DialogueMoment::EmergencyPolice => {
            &["generic_frightened_med", "generic_shocked_med", "shout_threaten_cop"]
        }
        DialogueMoment::PoliceTensionWarning => &["generic_frightened_med"],
        DialogueMoment::EmergencyPoliceReport => &["generic_frightened_med", "generic_shocked_med"],
        // Shots, but no weapon turned to her.
        DialogueMoment::EmergencyGunfire => &["generic_frightened_high", "generic_shocked_high"],
        DialogueMoment::ServedGoodbye => &["generic_bye", "generic_thanks"],
        DialogueMoment::PlayerInsistent => &[
            "provoke_generic",
            "provoke_following",
            "challenge_accepted_generic",
            "challenge_threaten",
            "call_cops_threat",
        ],
        DialogueMoment::BumpedOnFoot(0 | 1) => &["bump"],
        DialogueMoment::BumpedOnFoot(2) => &["generic_insult_med"],
        DialogueMoment::BumpedOnFoot(_) => &["provoke_bumped_into", "challenge_accepted_bumped_into"],
        DialogueMoment::Greeted(0) => &["generic_hi", "generic_hows_it_going"],
        DialogueMoment::Greeted(1) => &["chat_state"],
        DialogueMoment::Greeted(2) => &["chat_resp"],
        DialogueMoment::Greeted(3) => &["generic_bye"],
        DialogueMoment::Greeted(_) => &["generic_whatever"],
        DialogueMoment::Taunted(0) => &["generic_insult_med"],
        DialogueMoment::Taunted(1) => &["generic_insult_high"],
        DialogueMoment::Taunted(_) => &["provoke_generic", "generic_curse_med"],
        DialogueMoment::Loitering => &["see_weirdo"],
        DialogueMoment::Assaulted => &["generic_shocked_high", "generic_curse_high", "fight_run"],
        // From the cry bank paired with her voice (`voice_pack::CRY_BANKS`).
        DialogueMoment::Hurt { severe: false } => &["pain_medium_generic"],
        DialogueMoment::Hurt { severe: true } => &["pain_high_generic"],
        DialogueMoment::Dying => &["death_low_generic", "death_high_short", "death_gargle"],
        DialogueMoment::DisputeWon | DialogueMoment::AmbushWon => &["won_dispute"],
        DialogueMoment::AmbushJoin => &["fight"],
        DialogueMoment::AmbushFight => &["shout_threaten_ped", "generic_curse_high"],
        // `ped_rant` exists in one bank only: the others play `ped_rant_01`.
        DialogueMoment::StreetSoliloquy => &["ped_rant_01", "ped_rant"],
        DialogueMoment::DuoChatState => &["chat_state"],
        DialogueMoment::DuoChatResp => &["chat_resp"],
        DialogueMoment::StreetGunfire | DialogueMoment::StreetExplosion => {
            &["generic_shocked_high", "generic_frightened_high"]
        }
        DialogueMoment::PhoneTalk { conv, step } => {
            let conv = &PHONE_CONVS[usize::from(conv) % PHONE_CONVS.len()];
            std::slice::from_ref(&conv[usize::from(step.min(PHONE_OUTRO))])
        }
        DialogueMoment::PhoneIdle => &["looking_at_phone"],
        DialogueMoment::PhoneLoitering => &["see_weirdo_phone"],
        DialogueMoment::PhoneGunfire => &["phone_surprise_gunfire"],
        DialogueMoment::PhoneExplosion => &["phone_surprise_explosion"],
        _ => cue.pack_contexts(),
    }
}

/// Localized label of a player reply option shown on the native bottom-right prompt stack.
pub const fn chat_tone_label(tone: ChatTone, lang: GameLang) -> &'static str {
    match (tone, lang) {
        (ChatTone::Sympathy, GameLang::En) => "Sympathy",
        (ChatTone::Sympathy, GameLang::Fr) => "Sympathie",
        (ChatTone::Sympathy, GameLang::Es) => "Empatía",
        (ChatTone::Sympathy, GameLang::De) => "Mitgefühl",
        (ChatTone::Sympathy, GameLang::It) => "Empatia",
        (ChatTone::Sympathy, GameLang::Pt) => "Empatia",
        (ChatTone::Sympathy, GameLang::Pl) => "Współczucie",
        (ChatTone::Sympathy, GameLang::Ru) => "Сочувствие",
        (ChatTone::Sympathy, GameLang::Ja) => "共感",
        (ChatTone::Sympathy, GameLang::Ko) => "공감",
        (ChatTone::Sympathy, GameLang::ZhHans) => "同情",
        (ChatTone::Sympathy, GameLang::ZhHant) => "同情",
        (ChatTone::Sarcasm, GameLang::En) => "Sarcasm",
        (ChatTone::Sarcasm, GameLang::Fr) => "Sarcasme",
        (ChatTone::Sarcasm, GameLang::Es) => "Sarcasmo",
        (ChatTone::Sarcasm, GameLang::De) => "Sarkasmus",
        (ChatTone::Sarcasm, GameLang::It) => "Sarcasmo",
        (ChatTone::Sarcasm, GameLang::Pt) => "Sarcasmo",
        (ChatTone::Sarcasm, GameLang::Pl) => "Sarkazm",
        (ChatTone::Sarcasm, GameLang::Ru) => "Сарказм",
        (ChatTone::Sarcasm, GameLang::Ja) => "皮肉",
        (ChatTone::Sarcasm, GameLang::Ko) => "비꼬기",
        (ChatTone::Sarcasm, GameLang::ZhHans) => "讽刺",
        (ChatTone::Sarcasm, GameLang::ZhHant) => "諷刺",
    }
}

/// Manages per-encounter voice anti-spam cooldowns and the one-at-a-time exchanges.
#[derive(Default)]
pub struct DialogueDirector {
    line_counter: usize,
    voice_cooldown_secs: f32,
    in_car_chatter_cooldown_secs: f32,
    moans: MoanScheduler,
    exchange: Exchange,
    street: StreetBrain,
    /// The nearest woman the mod let go.
    released: StreetBrain,
    voice_pack: VoicePack,
    /// Active protagonist: ped and `true` for Lucia.
    player: (Entity, bool),
    /// Camera of this frame.
    listener: Listener,
    acoustics: Acoustics,
    /// One-shot warning flags when no game protagonist line is available (silence).
    silent_fallback_logged: [bool; 2],
    /// Police close while she is in the car: she keeps her head down and stays silent.
    police_hush: bool,
    /// Her single warning for the current police sighting was already played.
    police_warned: bool,
    /// She said her word of the end of this act.
    finished_said: bool,
    /// Player's car is `Sport` / `LuxuryVip` (car compliments allowed).
    upscale_car: bool,
    mix_log_secs: f32,
    /// Heard once more although she is dead.
    dying: Entity,
    /// Time left before anybody talks again after a cry.
    cry_hush_secs: f32,
    /// Who cried (forced urgent aborts for *other* NPCs are not silenced by her cry).
    cry_hush_ped: Entity,
    /// Each woman in danger, and the time left before she is calm again.
    scared: Vec<(Entity, f32)>,
    /// The woman of the current exchange.
    talking_to: Entity,
    pub lips: Lips,
}

/// She gets her breath back after a cry: same pace as her urgent reactions (`urgent_cooldown`).
const CRY_HUSH_SECS: f32 = 3.0;

/// Pace of the `voice mix` lines (`debug_log`).
const MIX_LOG_SECS: f32 = 0.5;

impl DialogueDirector {
    pub fn tick(&mut self, dt: f32) {
        self.voice_cooldown_secs = (self.voice_cooldown_secs - dt).max(0.0);
        self.in_car_chatter_cooldown_secs = (self.in_car_chatter_cooldown_secs - dt).max(0.0);
        self.cry_hush_secs = (self.cry_hush_secs - dt).max(0.0);
        if self.cry_hush_secs <= 0.0 {
            self.cry_hush_ped = Entity::NONE;
        }
        self.scared.retain_mut(|(_, left)| {
            *left -= dt;
            *left > 0.0
        });
        self.moans.tick(dt);
        self.street.tick(dt);
        self.released.tick(dt);
    }

    /// Something threatens `ped` this frame: her calm line is cut, the ones still to come are dropped, and she has no
    /// other for a while. The one rule for all her lines: `fits` before they are queued, `her_clip` when they start.
    pub fn frighten(&mut self, ped: Entity) {
        match self.scared.iter_mut().find(|(p, _)| *p == ped) {
            Some((_, left)) => *left = CALM_AFTER_SECS,
            None => self.scared.push((ped, CALM_AFTER_SECS)),
        }
        let (calm, cut_npc) = match self.exchange.speaking {
            Some(Speaking::Npc { ped: p, calm, .. }) => (calm && p == ped, p == ped),
            // His line to her too (both pack clip and native speech).
            Some(Speaking::PlayerClip { calm, .. } | Speaking::PlayerNative { calm, .. }) => (calm && self.talking_to == ped, false),
            _ => (false, false),
        };
        if calm {
            log_line(format_args!("calm line cut: danger"));
            self.voice_pack.stop();
            self.exchange.speaking = None;
        }
        let mut queue = std::mem::take(&mut self.exchange.queue);
        let dropped_opener = queue.iter().any(|t| matches!(t, Turn::Npc(p, DialogueMoment::DuoChatState, _) if *p == ped));
        queue.retain(|t| {
            if (calm && cut_npc || dropped_opener) && matches!(t, Turn::Npc(_, DialogueMoment::DuoChatResp, _)) {
                return false;
            }
            self.fits(t)
        });
        self.exchange.queue = queue;
    }

    /// She is the one who attacks: no longer afraid.
    pub fn embolden(&mut self, ped: Entity) {
        self.scared.retain(|(p, _)| *p != ped);
    }

    pub fn in_danger(&self, ped: Entity) -> bool {
        self.scared.iter().any(|(p, _)| *p == ped)
    }

    /// The contexts of a line that suit what she is going through.
    fn fitting(&self, ped: Entity, contexts: &'static [&'static str]) -> Vec<&'static str> {
        let danger = self.in_danger(ped);
        contexts.iter().copied().filter(|c| !danger || DANGER_CONTEXTS.contains(c)).collect()
    }

    fn fits(&self, turn: &Turn) -> bool {
        self.fits_for(turn, self.talking_to)
    }

    fn fits_for(&self, turn: &Turn, talking_to: Entity) -> bool {
        match *turn {
            Turn::Npc(ped, moment, cue) => !self.fitting(ped, pack_contexts_for(moment, cue, self.upscale_car)).is_empty(),
            Turn::Player(line) => !self.in_danger(talking_to) || !is_calm(line),
        }
    }

    /// Starts every clip of hers.
    fn her_clip(&mut self, ped: Entity, moment: &str, contexts: &'static [&'static str], mix: Mix) -> Option<Speaking> {
        let contexts = self.fitting(ped, contexts);
        let (ctx, left) = self.voice_pack.play_npc(ped, moment, &contexts, self.line_counter, mix)?;
        let calm = !DANGER_CONTEXTS.contains(&ctx.as_str());
        let phone = moment.starts_with("PhoneTalk");
        let dying = moment == "Dying";
        Some(Speaking::Npc { ped, left, calm, phone, dying, in_service_exit: false, wait_left: AUDIO_START_WAIT_SECS })
    }

    /// Advances the running exchange: the next turn starts once the previous speaker is done.
    pub fn tick_exchange(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        is_lucia: bool,
        listener: Listener,
        cfg: &Config,
        dt: f32,
    ) {
        self.player = (player_ped, is_lucia);
        self.listener = listener;
        self.acoustics.tick(cfg.acoustics, dt);
        self.voice_pack.set_debug_log(cfg.debug_log);
        // She dies or despawns in the middle of a line: silence at once.
        if let Some(Speaking::Npc { ped, dying, .. }) = self.exchange.speaking
            && !self.has_a_voice_for(rt, ped, dying)
        {
            self.stop_external_voice();
        }
        let speaker = self.exchange.speaker(player_ped);
        let mix = speaker.map(|ped| self.mix_of(rt, ped));
        self.voice_pack.refresh(mix);
        self.mix_log_secs -= dt;
        if cfg.debug_log
            && self.mix_log_secs <= 0.0
            && let Some(m) = mix
        {
            self.mix_log_secs = MIX_LOG_SECS;
            log_line(format_args!(
                "voice mix player={} gain={:.2} pan={:.2} muffled={} wall={:.2} dim={:.2} echo={:.2} dist={:.1}",
                speaker == Some(player_ped), m.gain, m.pan, m.muffled, m.wall, m.dim, m.echo_secs, m.air_m
            ));
        }
        let native = matches!(self.exchange.speaking, Some(Speaking::PlayerNative { .. }));
        let audio_started = self.voice_pack.has_started();
        self.exchange.tick(dt, native && rt.is_ambient_speech_playing(player_ped), audio_started);
        if !matches!(self.exchange.speaking, Some(Speaking::Npc { dying: true, .. }))
            && !self.exchange.queue.iter().any(|t| matches!(t, Turn::Npc(_, DialogueMoment::Dying, _)))
        {
            self.dying = Entity::NONE;
        }
        self.pump(rt, cfg);
        let speaker = self.exchange.speaker(player_ped);
        self.lips.tick(rt, cfg.lip_sync, self.voice_pack.heard().filter(|s| speaker == Some(s.ped)), dt);
    }

    /// The mod waits: the line she has begun goes on, without her lips.
    pub fn finish_line(&mut self, rt: &NativeRuntime, dt: f32) {
        self.cry_hush_secs = (self.cry_hush_secs - dt).max(0.0);
        if self.cry_hush_secs <= 0.0 {
            self.cry_hush_ped = Entity::NONE;
        }
        if let Some(Speaking::Npc { ped, dying, .. }) = self.exchange.speaking {
            if self.has_a_voice_for(rt, ped, dying) {
                self.voice_pack.refresh(Some(self.mix_of(rt, ped)));
                self.exchange.tick(dt, false, self.voice_pack.has_started());
                if !matches!(self.exchange.speaking, Some(Speaking::Npc { dying: true, .. })) {
                    self.dying = Entity::NONE;
                }
            } else {
                self.stop_external_voice();
            }
        }
    }

    /// The dead are silent, except for their single death cry.
    fn has_a_voice_for(&self, rt: &NativeRuntime, ped: Entity, allow_dying: bool) -> bool {
        rt.does_entity_exist(ped) && ((allow_dying && ped == self.dying) || !rt.is_entity_dead(ped))
    }

    /// How `ped` is heard now (an unreadable position counts as next to the camera).
    fn mix_of(&self, rt: &NativeRuntime, ped: Entity) -> Mix {
        let pos = rt.get_entity_coords(ped);
        let at = if pos.is_finite_valid() { pos } else { self.listener.pos };
        // The protagonist's voice stays as it is.
        if ped == self.player.0 { self.listener.mix(ped, at) } else { self.acoustics.through(rt, ped, at, &self.listener) }
    }

    /// Somebody speaks or still has to (the chat waits for it).
    pub fn is_talking(&self) -> bool {
        self.exchange.is_busy()
    }

    /// Nobody speaks, nor just did.
    pub fn is_quiet(&self) -> bool {
        !self.is_talking() && self.voice_cooldown_secs <= 0.0 && self.cry_hush_secs <= 0.0
    }

    /// Frees the voice of every NPC the mod no longer manages (once her last line is over).
    pub fn retain_npc_voices(&mut self, managed: impl Fn(Entity) -> bool) {
        let exchange = &self.exchange;
        self.voice_pack
            .retain_npc_banks(|ped| managed(ped) || exchange.involves(ped));
    }

    pub fn reset_session(&mut self) {
        self.moans.reset();
        self.police_hush = false;
        self.police_warned = false;
        self.finished_said = false;
        self.dying = Entity::NONE;
    }

    /// `true` once `maybe_in_service_vocal` played the `Exit` (`sex_finished`) clip for this act.
    pub fn finished_vocal_played(&self) -> bool {
        self.finished_said
    }

    /// Police nearby (or the player ducking) while she is in the car:
    /// one police warning, then silence (no chatter, no moans).
    pub fn set_police_hush(&mut self, on: bool) {
        self.police_hush = on;
        if !on {
            self.police_warned = false;
        }
    }

    /// `true` once per police sighting.
    pub fn take_police_warning(&mut self) -> bool {
        !std::mem::replace(&mut self.police_warned, true)
    }

    pub fn set_voice_pack(&mut self, mut pack: VoicePack) {
        self.stop_external_voice();
        pack.inherit_npc_state(&self.voice_pack);
        self.voice_pack = pack;
        self.silent_fallback_logged = [false; 2];
    }

    pub fn stop_external_voice(&mut self) {
        self.voice_pack.stop();
        self.moans.reset();
        self.exchange.clear();
        self.dying = Entity::NONE;
    }

    /// Tier of the player's car, for the car compliments (`nice_car*`, upscale only).
    pub fn set_vehicle_tier(&mut self, tier: VehicleTier) {
        self.upscale_car = is_upscale_vehicle(tier);
    }

    fn log_silent_fallback_once(&mut self, is_lucia: bool, source: PlayerVoiceSource) {
        let slot = usize::from(is_lucia);
        if !self.silent_fallback_logged[slot] {
            self.silent_fallback_logged[slot] = true;
            let who = if is_lucia { "Lucia" } else { "Jason" };
            log_line(format_args!(
                "player voice silent fallback for {who} (source={source:?}: no matching game line available)"
            ));
        }
    }

    /// Phase-paced vocals of the NPC during `InService`, from her own bank only. The protagonist has
    /// no line here: the game only has pleasure / effort sounds of him for this, which are banned.
    pub fn maybe_in_service_vocal(
        &mut self,
        rt: &NativeRuntime,
        player_ped: Entity,
        npc_ped: Entity,
        tier: ServiceTier,
        phase: AnimPhase,
        cfg: &Config,
    ) {
        let over = phase == AnimPhase::Exit;
        if !over {
            self.finished_said = false;
        }
        if self.police_hush
            || (over && self.finished_said)
            || self.moans.is_busy()
            || self.exchange.is_busy()
            || !cfg.external_voice_pack
            || !cfg.npc_moans_enabled
            || !self.has_a_voice_for(rt, npc_ped, false)
            || rt.is_ambient_speech_playing(player_ped)
            || !self.ensure_npc_voice(rt, npc_ped)
        {
            return;
        }
        self.line_counter = self.line_counter.wrapping_add(1);
        let contexts = npc_in_service_contexts(tier, phase, self.player.1);
        let mut clip = self.her_clip(npc_ped, "InService", contexts, self.mix_of(rt, npc_ped));
        if over && clip.is_some() {
            self.finished_said = true;
            if let Some(Speaking::Npc { in_service_exit, .. }) = &mut clip {
                *in_service_exit = true;
            }
        }
        let dur = if let Some(Speaking::Npc { left, .. }) = clip {
            // His next line waits for the end of this clip.
            self.talking_to = npc_ped;
            self.exchange.speaking = clip;
            Some(left)
        } else {
            None
        };
        self.moans
            .record_played(dur.unwrap_or(0.8), phase, tier, self.line_counter);
    }

    /// Locks `npc_ped` to one bank of the pool matching her model. `false`: no such bank (silence).
    fn ensure_npc_voice(&mut self, rt: &NativeRuntime, npc_ped: Entity) -> bool {
        let model = rt.get_entity_model_key(npc_ped);
        if model == 0 {
            // Model not readable this frame: her lock, if any, stays valid.
            return self.voice_pack.has_npc_bank(npc_ped);
        }
        let Some(pool) = voice_pool_for_model(model) else {
            log_once(
                model,
                format_args!("ERROR model {model:#x} is not in MODEL_VOICE_POOLS: she stays silent (no guessed voice)"),
            );
            return false;
        };
        self.voice_pack.assign_npc_bank(npc_ped, model, pool).is_some()
    }

    /// Plays a voice line on `npc_ped` from her own WAV bank only (never a native game voice).
    #[allow(clippy::too_many_arguments)]
    pub fn trigger(
        &mut self,
        rt: &NativeRuntime,
        npc_ped: Entity,
        moment: DialogueMoment,
        cue: VoiceCue,
        _tier: ZoneTier,
        _lang: GameLang,
        cfg: &Config,
        force_voice: bool,
    ) {
        self.say(rt, &[Turn::Npc(npc_ped, moment, cue)], cfg, force_voice);
    }

    /// Queues `turns` behind an ongoing `InService` `Exit` (`sex_finished`) clip instead of cutting it mid-word;
    /// otherwise behaves identically to forced `say`.
    pub fn say_after_exit(&mut self, rt: &NativeRuntime, turns: &[Turn], cfg: &Config) {
        if !matches!(self.exchange.speaking, Some(Speaking::Npc { in_service_exit: true, .. })) {
            self.say(rt, turns, cfg, true);
            return;
        }
        let target = turns
            .iter()
            .find_map(|t| if let Turn::Npc(ped, ..) = t { Some(*ped) } else { None })
            .unwrap_or(self.talking_to);
        let filtered: Vec<Turn> = turns
            .iter()
            .copied()
            .filter(|t| !self.hushed(t, true) && self.fits_for(t, target))
            .collect();
        if filtered.is_empty() || (turns.iter().any(|t| matches!(t, Turn::Npc(..))) && !filtered.iter().any(|t| matches!(t, Turn::Npc(..)))) {
            return;
        }
        self.talking_to = target;
        self.exchange.queue = filtered.into();
    }

    fn hushed(&self, turn: &Turn, force: bool) -> bool {
        if self.cry_hush_secs <= 0.0 {
            return false;
        }
        match *turn {
            Turn::Npc(ped, moment, _) if !moment.is_cry() => {
                !force || !self.cry_hush_ped.is_valid() || ped == self.cry_hush_ped
            }
            _ => false,
        }
    }

    /// Runs `turns` one after the other. A forced exchange replaces the pending turns; an optional
    /// one is dropped while somebody speaks or just did.
    pub fn say(&mut self, rt: &NativeRuntime, turns: &[Turn], cfg: &Config, force: bool) {
        if !force && (self.exchange.is_busy() || self.voice_cooldown_secs > 0.0) {
            return;
        }
        let had_npc = turns.iter().any(|t| matches!(t, Turn::Npc(..)));
        let target = turns
            .iter()
            .find_map(|t| if let Turn::Npc(ped, ..) = t { Some(*ped) } else { None })
            .unwrap_or(self.talking_to);
        let turns: Vec<Turn> = turns
            .iter()
            .copied()
            .filter(|t| !self.hushed(t, force) && self.fits_for(t, target))
            .collect();
        if turns.is_empty() || (had_npc && !turns.iter().any(|t| matches!(t, Turn::Npc(..)))) {
            return;
        }
        self.talking_to = target;
        if self.exchange.replace(&turns) {
            self.voice_pack.stop();
        }
        self.pump(rt, cfg);
    }

    /// Starts the next turns until one is heard (a silent turn never blocks the next one).
    fn pump(&mut self, rt: &NativeRuntime, cfg: &Config) {
        while let Some(turn) = self.exchange.next_turn() {
            self.line_counter = self.line_counter.wrapping_add(1);
            self.exchange.speaking = match turn {
                Turn::Npc(ped, moment, cue) => {
                    // She may have died or despawned while he was speaking; only `Dying` may play on a corpse.
                    let allow_dying = moment == DialogueMoment::Dying;
                    if cfg.external_voice_pack && self.has_a_voice_for(rt, ped, allow_dying) && self.ensure_npc_voice(rt, ped) {
                        self.play_npc_line(ped, moment, cue, self.mix_of(rt, ped))
                    } else {
                        None
                    }
                }
                Turn::Player(line) => self.start_player_line(rt, line, cfg),
            };
        }
    }

    /// Starts the protagonist's own game line; `None` when no allowed line exists.
    fn start_player_line(&mut self, rt: &NativeRuntime, line: PlayerLine, cfg: &Config) -> Option<Speaking> {
        let (player_ped, is_lucia) = self.player;
        let who = if is_lucia { "lucia" } else { "jason" };
        let contexts = player_line_contexts(is_lucia, line);
        let (ctx, speaking) = match cfg.player_voice_source {
            PlayerVoiceSource::Off => return None,
            PlayerVoiceSource::Native => {
                if rt.is_ambient_speech_playing(player_ped) {
                    // The game already makes him speak: that line takes this turn.
                    return Some(Speaking::PlayerNative { elapsed: 0.0, longest: 2.5, heard: true, calm: false });
                }
                let allowed =
                    filter_player_contexts(contexts, &cfg.player_voice_whitelist, &cfg.player_voice_blacklist);
                let rotated = rotate_contexts(&allowed, self.line_counter);
                let hit = rt.play_ped_ambient_speech_which(player_ped, &rotated);
                hit.map(|ctx| {
                    let longest = longest_native_line_secs(ctx, is_lucia);
                    (ctx.to_string(), Speaking::PlayerNative { elapsed: 0.0, longest, heard: false, calm: is_calm(line) })
                })
            }
            PlayerVoiceSource::Pack => self
                .voice_pack
                .play_player(
                    (player_ped, is_lucia),
                    &format!("{line:?}"),
                    contexts,
                    &cfg.player_voice_whitelist,
                    &cfg.player_voice_blacklist,
                    self.line_counter,
                    self.mix_of(rt, player_ped),
                )
                .map(|(ctx, left)| (ctx, Speaking::PlayerClip { left, calm: is_calm(line), wait_left: AUDIO_START_WAIT_SECS })),
        }
        .or_else(|| {
            self.log_silent_fallback_once(is_lucia, cfg.player_voice_source);
            None
        })?;
        if cfg.debug_log {
            log_line(format_args!(
                "voice play {who} moment={line:?} context={ctx} source={:?}",
                cfg.player_voice_source
            ));
        }
        Some(speaking)
    }

    /// Queues the line from `npc_ped`'s locked bank; `None` (silence) when
    /// the contexts are missing from her bank, the line is inaudible or the pack is empty.
    fn play_npc_line(
        &mut self,
        npc_ped: Entity,
        moment: DialogueMoment,
        cue: VoiceCue,
        mix: Mix,
    ) -> Option<Speaking> {
        let ctxs = pack_contexts_for(moment, cue, self.upscale_car);
        let clip = self.her_clip(npc_ped, &format!("{moment:?}"), ctxs, mix)?;
        self.voice_cooldown_secs = 2.6;
        if let Speaking::Npc { left, .. } = clip
            && moment.is_cry()
        {
            self.cry_hush_secs = left + CRY_HUSH_SECS;
            self.cry_hush_ped = npc_ped;
        }
        Some(clip)
    }

    /// What the nearest waiting NPC says on her own (callouts, phone, reactions to the player).
    pub fn tick_street_voice(
        &mut self,
        rt: &NativeRuntime,
        scene: &StreetScene,
        cfg: &Config,
        dt: f32,
    ) -> Option<DialogueMoment> {
        let busy = self.exchange.is_busy() || self.voice_cooldown_secs > 0.0 || self.cry_hush_secs > 0.0;
        self.street.take_over(&mut self.released, scene.ped);
        let scene = StreetScene { tense: self.in_danger(scene.ped), ..*scene };
        let (moment, urgent) = self.street.step(&scene, dt, busy)?;
        let turn = Turn::Npc(scene.ped, moment, VoiceCue::StreetFlirt);
        if self.hushed(&turn, urgent) {
            return None;
        }
        self.say(rt, &[turn], cfg, urgent);
        Some(moment)
    }

    /// Her cry as she runs away from her spot (nothing when she is too far to be heard, or when she
    /// already reacted to the same thing).
    pub fn street_panic(&mut self, rt: &NativeRuntime, ped: Entity, dist: f32, alarm: &Alarm, phone: PhonePose, cfg: &Config) {
        self.frighten(ped);
        if alarm.threatens() {
            let animal = alarm.danger() == Some(StreetDanger::HostileAnimal);
            let scene = StreetScene { ped, dist, phone, animal, ..Default::default() }.alarmed(alarm);
            if self.tick_street_voice(rt, &scene, cfg, 0.0).is_none()
                && !self.exchange.involves(ped)
                && dist <= STREET_EARSHOT_M
            {
                self.say(rt, &[Turn::Npc(ped, DialogueMoment::Frightened, VoiceCue::PanicFlee)], cfg, true);
            }
        } else if dist <= STREET_EARSHOT_M {
            self.say(rt, &[Turn::Npc(ped, DialogueMoment::Frightened, VoiceCue::PanicFlee)], cfg, true);
        }
        self.released.take_over(&mut self.street, ped);
        self.leave_street();
    }

    /// The nearest woman the mod let go: a blow, a weapon, a shot, a shove. Never over somebody else.
    pub fn tick_released_voice(&mut self, rt: &NativeRuntime, scene: &StreetScene, cfg: &Config, dt: f32) {
        if self.exchange.is_busy() && !self.exchange.involves(scene.ped) {
            return;
        }
        let busy = self.exchange.is_busy() || self.voice_cooldown_secs > 0.0 || self.cry_hush_secs > 0.0;
        self.released.take_over(&mut self.street, scene.ped);
        let scene = StreetScene { tense: self.in_danger(scene.ped), ..*scene };
        if let Some((moment, urgent)) = self.released.step(&scene, dt, busy) {
            self.say(rt, &[Turn::Npc(scene.ped, moment, VoiceCue::StreetFlirt)], cfg, urgent);
        }
    }

    /// She just died, let go by the mod or not. Never over somebody else.
    pub fn last_cry(&mut self, rt: &NativeRuntime, ped: Entity, cfg: &Config) {
        if self.exchange.is_busy() && !self.exchange.involves(ped) {
            return;
        }
        self.dying = ped;
        self.say(rt, &[Turn::Npc(ped, DialogueMoment::Dying, VoiceCue::PanicFlee)], cfg, true);
    }

    /// She leaves her waiting spot: her phone call and street grudges are over.
    pub fn leave_street(&mut self) {
        self.street.reset();
    }

    /// `true` while `ped` is actively in a phone conversation (`StreetBrain` call pending
    /// or currently speaking a `PhoneTalk` line, including the outro — never a foot greeting/taunt reply).
    pub fn street_on_phone_call(&self, ped: Entity) -> bool {
        (self.street.ped == ped && self.street.call.is_some())
            || matches!(self.exchange.speaking, Some(Speaking::Npc { ped: p, phone: true, .. }) if p == ped)
    }

    /// Immediately stops `ped`'s current voice line (e.g. her phone conversation when called) and drops
    /// any pending turns from her or an unfinished duo chat, without disturbing other speakers.
    pub fn stop_npc_line(&mut self, ped: Entity) {
        if matches!(self.exchange.speaking, Some(Speaking::Npc { ped: p, .. }) if p == ped) {
            self.voice_pack.stop();
            self.exchange.speaking = None;
        }
        self.exchange.queue.retain(|t| {
            !matches!(
                t,
                Turn::Npc(p, m, _)
                    if *p == ped || matches!(m, DialogueMoment::DuoChatState | DialogueMoment::DuoChatResp)
            )
        });
    }

    /// Starts a short two-turn street conversation (`chat_state` -> `chat_resp`) between two waiting NPCs
    /// standing together, only when the voice channel is idle and neither is in danger.
    pub fn duo_chat(&mut self, rt: &NativeRuntime, opener: Entity, responder: Entity, cfg: &Config) -> bool {
        if self.exchange.is_busy()
            || self.voice_cooldown_secs > 0.0
            || self.cry_hush_secs > 0.0
            || self.in_danger(opener)
            || self.in_danger(responder)
        {
            return false;
        }
        self.say(
            rt,
            &[
                Turn::Npc(opener, DialogueMoment::DuoChatState, VoiceCue::StreetFlirt),
                Turn::Npc(responder, DialogueMoment::DuoChatResp, VoiceCue::StreetFlirt),
            ],
            cfg,
            false,
        );
        self.exchange.is_busy()
    }

    pub fn maybe_in_car_chatter(
        &mut self,
        rt: &NativeRuntime,
        npc_ped: Entity,
        status: SeclusionStatus,
        tier: ZoneTier,
        lang: GameLang,
        cfg: &Config,
    ) {
        if self.in_car_chatter_cooldown_secs > 0.0 {
            return;
        }
        let (moment, cue) = match status {
            SeclusionStatus::PoliceNearby => {
                // Never consume her single warning while someone else holds the floor or cooldown is active.
                if self.exchange.is_busy() || self.voice_cooldown_secs > 0.0 || self.cry_hush_secs > 0.0 {
                    return;
                }
                if !self.take_police_warning() {
                    return;
                }
                self.in_car_chatter_cooldown_secs = 8.0;
                (DialogueMoment::InCarPoliceNearby, VoiceCue::InCarPoliceWarn)
            }
            SeclusionStatus::WitnessesNearby(_) => {
                if self.police_hush {
                    return;
                }
                self.in_car_chatter_cooldown_secs = 11.0;
                (DialogueMoment::InCarWitnesses, VoiceCue::SeclusionHint)
            }
            SeclusionStatus::OnMainRoad
            | SeclusionStatus::HeavyTraffic(_)
            | SeclusionStatus::RestrictedArea => {
                if self.police_hush {
                    return;
                }
                self.in_car_chatter_cooldown_secs = 14.0;
                (DialogueMoment::InCarOnRoad, VoiceCue::SeclusionHint)
            }
            // She makes her offer once he stops (`offer_now`).
            SeclusionStatus::Secluded => return,
        };
        self.trigger(rt, npc_ped, moment, cue, tier, lang, cfg, false);
    }
}

