// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Street trouble around an encounter: a mugger, sometimes two, who comes for the parked car.
//!
//! Low rent districts first. Never during a paid service: the timer stops meanwhile.

use crate::bootstrap::{Entity, NativeRuntime, Vec3};
use crate::dialogues::{DialogueMoment, STREET_EARSHOT_M};
use crate::log_line;
use crate::npc_spawn::{NpcSpawner, WindowSide, release_npc};
use crate::vehicle_interaction::{EncounterPhase, compute_window_door_offset};
use crate::walk::Walk;
use crate::zones::ZoneTier;

/// Adult men, each one in the ped definitions of the game (`metapeds.zmt`) with the same body.
const MUGGER_MODELS: [u64; 5] = [
    0xBE87_B459_DB32_5423, // a_m_y_aa_criminalinnercity_casual_mixed_low_00
    0x0ABF_9989_288B_26DF, // a_m_y_aa_criminalscammer_casual_mixed_low_00
    0xF469_F100_A0C9_9134, // a_m_x_aa_criminalcity_casual_mixed_mid_00
    0xBDA9_22EA_28C1_0A17, // a_m_x_aa_criminalcitycrime_casual_mixed_mid_00
    0xCFEB_96B3_0B15_0631, // a_m_x_aa_criminalrural_casual_mixed_mid_00
];
/// All five pull the player out of seat -1 and enter an empty seat 0,
/// but only `m01` and `m05` pull a civilian passenger out of seat 0 (seen in game).
const PASSENGER_JACKERS: [u64; 2] = [MUGGER_MODELS[0], MUGGER_MODELS[4]];
/// One ambush in this many is by two men.
const PAIR_ONE_IN: u64 = 4;
/// Weapon keys of the game (`joaat` of a `WEAPONSPEC_*` name): EDC knife, Duke 1922 pistol.
const KNIFE: u32 = 0xBB98_E9A9;
const PISTOL: u32 = 0x6370_1876;
/// Percent of the ambushes with a pistol, with a knife (else bare hands), and to take the car (else to beat him up).
const PISTOL_PCT: u64 = 20;
const KNIFE_PCT: u64 = 30;
const STEAL_PCT: u64 = 35;
/// Not at the wheel after this long, the thief fights.
const STEAL_SECS: f32 = 20.0;
/// From here he takes the wheel; his door blocked for so long, he gives the car up.
const AT_THE_DOOR_M: f32 = 1.25;
const BLOCKED_SECS: f32 = 1.0;
/// At the wheel, he waits for her to be out for so long.
const HER_EXIT_SECS: f32 = 4.0;
/// She stays in her seat for the second thief only while he is this close to the car (m).
const MATE_NEAR_M: f32 = 10.0;
/// The thief slides over to the other seat within so long, or leaves without his mate.
const SLIDE_SECS: f32 = 4.0;
/// To run round the car and sit down, each.
const OTHER_SIDE_SECS: f32 = 6.0;
/// Where the mate waits when her door is blocked: behind the car, on the driver's side.
const BEHIND: Vec3 = Vec3::new(-0.8, -4.0, 0.0);
/// Two men never start on the same spot (m).
const PAIR_GAP_M: f32 = 1.0;
/// How far behind the car they appear, and the second one when he finds no room there (m).
const BEHIND_M: f32 = 16.0;
const FARTHER_M: f32 = 21.0;
/// The mugger is an intruder for her once he has been at the car (m) for a moment (he comes running from behind), or when he hangs around it.
const THREAT_DIST_M: f32 = 3.0;
const NOTICE_SECS: f32 = 1.0;
const LURK_DIST_M: f32 = 6.0;
const LURK_SECS: f32 = 4.0;
/// Running from a car nobody drives, she takes it as soon as the game lets her react (seen in game): not before she is this far (m), or after so long.
const CLEAR_OF_CAR_M: f32 = 12.0;
const RUNS_SECS: f32 = 10.0;
/// Between two lines of the fight, his or hers.
const TALK_GAP_SECS: f32 = 5.0;
/// The player stays at the wheel and nobody can pull him out: they leave after this long.
const IDLE_SECS: f32 = 10.0;
/// The game's sound fades about 5 s after the player's death (measured once): no line starts later than this.
const LAST_WORD_SECS: f32 = 3.0;
/// The player has run away from her (m).
const FLED_M: f32 = 15.0;
const GIVE_UP_DIST_M: f32 = 60.0;
const GIVE_UP_SECS: f32 = 45.0;
/// Seconds after dismissing an active mugger during which residual `IS_PED_IN_COMBAT` on the player
/// (set by the mugger's attack) is still ignored so `InService` is not falsely aborted as `PlayerArmed`.
const POST_STOP_COMBAT_GRACE_SECS: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    Idle,
    Planned(f32),
    /// `cancelled`: the encounter ended first, the ped is released as soon as it exists.
    Creating { cancelled: bool },
    Active { secs: f32 },
}

/// Where the first man is with the car.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Theft {
    /// He does not want it.
    No,
    /// On his way to the driver's door, which has been blocked for so long.
    Comes(f32),
    /// He pulls the player out.
    TakesTheWheel,
    /// At the wheel for so long, she is still aboard.
    Waits(f32),
    /// Something blocks the door of his mate: he slides over (since when) and leaves him the wheel.
    SlidesOver(f32),
    /// The driver's door is blocked and nobody is at the wheel: he goes to the other door (since when),
    OtherSide(f32),
    /// gets in there,
    GetsInThere(f32),
    /// and slides to the wheel.
    ToTheWheel(f32),
    DrivesOff,
    /// He gave it up while inside: he fights once out.
    GetsOut,
    /// He fights.
    GivenUp,
}

/// Where the second man of a theft is with her seat.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mate {
    /// On his way to her door, which has been blocked for so long.
    Comes(f32),
    /// He pulls her out and sits down in her place.
    TakesHerSeat,
    /// The theft has failed while he was inside: he fights once out.
    GetsOut,
}

/// Who comes: one man, or two who do not look the same (`steals`: the second must pull her out).
fn draw_muggers(roll: u64, steals: bool) -> (u64, Option<u64>) {
    let n = MUGGER_MODELS.len() as u64;
    let first_idx = (roll >> 40) % n;
    let first = MUGGER_MODELS[first_idx as usize];
    let second = (roll >> 32).is_multiple_of(PAIR_ONE_IN).then(|| {
        if steals {
            let pick = PASSENGER_JACKERS[((roll >> 48) % PASSENGER_JACKERS.len() as u64) as usize];
            if pick == first {
                PASSENGER_JACKERS.iter().copied().find(|&m| m != first).unwrap()
            } else {
                pick
            }
        } else {
            MUGGER_MODELS[((first_idx + 1 + (roll >> 48) % (n - 1)) % n) as usize]
        }
    });
    (first, second)
}

/// What the first man has in hand (`None`: nothing), and whether he comes for the car. A second one is bare-handed: he pulls her out for a theft, else he fights.
fn draw_manner(roll: u64) -> (Option<u32>, bool) {
    let arm = (roll >> 8 & 0xFFF) % 100;
    let weapon = if arm < PISTOL_PCT { Some(PISTOL) } else if arm < PISTOL_PCT + KNIFE_PCT { Some(KNIFE) } else { None };
    (weapon, (roll >> 20 & 0xFFF) % 100 < STEAL_PCT)
}

/// Her line once the player is dead: it waits for the men to be silent.
pub struct LastWord {
    her: Entity,
    men: Vec<Entity>,
    left: f32,
}

impl LastWord {
    /// `Some(true)`: she says it now; `Some(false)`: too late, or she no longer can.
    pub fn tick(&mut self, rt: &NativeRuntime, dt: f32) -> Option<bool> {
        self.left -= dt;
        if self.left <= 0.0 || !rt.does_entity_exist(self.her) || rt.is_entity_dead(self.her) {
            return Some(false);
        }
        (!self.men.iter().any(|&ped| rt.is_any_speech_playing(ped))).then_some(true)
    }

    pub fn her(&self) -> Entity {
        self.her
    }
}

pub struct Ambush {
    stage: Stage,
    /// Drawn with the plan, for the first man; the weapon until it is in his hand.
    weapon: Option<u32>,
    theft: Theft,
    /// He pulls the player out only to beat him up: the car stays.
    beats: bool,
    thief: Entity,
    /// His way to the driver's door.
    walk: Walk,
    /// The second man of a theft, until he fights; his way to her door.
    mate: Entity,
    mate_does: Mate,
    mate_walk: Walk,
    car: Entity,
    /// She is in it.
    client: Entity,
    /// The client is with them, still in the car.
    accomplice: bool,
    /// The client once she is out to hit him too: among the muggers.
    her: Entity,
    she_fights: bool,
    /// The car is being stolen: she keeps her seat and leaves with him.
    she_rides: bool,
    /// That theft has failed: she leaves alone.
    she_runs: bool,
    /// Then she takes the wheel herself if it is free: since when, and whether she has been told to.
    she_slides: Option<(f32, bool)>,
    /// Her last line was the one of a winner; `None`: she has not spoken yet.
    she_won: Option<bool>,
    /// Time left before the next line.
    quiet_secs: f32,
    /// Drawn with the plan.
    models: (u64, Option<u64>),
    /// Created and not given back yet; the first of two waits for the second.
    muggers: Vec<Entity>,
    /// Model, place and heading of the second one, created after the first.
    second: Option<(u64, Vec3, f32)>,
    spawner: NpcSpawner,
    combat_grace_secs: f32,
    /// How long one has been within `LURK_DIST_M`.
    lurk_secs: f32,
    near_secs: f32,
    /// Women running away from a car, since when: they do not react to anything yet.
    runners: Vec<(Entity, Entity, f32)>,
    /// How long they have had nothing to do but wait for the player to get out.
    idle_secs: f32,
    /// Accomplice who took the wheel and drove off alone (`thief_drives` keeps her doors unlocked).
    solo_driver: Entity,
    /// Retry timer for re-issuing `task_leave_any_vehicle` if the same-frame re-seat dropped it.
    her_leave_retry: f32,
    /// Accomplices handed back by the ambush so `ModState` tracks their pain/death cries in `released`.
    dropped_accomplices: Vec<Entity>,
}

/// Odds of an ambush for one parked encounter, and of her taking his cash.
pub fn ambush_chance(base: f32, tier: ZoneTier) -> f32 {
    base * match tier {
        ZoneTier::LowTier => 1.0,
        ZoneTier::NightlifeMid => 0.5,
        ZoneTier::UpscaleVip => 0.0,
    }
}

/// Odds that she is with the mugger, once an ambush is planned.
pub fn accomplice_chance(base: f32, tier: ZoneTier) -> f32 {
    let factor = match tier {
        ZoneTier::LowTier => 1.4,
        ZoneTier::NightlifeMid => 0.6,
        ZoneTier::UpscaleVip => 0.0,
    };
    (base * factor).min(1.0)
}

impl Ambush {
    pub fn new() -> Self {
        Self {
            stage: Stage::Idle,
            weapon: None,
            theft: Theft::No,
            beats: false,
            thief: Entity::NONE,
            walk: Walk::default(),
            mate: Entity::NONE,
            mate_does: Mate::Comes(0.0),
            mate_walk: Walk::default(),
            car: Entity::NONE,
            client: Entity::NONE,
            accomplice: false,
            her: Entity::NONE,
            she_fights: false,
            she_rides: false,
            she_runs: false,
            she_slides: None,
            she_won: None,
            quiet_secs: 0.0,
            models: (MUGGER_MODELS[0], None),
            muggers: Vec::new(),
            second: None,
            spawner: NpcSpawner::new(),
            combat_grace_secs: 0.0,
            lurk_secs: 0.0,
            near_secs: 0.0,
            runners: Vec::new(),
            idle_secs: 0.0,
            solo_driver: Entity::NONE,
            her_leave_retry: 0.0,
            dropped_accomplices: Vec::new(),
        }
    }

    /// `roll` draws who comes and how; `accomplice`: the client is with them.
    pub fn plan(&mut self, delay_secs: f32, roll: u64, client: Entity, accomplice: bool) {
        if self.stage == Stage::Idle {
            self.stage = Stage::Planned(delay_secs);
            let (weapon, steals) = draw_manner(roll);
            self.models = draw_muggers(roll, steals);
            if steals && accomplice {
                // Her seat is the only one left.
                self.models.1 = None;
            }
            (self.weapon, self.beats) = (weapon, !steals);
            // Told to fight, he stands idle near a player who stays at the wheel (seen in game, with a pistol too).
            self.theft = Theft::Comes(0.0);
            (self.thief, self.walk) = (Entity::NONE, Walk::default());
            (self.mate, self.mate_does, self.mate_walk) = (Entity::NONE, Mate::Comes(0.0), Walk::default());
            (self.client, self.accomplice) = (client, accomplice);
            (self.she_rides, self.she_runs, self.she_slides) = (false, false, None);
            log_line(format_args!("ambush planned in {delay_secs:.0} s (muggers={})", 1 + usize::from(self.models.1.is_some())));
        }
    }

    /// The mugger is after the player.
    pub fn is_active(&self) -> bool {
        matches!(self.stage, Stage::Active { .. })
    }

    /// True while the mugger is attacking or just stopped so residual `IS_PED_IN_COMBAT` on the
    /// player is not misattributed to the client.
    pub fn suppresses_combat(&self) -> bool {
        self.is_active() || self.combat_grace_secs > 0.0
    }

    /// A man came to the driver's door of `veh`, and it is not over.
    pub fn wants(&self, veh: Entity) -> bool {
        self.is_active() && self.theft != Theft::No && self.car == veh
    }

    /// The thief is at the driver's door or at the wheel: an accomplice is one of them from now on.
    pub fn takes_the_wheel(&self) -> bool {
        self.is_active() && !self.beats && matches!(self.theft, Theft::TakesTheWheel | Theft::Waits(_) | Theft::SlidesOver(_))
    }

    /// The second thief is about to pull the client out: she stays in her seat for him.
    pub fn pulls_her_out(&self, rt: &NativeRuntime) -> bool {
        let on = match self.theft {
            Theft::Comes(_) | Theft::TakesTheWheel => true,
            Theft::Waits(secs) => secs < HER_EXIT_SECS,
            _ => false,
        };
        on && self.is_active()
            && self.has_mate()
            && !matches!(self.mate_does, Mate::GetsOut | Mate::Comes(BLOCKED_SECS..))
            && !self.she_is_with_them()
            && rt.get_entity_coords(self.mate).dist(rt.get_entity_coords(self.car)) <= MATE_NEAR_M
    }

    /// Her own door is blocked: she waits for the player's seat to be free, then leaves that way by herself. Not while a thief is getting into it.
    pub fn keeps_her_in(&self, rt: &NativeRuntime, player_ped: Entity, her: Entity) -> bool {
        self.is_active()
            && rt.is_passenger_door_blocked(her, self.car)
            && (rt.get_ped_in_vehicle_seat(self.car, -1) == player_ped || !self.beats && self.theft == Theft::TakesTheWheel)
    }

    /// She runs away once it is over, except in the car he drives off with: she would jump out of it.
    fn runner(&self, rt: &NativeRuntime) -> Entity {
        let rides = self.she_rides && self.theft == Theft::DrivesOff && self.thief_drives(rt, self.car) && !rt.is_entity_dead(self.thief);
        if rides && rt.is_ped_in_vehicle(self.her, self.car) { Entity::NONE } else { self.her }
    }

    fn has_mate(&self) -> bool {
        self.mate.is_valid() && self.muggers.contains(&self.mate)
    }

    fn she_is_with_them(&self) -> bool {
        self.accomplice || self.her().is_some()
    }

    /// The thief (or solo accomplice) is at its wheel, even after the game took them back.
    pub fn thief_drives(&self, rt: &NativeRuntime, veh: Entity) -> bool {
        let driver = rt.get_ped_in_vehicle_seat(veh, -1);
        self.car == veh
            && ((self.thief.is_valid() && driver == self.thief)
                || (self.solo_driver.is_valid() && driver == self.solo_driver))
    }

    /// Accomplices released by the ambush since the last drain (so their pain/death cries keep working).
    pub fn drain_dropped_accomplices(&mut self) -> Vec<Entity> {
        std::mem::take(&mut self.dropped_accomplices)
    }

    /// The client, still in the car, is with the man who has come.
    pub fn is_accomplice(&self) -> bool {
        self.accomplice && !matches!(self.stage, Stage::Planned(_) | Stage::Creating { .. })
    }

    /// The encounter is over, or she is an ordinary client again.
    pub fn no_accomplice(&mut self) {
        self.accomplice = false;
    }

    /// An accomplice stays aboard while the car is being stolen: no order to get out.
    fn keeps_her_seat(&self, rt: &NativeRuntime, her: Entity) -> bool {
        let in_car = rt.is_ped_in_any_vehicle(her) || rt.get_ped_in_vehicle_seat(self.car, 0) == her;
        self.is_active() && !self.beats && !self.theft_is_off() && self.client == her && in_car
    }

    fn theft_is_off(&self) -> bool {
        matches!(self.theft, Theft::No | Theft::GetsOut | Theft::GivenUp)
    }

    /// He is out of the car: she gets out and hits him too. For a theft, she keeps her seat as long as it goes on. She is one of the muggers from now on.
    pub fn join(&mut self, rt: &NativeRuntime, her: Entity) {
        self.accomplice = false;
        (self.her, self.she_fights) = (her, false);
        (self.she_rides, self.she_runs) = (self.keeps_her_seat(rt, her), false);
        (self.she_won, self.quiet_secs, self.she_slides) = (None, 0.0, None);
        self.her_leave_retry = 0.0;
        self.muggers.push(her);
        rt.set_blocking_non_temp_events(her, true);
        if !self.she_rides && (rt.is_ped_in_any_vehicle(her) || rt.get_ped_in_vehicle_seat(self.car, 0) == her) {
            rt.task_leave_any_vehicle(her, 0);
        }
        log_line(format_args!("ambush: she is with them (keeps her seat={})", self.she_rides));
    }

    /// The client, once she is one of them.
    pub fn her(&self) -> Option<Entity> {
        self.muggers.contains(&self.her).then_some(self.her)
    }

    /// What she says: as she gets out, now and then as she hits him, once when he is gone. `busy`: somebody
    /// speaks. Never over the men, whom the game makes speak.
    pub fn her_line(&mut self, rt: &NativeRuntime, player_ped: Entity, busy: bool, dt: f32) -> Option<(Entity, DialogueMoment)> {
        let her = self.her()?;
        // Seated, or out only to run off: nothing to say.
        if self.she_rides || self.she_runs || !self.she_fights && (self.takes_the_wheel() || self.theft == Theft::DrivesOff) {
            return None;
        }
        self.quiet_secs = (self.quiet_secs - dt).max(0.0);
        if self.a_man_speaks(rt) {
            if self.she_won.is_some() {
                self.quiet_secs = TALK_GAP_SECS;
            }
            return None;
        }
        if busy || self.quiet_secs > 0.0 {
            return None;
        }
        let won = rt.get_entity_coords(her).dist(rt.get_entity_coords(player_ped)) > FLED_M;
        let moment = match self.she_won {
            None => DialogueMoment::AmbushJoin,
            Some(true) if won => return None,
            _ if won => DialogueMoment::AmbushWon,
            _ if self.she_fights => DialogueMoment::AmbushFight,
            _ => return None,
        };
        (self.she_won, self.quiet_secs) = (Some(moment == DialogueMoment::AmbushWon), TALK_GAP_SECS);
        Some((her, moment))
    }

    fn a_man_speaks(&self, rt: &NativeRuntime) -> bool {
        self.muggers.iter().any(|&ped| ped != self.her && rt.is_any_speech_playing(ped))
    }

    /// The player has just died, the mod is about to stop: who says it, if she can be heard and has not won already.
    pub fn last_word(&self, rt: &NativeRuntime, player_ped: Entity) -> Option<LastWord> {
        let her = self.her().filter(|&her| {
            self.she_won == Some(false)
                && rt.does_entity_exist(her)
                && !rt.is_entity_dead(her)
                && rt.get_entity_coords(her).dist(rt.get_entity_coords(player_ped)) <= STREET_EARSHOT_M
        })?;
        Some(LastWord { her, men: self.muggers.iter().copied().filter(|&ped| ped != her).collect(), left: LAST_WORD_SECS })
    }

    /// What becomes of a mugger who has just been created: he attacks only the car still parked.
    fn attacks(cancelled: bool, phase: EncounterPhase) -> bool {
        !cancelled && matches!(phase, EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat)
    }

    /// She has just been told to run, and is the game's again: on foot, away from `car`.
    pub fn runs_from(&mut self, rt: &NativeRuntime, ped: Entity, car: Entity) {
        if rt.does_entity_exist(ped) && !rt.is_entity_dead(ped) && !rt.is_ped_in_any_vehicle(ped) && rt.does_entity_exist(car) {
            rt.set_blocking_non_temp_events(ped, true);
            self.runners.push((ped, car, 0.0));
        }
    }

    fn tick_runners(&mut self, rt: &NativeRuntime, dt: f32) {
        self.runners.retain_mut(|(ped, car, secs)| {
            if !rt.does_entity_exist(*ped) || rt.is_entity_dead(*ped) {
                return false;
            }
            *secs += dt;
            let near = rt.does_entity_exist(*car) && rt.get_entity_coords(*ped).dist(rt.get_entity_coords(*car)) < CLEAR_OF_CAR_M;
            let runs = near && *secs < RUNS_SECS;
            if !runs {
                rt.set_blocking_non_temp_events(*ped, false);
            }
            runs
        });
    }

    /// Advances the event, encounter or not (a mugger outlives it); `true` while he threatens the car.
    pub fn tick(&mut self, rt: &NativeRuntime, player_ped: Entity, veh: Entity, phase: EncounterPhase, dt: f32) -> bool {
        self.spawner.sweep_abandoned(rt);
        self.tick_runners(rt, dt);
        self.combat_grace_secs = (self.combat_grace_secs - dt).max(0.0);
        let in_service = phase == EncounterPhase::InService;
        if in_service && matches!(self.stage, Stage::Active { .. }) {
            self.accomplice = false;
            self.finish(rt, rt.get_entity_coords(player_ped));
        }
        match self.stage {
            Stage::Idle => {}
            Stage::Planned(left) => {
                let parked = matches!(phase, EncounterPhase::ServiceSelection | EncounterPhase::PostServiceChat);
                if !(parked || in_service) || !veh.is_valid() {
                    (self.stage, self.accomplice) = (Stage::Idle, false);
                } else if in_service {
                    // He comes once it is over.
                } else if left > dt {
                    self.stage = Stage::Planned(left - dt);
                } else {
                    let begun = self.begin(rt, veh);
                    self.accomplice &= begun;
                    self.stage = if begun { Stage::Creating { cancelled: false } } else { Stage::Idle };
                }
            }
            Stage::Creating { cancelled } => {
                // Latch cancellation as soon as he drives off or leaves parked phases so a later
                // parking spot cannot spawn muggers back at the old location.
                let cancelled = cancelled || !Self::attacks(false, phase) || (veh.is_valid() && veh != self.car);
                self.stage = Stage::Creating { cancelled };
                if let Some(out) = self.spawner.poll_plain(rt) {
                    self.created(rt, player_ped, out, Self::attacks(cancelled, phase));
                }
            }
            Stage::Active { secs } => {
                let player_pos = rt.get_entity_coords(player_ped);
                let runner = self.runner(rt);
                let her = self.her;
                let had_her = self.muggers.contains(&her);
                let mut nearest = f32::INFINITY;
                self.muggers.retain(|&ped| {
                    let gone = !rt.does_entity_exist(ped) || rt.is_entity_dead(ped) || secs > GIVE_UP_SECS;
                    let dist = if gone { f32::INFINITY } else { rt.get_entity_coords(ped).dist(player_pos) };
                    let stays = dist <= GIVE_UP_DIST_M;
                    if stays {
                        nearest = nearest.min(dist);
                    } else {
                        call_off(rt, ped, ped == runner, player_pos);
                    }
                    stays
                });
                if her.is_valid() && had_her && !self.muggers.contains(&her) {
                    if runner == her {
                        self.runs_from(rt, her, self.car);
                    }
                    self.dropped_accomplices.push(her);
                }
                // The thief dead or gone, nobody takes the car any more.
                let lost = self.theft != Theft::DrivesOff || self.she_rides && rt.is_entity_dead(self.thief);
                if self.thief.is_valid() && !self.muggers.contains(&self.thief) && self.theft != Theft::No && lost {
                    self.theft = Theft::GivenUp;
                }
                // She does not go on without them, except to take the car or finish stepping out of it.
                let takes_it = self.muggers.contains(&her)
                    && (self.she_slides.is_some()
                        || self.she_rides && self.theft_is_off()
                        || self.she_runs && rt.is_ped_in_any_vehicle(her));
                if !takes_it && self.muggers.iter().all(|&ped| ped == her) {
                    self.finish(rt, player_pos);
                    return self.accomplice;
                }
                self.drive_on(rt, player_ped, secs, dt);
                let waits = matches!(self.theft, Theft::No | Theft::GivenUp) && rt.get_ped_in_vehicle_seat(self.car, -1) == player_ped;
                self.idle_secs = if waits { self.idle_secs + dt } else { 0.0 };
                if self.idle_secs >= IDLE_SECS {
                    log_line(format_args!("ambush: he stays in the car, they leave"));
                    self.finish(rt, player_pos);
                    return self.accomplice;
                }
                self.stage = Stage::Active { secs: secs + dt };
                self.lurk_secs = if nearest <= LURK_DIST_M { self.lurk_secs + dt } else { 0.0 };
                self.near_secs = if nearest <= THREAT_DIST_M { self.near_secs + dt } else { 0.0 };
                return !self.accomplice && (self.near_secs >= NOTICE_SECS || self.lurk_secs >= LURK_SECS);
            }
        }
        false
    }

    /// The weapon comes out, the thief goes on, she starts to hit once she is out.
    fn drive_on(&mut self, rt: &NativeRuntime, player_ped: Entity, secs: f32, dt: f32) {
        let was_riding = self.she_rides;
        let was_sliding = self.she_slides.is_some();
        let first = self.muggers[0];
        if first != self.her && self.weapon.is_some_and(|w| rt.draw_weapon(first, w)) {
            self.weapon = None;
            log_line(format_args!("ambush: his weapon is out ({:?})", self.theft));
        }
        if self.muggers.contains(&self.thief) {
            self.steal(rt, player_ped, secs, dt);
        }
        if self.has_mate() {
            self.help(rt, player_ped, secs, dt);
        }
        if self.she_rides && self.theft_is_off() {
            log_line(format_args!("ambush: the theft is off, she leaves alone"));
            (self.she_rides, self.she_runs, self.she_slides) = (false, true, Some((0.0, false)));
        }
        if let Some((secs, told)) = self.she_slides
            && self.muggers.contains(&self.her)
        {
            self.take_it_alone(rt, player_ped, secs, told, dt);
        }
        if self.muggers.contains(&self.her) && !rt.is_ped_in_any_vehicle(self.her) {
            self.she_rides = false;
            self.her_leave_retry = 0.0;
            // The car is theirs: she has nothing left to do here.
            if self.theft == Theft::DrivesOff || self.she_runs || !self.she_fights && self.takes_the_wheel() {
                log_line(format_args!("ambush: she runs off"));
                self.muggers.retain(|&ped| ped != self.her);
                call_off(rt, self.her, true, rt.get_entity_coords(player_ped));
                self.runs_from(rt, self.her, self.car);
                self.dropped_accomplices.push(self.her);
                self.her = Entity::NONE;
            } else if !self.she_fights {
                self.she_fights = true;
                // Not on his side, he hit her too (seen in game).
                rt.take_side_of(self.her, first);
                rt.task_combat_ped(self.her, player_ped);
                log_line(format_args!("ambush: she hits him too"));
            }
        } else if !was_riding && !was_sliding && self.muggers.contains(&self.her) && !self.she_rides && self.she_slides.is_none() {
            // Re-issue exit if the same-frame cabin-scene re-seat swallowed `task_leave_any_vehicle`.
            self.her_leave_retry += dt;
            if self.her_leave_retry >= 0.35 {
                self.her_leave_retry = -0.65;
                rt.task_leave_any_vehicle(self.her, 0);
            }
        }
    }

    /// Without him: she slides to the wheel and drives off. Never towards someone who sits there, the order puts him out: on foot then.
    fn take_it_alone(&mut self, rt: &NativeRuntime, player_ped: Entity, secs: f32, told: bool, dt: f32) {
        let (her, car) = (self.her, self.car);
        let driver = rt.get_ped_in_vehicle_seat(car, -1);
        if driver == her {
            log_line(format_args!("ambush: she drives off alone"));
            self.solo_driver = her;
            rt.task_drive_away(her, car);
            self.muggers.retain(|&ped| ped != her);
            call_off(rt, her, false, rt.get_entity_coords(player_ped));
            self.dropped_accomplices.push(her);
            (self.her, self.she_slides) = (Entity::NONE, None);
            return;
        }
        // The thief may still be getting out.
        let leaving = driver == self.thief && !rt.is_entity_dead(driver);
        if secs < SLIDE_SECS && (leaving || !driver.is_valid()) && rt.is_ped_in_any_vehicle(her) && rt.is_vehicle_driveable(car) {
            if !leaving && !told {
                rt.task_change_seat(her, car);
            }
            self.she_slides = Some((secs + dt, told || !leaving));
            return;
        }
        self.she_slides = None;
        if rt.is_ped_in_any_vehicle(her) {
            log_line(format_args!("ambush: the wheel is not for her, she leaves on foot"));
            self.her_leave_retry = -0.65;
            rt.task_leave_any_vehicle(her, 0);
        }
    }

    /// One step of the theft: to the driver's door, in by that side only, and off once she is out. Else he fights.
    fn steal(&mut self, rt: &NativeRuntime, player_ped: Entity, secs: f32, dt: f32) {
        let (thief, car) = (self.thief, self.car);
        let drives = self.thief_drives(rt, car);
        let other_way = matches!(self.theft, Theft::OtherSide(_) | Theft::GetsInThere(_) | Theft::ToTheWheel(_));
        let coming = other_way || matches!(self.theft, Theft::Comes(_) | Theft::TakesTheWheel | Theft::Waits(_));
        if self.beats && coming && rt.get_ped_in_vehicle_seat(car, -1) != player_ped {
            self.give_up(rt, player_ped, "the player is out, he fights");
            return;
        }
        let active_car = coming || matches!(self.theft, Theft::DrivesOff | Theft::SlidesOver(_));
        if active_car && (!rt.does_entity_exist(car) || !rt.is_vehicle_driveable(car)) {
            if matches!(self.theft, Theft::DrivesOff | Theft::SlidesOver(_))
                && self.her.is_valid()
                && self.muggers.contains(&self.her)
                && rt.is_ped_in_any_vehicle(self.her)
            {
                self.she_rides = false;
                self.she_runs = true;
                self.her_leave_retry = -0.65;
                rt.task_leave_any_vehicle(self.her, 0);
            }
            self.give_up(rt, player_ped, "the car is gone");
            return;
        }
        match self.theft {
            Theft::No | Theft::GivenUp => {}
            Theft::DrivesOff | Theft::GetsOut => {
                if !rt.is_ped_in_any_vehicle(thief) {
                    self.give_up(rt, player_ped, "he is out of it");
                }
            }
            _ if coming && drives => {
                let waited = if let Theft::Waits(secs) = self.theft { secs + dt } else { 0.0 };
                // The two of them leave together, unless his mate is nowhere near; her exit takes longer when he has to pull her out.
                let mate_late = self.has_mate()
                    && rt.get_ped_in_vehicle_seat(car, 0) != self.mate
                    && rt.get_entity_coords(self.mate).dist(rt.get_entity_coords(car)) <= MATE_NEAR_M;
                let limit = if self.has_mate() { 2.0 * HER_EXIT_SECS } else { HER_EXIT_SECS };
                let aboard = self.she_is_aboard(rt);
                if !aboard && mate_late && rt.is_passenger_door_blocked(self.mate, car) {
                    log_line(format_args!("ambush: her door is blocked, he slides over and leaves his mate the wheel"));
                    rt.task_change_seat(thief, car);
                    self.theft = Theft::SlidesOver(0.0);
                } else if !aboard && (!mate_late || waited >= limit) {
                    log_line(format_args!("ambush: the car is stolen"));
                    rt.task_drive_away(thief, car);
                    self.theft = Theft::DrivesOff;
                } else if waited < limit {
                    self.theft = Theft::Waits(waited);
                } else {
                    self.give_up(rt, player_ped, "she is still aboard");
                }
            }
            Theft::SlidesOver(_) if self.has_mate() && rt.get_ped_in_vehicle_seat(car, 0) == thief => {
                // Each has the other's part now.
                (self.thief, self.mate) = (self.mate, thief);
                (self.theft, self.mate_does, self.walk) = (Theft::Comes(0.0), Mate::TakesHerSeat, Walk::default());
            }
            Theft::SlidesOver(secs) if drives => {
                if self.has_mate() && secs < SLIDE_SECS {
                    self.theft = Theft::SlidesOver(secs + dt);
                } else {
                    log_line(format_args!("ambush: the car is stolen"));
                    rt.task_drive_away(thief, car);
                    self.theft = Theft::DrivesOff;
                }
            }
            // Between the two seats.
            Theft::SlidesOver(secs) if secs < SLIDE_SECS && rt.is_ped_in_any_vehicle(thief) => self.theft = Theft::SlidesOver(secs + dt),
            Theft::Waits(_) | Theft::SlidesOver(_) => self.give_up(rt, player_ped, "he lost the wheel"),
            _ if secs > STEAL_SECS => self.give_up(rt, player_ped, "too long"),
            // He would put whoever sits there out through the blocked door.
            _ if other_way && rt.get_ped_in_vehicle_seat(car, -1).is_valid() => self.give_up(rt, player_ped, "someone took the wheel"),
            Theft::ToTheWheel(secs) if secs < SLIDE_SECS && rt.is_ped_in_any_vehicle(thief) => self.theft = Theft::ToTheWheel(secs + dt),
            Theft::ToTheWheel(_) => self.give_up(rt, player_ped, "he does not reach the wheel"),
            Theft::OtherSide(_) | Theft::GetsInThere(_) if rt.get_ped_in_vehicle_seat(car, 0) == thief => {
                rt.task_change_seat(thief, car);
                self.theft = Theft::ToTheWheel(0.0);
            }
            Theft::OtherSide(secs) | Theft::GetsInThere(secs) if secs >= OTHER_SIDE_SECS || rt.get_ped_in_vehicle_seat(car, 0).is_valid() => {
                self.give_up(rt, player_ped, "no way in by the other door");
            }
            Theft::GetsInThere(secs) => self.theft = Theft::GetsInThere(secs + dt),
            Theft::OtherSide(secs) => {
                self.theft = Theft::OtherSide(secs + dt);
                let off = compute_window_door_offset(rt, car, WindowSide::Right);
                let door = rt.get_offset_from_entity_in_world_coords(car, off);
                if rt.get_entity_coords(thief).dist_2d(door) > AT_THE_DOOR_M || on_the_left(rt, thief, car) {
                    crate::send(rt, thief, &mut self.walk, door, Some((car, off)), 3.0, dt);
                } else if !rt.is_passenger_door_blocked(thief, car) {
                    rt.task_take_front_passenger_seat(thief, car);
                    self.theft = Theft::GetsInThere(0.0);
                }
            }
            // Never through her.
            Theft::TakesTheWheel => {
                if !on_the_left(rt, thief, car) || rt.get_ped_in_vehicle_seat(car, 0) == thief {
                    self.give_up(rt, player_ped, "he is on her side");
                }
            }
            Theft::Comes(blocked) => {
                let off = compute_window_door_offset(rt, car, WindowSide::Left);
                let door = rt.get_offset_from_entity_in_world_coords(car, off);
                let away = rt.get_entity_coords(thief).dist_2d(door);
                let blocked = if rt.is_driver_door_blocked(thief, car) { blocked + dt } else { 0.0 };
                self.theft = Theft::Comes(blocked);
                // From afar, longer: a passing car is no obstacle, but with no way there he would not come any closer.
                let near = away <= LURK_DIST_M;
                let other_door = near && !self.beats && !rt.get_ped_in_vehicle_seat(car, -1).is_valid() && !rt.is_passenger_door_blocked(thief, car);
                if other_door && blocked >= BLOCKED_SECS && !self.she_is_aboard(rt) && !rt.get_ped_in_vehicle_seat(car, 0).is_valid() {
                    log_line(format_args!("ambush: the driver's door is blocked, he goes in by the other one"));
                    (self.theft, self.walk) = (Theft::OtherSide(0.0), Walk::default());
                } else if blocked >= if near && !other_door { BLOCKED_SECS } else { HER_EXIT_SECS } {
                    self.give_up(rt, player_ped, "the driver's door is blocked");
                } else if blocked == 0.0 && away <= AT_THE_DOOR_M && on_the_left(rt, thief, car) {
                    let seats: Vec<Entity> = (-1..rt.get_vehicle_max_passengers(car)).map(|s| rt.get_ped_in_vehicle_seat(car, s)).collect();
                    log_line(format_args!(
                        "ambush: at the driver's door, seats from -1={seats:?} (player={player_ped:?}, client={:?}, inside={}, attached={})",
                        self.client,
                        rt.is_ped_in_vehicle(self.client, car),
                        rt.is_entity_attached_to_entity(self.client, car)
                    ));
                    rt.task_take_the_wheel(thief, car);
                    self.theft = Theft::TakesTheWheel;
                } else {
                    crate::send(rt, thief, &mut self.walk, door, Some((car, off)), 3.0, dt);
                }
            }
        }
    }

    /// One step of the second thief: to her door, in by that side only, her pulled out. The theft over, he fights.
    fn help(&mut self, rt: &NativeRuntime, player_ped: Entity, secs: f32, dt: f32) {
        let (mate, car) = (self.mate, self.car);
        let seated = rt.get_ped_in_vehicle_seat(car, 0);
        let inside = rt.is_ped_in_any_vehicle(mate);
        if self.mate_does == Mate::GetsOut {
            if !inside {
                self.mate = Entity::NONE;
                rt.task_combat_ped(mate, player_ped);
            }
            return;
        }
        let failed = match self.theft {
            Theft::No | Theft::GivenUp | Theft::GetsOut => Some("the theft is off"),
            _ if !self.muggers.contains(&self.thief) => Some("he is alone"),
            _ if seated == mate => None,
            Theft::DrivesOff => Some("the car left without him"),
            _ if secs > STEAL_SECS => Some("too long"),
            // Never through the thief's side.
            _ if self.mate_does == Mate::TakesHerSeat && on_the_left(rt, mate, car) => Some("he is on the driver's side"),
            _ => None,
        };
        if let Some(why) = failed {
            return self.mate_fights(rt, player_ped, why);
        }
        let Mate::Comes(blocked) = self.mate_does else { return };
        // The thief goes in by that door first.
        if matches!(self.theft, Theft::OtherSide(_) | Theft::GetsInThere(_) | Theft::ToTheWheel(_)) {
            return;
        }
        let off = compute_window_door_offset(rt, car, WindowSide::Right);
        let door = rt.get_offset_from_entity_in_world_coords(car, off);
        let away = rt.get_entity_coords(mate).dist_2d(door);
        let blocked = if rt.is_passenger_door_blocked(mate, car) { blocked + dt } else { 0.0 };
        self.mate_does = Mate::Comes(blocked);
        // No way to her door: he would stand still where he is (seen in game). He waits behind the car until the thief leaves him the wheel.
        if blocked >= BLOCKED_SECS {
            let spot = rt.get_offset_from_entity_in_world_coords(car, BEHIND);
            if rt.get_entity_coords(mate).dist_2d(spot) > AT_THE_DOOR_M {
                crate::send(rt, mate, &mut self.mate_walk, spot, None, 3.0, dt);
            }
            return;
        }
        // An accomplice gets out by herself, and a scene lets go of the client first
        // (a ped seated normally also reports attached to the car, while a cabin scene frees seat 0).
        let ready = !seated.is_valid() && !rt.is_entity_attached_to_entity(self.client, car)
            || seated == self.client && !self.she_is_with_them();
        if away > AT_THE_DOOR_M || on_the_left(rt, mate, car) {
            crate::send(rt, mate, &mut self.mate_walk, door, Some((car, off)), 3.0, dt);
        } else if ready && blocked == 0.0 {
            log_line(format_args!("ambush: the second thief takes her seat (pulls her out={})", seated.is_valid()));
            rt.task_take_front_passenger_seat(mate, car);
            self.mate_does = Mate::TakesHerSeat;
        }
    }

    /// The second thief leaves her seat alone and fights, once out of the car.
    fn mate_fights(&mut self, rt: &NativeRuntime, player_ped: Entity, why: &str) {
        log_line(format_args!("ambush: the second thief fights: {why}"));
        if rt.is_ped_in_any_vehicle(self.mate) {
            rt.clear_ped_tasks(self.mate);
            rt.task_leave_any_vehicle(self.mate, 0);
            self.mate_does = Mate::GetsOut;
            return;
        }
        if self.mate_does == Mate::TakesHerSeat {
            // As for the thief: `CLEAR_PED_TASKS` may let him finish sitting down.
            rt.clear_ped_tasks_immediately(self.mate);
        } else {
            rt.clear_ped_tasks(self.mate);
        }
        rt.task_combat_ped(self.mate, player_ped);
        self.mate = Entity::NONE;
    }

    /// The client's seat is taken, or a scene still holds her to the car (the seat reads as free then).
    fn she_is_aboard(&self, rt: &NativeRuntime) -> bool {
        if self.she_rides {
            // She leaves with him.
            return false;
        }
        let seated = rt.get_ped_in_vehicle_seat(self.car, 0);
        seated.is_valid() && seated != self.mate
            || rt.is_ped_in_vehicle(self.client, self.car)
            || rt.is_entity_attached_to_entity(self.client, self.car)
    }

    /// He leaves the car alone and fights, once out of it.
    fn give_up(&mut self, rt: &NativeRuntime, player_ped: Entity, why: &str) {
        log_line(format_args!("ambush: the thief gives the car up: {why}"));
        let in_car = rt.is_ped_in_any_vehicle(self.thief);
        if self.beats && self.theft == Theft::TakesTheWheel && !in_car {
            // `CLEAR_PED_TASKS` lets an active `TASK_ENTER_VEHICLE` jacking finish seating him at the wheel.
            rt.clear_ped_tasks_immediately(self.thief);
        } else {
            rt.clear_ped_tasks(self.thief);
        }
        self.theft = if in_car {
            rt.task_leave_any_vehicle(self.thief, 0);
            Theft::GetsOut
        } else {
            rt.task_combat_ped(self.thief, player_ped);
            Theft::GivenUp
        };
    }

    /// A man has just been created, or could not be: next one, attack, or nothing.
    fn created(&mut self, rt: &NativeRuntime, player_ped: Entity, out: Result<Entity, &'static str>, attacks: bool) {
        match out {
            Ok(ped) => self.muggers.push(ped),
            // The other one comes alone.
            Err(why) => log_line(format_args!("ambush: a mugger is missing: {why}")),
        }
        let second = self.second.take();
        if !attacks {
            log_line(format_args!("ambush: the encounter is over"));
            let player_pos = rt.get_entity_coords(player_ped);
            for ped in self.muggers.drain(..) {
                release_npc(rt, ped, true, player_pos);
            }
        } else if second.is_some_and(|(model, spot, heading)| self.spawner.begin_plain(rt, model, spot, heading)) {
            return;
        }
        // The first one may have died while the second was being made.
        self.muggers.retain(|&ped| {
            let alive = rt.does_entity_exist(ped) && !rt.is_entity_dead(ped);
            if !alive {
                release_npc(rt, ped, false, rt.get_entity_coords(player_ped));
            }
            alive
        });
        if self.theft != Theft::No {
            self.thief = self.muggers.first().copied().unwrap_or(Entity::NONE);
            self.mate = self.muggers.get(1).copied().filter(|_| !self.beats).unwrap_or(Entity::NONE);
        }
        for &ped in &self.muggers {
            rt.set_blocking_non_temp_events(ped, true);
            // Two men of different models: neither hits the other.
            if ped != self.muggers[0] {
                rt.take_side_of(ped, self.muggers[0]);
            }
            if ped != self.thief && ped != self.mate {
                rt.task_combat_ped(ped, player_ped);
            }
        }
        if let (Some(weapon), Some(&first)) = (self.weapon, self.muggers.first()) {
            self.spawner.give_weapon(rt, first, weapon);
        }
        self.stage = if self.muggers.is_empty() {
            log_line(format_args!("ambush cancelled"));
            self.accomplice = false;
            Stage::Idle
        } else {
            log_line(format_args!(
                "ambush: mugger attacks (muggers={}, weapon={:?}, steals={}, accomplice={})",
                self.muggers.len(), self.weapon, self.theft != Theft::No && !self.beats, self.accomplice
            ));
            (self.lurk_secs, self.near_secs, self.idle_secs) = (0.0, 0.0, 0.0);
            Stage::Active { secs: 0.0 }
        };
    }

    fn begin(&mut self, rt: &NativeRuntime, veh: Entity) -> bool {
        self.car = veh;
        if self.theft != Theft::No && rt.is_driver_door_blocked(rt.player_ped_id(), veh) {
            log_line(format_args!("ambush: the driver's door is blocked, he comes to fight"));
            self.theft = Theft::No;
        }
        // A thief comes from the driver's side.
        let side = if self.theft == Theft::No { 1.0 } else { -1.0 };
        let Some((spot, heading)) = [3.0, 1.0].iter().find_map(|right| place_behind(rt, veh, side * right, BEHIND_M)) else { return false };
        // The game often gives both the same spot: the second one then comes from farther. No room for two: he comes alone.
        self.second = self.models.1.and_then(|model| {
            let apart = |&(right, back): &(f32, f32)| place_behind(rt, veh, right, back).filter(|(at, _)| at.dist(spot) >= PAIR_GAP_M);
            [(1.0, BEHIND_M), (3.0, BEHIND_M), (1.0, FARTHER_M), (3.0, FARTHER_M)].iter().find_map(apart).map(|(at, heading)| (model, at, heading))
        });
        self.spawner.begin_plain(rt, self.models.0, spot, heading)
    }

    /// Internal completion when the ambush ends during live gameplay (keeps `runners` tracked by `tick_runners`).
    fn finish(&mut self, rt: &NativeRuntime, player_pos: Vec3) {
        self.stop_inner(rt, player_pos, false);
    }

    /// Hands the muggers back to the game on teardown/suspend, also releasing any tracked `runners` immediately.
    pub fn stop(&mut self, rt: &NativeRuntime, player_pos: Vec3) {
        self.stop_inner(rt, player_pos, true);
    }

    fn stop_inner(&mut self, rt: &NativeRuntime, player_pos: Vec3, drain_runners: bool) {
        self.spawner.sweep_abandoned(rt);
        self.second = None;
        if drain_runners {
            for (ped, ..) in self.runners.drain(..) {
                if rt.does_entity_exist(ped) {
                    rt.set_blocking_non_temp_events(ped, false);
                }
            }
        }
        let runner = self.runner(rt);
        let player = rt.player_ped_id();
        let player_dead = player.is_valid() && rt.is_entity_dead(player);
        let had_her = self.her.is_valid() && self.muggers.contains(&self.her);
        for ped in std::mem::take(&mut self.muggers) {
            let flees = ped == runner && !player_dead;
            call_off(rt, ped, flees, player_pos);
            if !drain_runners && flees {
                self.runs_from(rt, ped, self.car);
            }
        }
        if had_her {
            self.dropped_accomplices.push(self.her);
        }
        self.her = Entity::NONE;
        match self.stage {
            Stage::Active { .. } => {
                self.stage = Stage::Idle;
                self.combat_grace_secs = POST_STOP_COMBAT_GRACE_SECS;
            }
            Stage::Creating { .. } => {
                self.stage = match self.spawner.poll_plain(rt) {
                    None => Stage::Creating { cancelled: true },
                    Some(out) => {
                        if let Ok(ped) = out {
                            release_npc(rt, ped, true, player_pos);
                        }
                        Stage::Idle
                    }
                };
            }
            _ => self.stage = Stage::Idle,
        }
    }
}

/// `ped` is on the driver's side of `veh`.
fn on_the_left(rt: &NativeRuntime, ped: Entity, veh: Entity) -> bool {
    let (at, car, heading) = (rt.get_entity_coords(ped), rt.get_entity_coords(veh), rt.get_entity_heading(veh));
    (at.x - car.x) * heading.cos() + (at.y - car.y) * heading.sin() < 0.0
}

/// `back` m behind the car, `right` of its middle, on a walkable spot the player did not just see appear; facing the car.
fn place_behind(rt: &NativeRuntime, veh: Entity, right: f32, back: f32) -> Option<(Vec3, f32)> {
    let car = rt.get_entity_coords(veh);
    let behind = rt.get_offset_from_entity_in_world_coords(veh, Vec3::new(right, -back, 0.5));
    let spot = rt.get_safe_coord_for_ped(behind, false)?;
    let dist = spot.dist(car);
    if !(8.0..=30.0).contains(&dist) || (spot.z - car.z).abs() > 3.0 {
        return None;
    }
    if rt.is_sphere_visible(Vec3::new(spot.x, spot.y, spot.z + 1.0), 1.0) == Some(true) {
        return None;
    }
    // Behind a wall he would never get to the car (seen in game).
    if rt.ray_meets_map(Vec3::new(car.x, car.y, car.z + 0.7), Vec3::new(spot.x, spot.y, spot.z + 1.0)) == Some(true) {
        return None;
    }
    // Heading 0 = north (+y), counter-clockwise, radians.
    Some((spot, (-(car.x - spot.x)).atan2(car.y - spot.y)))
}

/// He gives up, and is the game's again. `flees`: she runs away. At the wheel he drives on.
fn call_off(rt: &NativeRuntime, ped: Entity, flees: bool, player_pos: Vec3) {
    if rt.does_entity_exist(ped) && !rt.is_entity_dead(ped) && (flees || !rt.is_ped_in_any_vehicle(ped)) {
        rt.clear_ped_tasks(ped);
        rt.take_own_side(ped);
        if flees {
            rt.task_flee_ped(ped, rt.player_ped_id(), true);
        } else {
            rt.task_wander_standard(ped);
        }
    }
    release_npc(rt, ped, false, player_pos);
}

