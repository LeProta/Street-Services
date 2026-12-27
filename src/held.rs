// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! What her waiting pose puts in her hands (phone, cigarette, blunt, drink) and how she gets rid of it.
//! Measured in game: the immediate exit drops the drink on the ground and makes
//! the rest vanish; the exits below leave it in her hand, where it would stay for the whole walk.

use crate::bootstrap::{Entity, NativeRuntime, Vec3, native_id};
use crate::npc_spawn::LEAN_PHONE;

/// `joaat("PrimaryItem")`: phone, cigarette or blunt.
const PRIMARY_ITEM: u32 = 0x7E66_5C89;
/// `joaat("PrimaryCarriable")`: drink.
const PRIMARY_CARRIABLE: u32 = 0x3299_9DA3;

const PHONE: u32 = 0xA987_83F1;
const SELFIE: u32 = 0x966B_6182;
const DRINK_PHONE: u32 = 0xF65E_45FB;
const SMOKE: u32 = 0x53C5_566F;
const BLUNT: u32 = 0xE6A2_2895;

/// Out of her pose for this long before she puts it away: earlier, the game ignores the order.
const FREE_SECS: f32 = 0.8;
/// The gesture takes 0.7 s; past this, what is still in her hand is removed.
const GESTURE_SECS: f32 = 2.5;
const GIVE_UP_SECS: f32 = 12.0;

const NEEDED: [u64; 7] = [
    native_id::SET_PED_SHOULD_PLAY_QUICK_SCENARIO_EXIT,
    native_id::SET_PED_SHOULD_PLAY_FLEE_SCENARIO_EXIT,
    native_id::IS_PED_USING_ANY_SCENARIO,
    native_id::GET_PED_REGISTER_PROP,
    native_id::IS_ENTITY_ATTACHED_TO_ENTITY,
    native_id::SET_ENTITY_AS_MISSION_ENTITY,
    native_id::DELETE_ENTITY,
];

/// Seconds to wait for the ped to exit her waiting scenario before calling `START_PED_PHONE`.
const PHONE_EXIT_TIMEOUT_SECS: f32 = 4.0;
/// Seconds allowed for the put-away gesture after `STOP_PED_PHONE` before resuming her waiting pose.
const PHONE_PUT_AWAY_SECS: f32 = 1.5;
/// Mode passed to `START_PED_PHONE` (`0x2EFD_EBB5_CEDC_5AA1`) during a phone conversation.
/// Verified visually in-game: 0 = texting, 1 = landscape, 2 = selfie, 3 = filming, 4 = call at ear.
pub const PHONE_CALL_MODE: u64 = 4;

/// Lifecycle of the phone-call task (`START_PED_PHONE` / `STOP_PED_PHONE`) while a waiting NPC talks on the phone.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PhoneCall {
    #[default]
    None,
    /// Leaving her waiting scenario first (`START_PED_PHONE` only took effect after exiting).
    Starting { wait_secs: f32, props: [Entity; 2] },
    /// Phone-call task active; keeps holding the phone until the call and its outro line finish.
    Active { props: [Entity; 2] },
    /// `STOP_PED_PHONE` issued; waiting for the put-away gesture before her waiting pose resumes.
    PuttingAway { secs: f32, props: [Entity; 2] },
}

impl PhoneCall {
    /// Extracts any scenario prop handles captured before exiting the waiting pose and resets to `None`.
    pub fn take_props(&mut self) -> [Entity; 2] {
        match std::mem::take(self) {
            Self::None => [Entity::NONE; 2],
            Self::Starting { props, .. } | Self::Active { props } | Self::PuttingAway { props, .. } => props,
        }
    }
}

/// Starts the phone-call animation for `ped` when she begins a phone conversation (`PhoneTalk`).
/// Only for the free-standing `PHONE` pose (`0xA987_83F1`): `LEAN_PHONE` stays naturally against its wall
/// instead of peeling off and leaning back between calls, and `DRINK_PHONE` keeps both registers intact so
/// the drink is never orphaned when she is hailed later.
pub fn begin_phone_call(
    rt: &NativeRuntime,
    state: &mut PhoneCall,
    scenario: u32,
    ped: Entity,
    player_pos: Vec3,
) {
    if scenario != PHONE
        || !matches!(state, PhoneCall::None)
        || !rt.has_native(native_id::START_PED_PHONE)
        || !rt.has_native(native_id::STOP_PED_PHONE)
    {
        return;
    }
    // Capture prop handles before exiting the scenario (registers empty out once she leaves it).
    let props = read(rt, ped);
    if rt.is_ped_in_scenario(ped) {
        leave_pose(rt, ped, scenario, player_pos);
        *state = PhoneCall::Starting { wait_secs: 0.0, props };
    } else {
        rt.start_ped_phone(ped, PHONE_CALL_MODE);
        *state = PhoneCall::Active { props };
    }
}

/// Advances one waiting NPC's phone-call animation state machine.
/// `keep_holding`: `true` while her conversation is still ongoing or her outro line is still playing.
/// `interrupted`: `true` if she is dead, fleeing, intimidated or gone (game takes over without `STOP_PED_PHONE`).
pub fn tick_phone_call(
    rt: &NativeRuntime,
    state: &mut PhoneCall,
    ped: Entity,
    keep_holding: bool,
    interrupted: bool,
    dt: f32,
) {
    match *state {
        PhoneCall::None => {}
        PhoneCall::Starting { mut wait_secs, props } => {
            if interrupted {
                *state = PhoneCall::None;
            } else if !keep_holding {
                if !rt.is_ped_in_scenario(ped) {
                    rt.put_ped_phone_away(ped);
                    *state = PhoneCall::PuttingAway { secs: 0.0, props };
                } else {
                    wait_secs += dt;
                    if wait_secs >= PHONE_EXIT_TIMEOUT_SECS {
                        remove(rt, ped, &props);
                        *state = PhoneCall::None;
                    } else {
                        *state = PhoneCall::Starting { wait_secs, props };
                    }
                }
            } else if !rt.is_ped_in_scenario(ped) {
                rt.start_ped_phone(ped, PHONE_CALL_MODE);
                *state = PhoneCall::Active { props };
            } else {
                wait_secs += dt;
                if wait_secs >= PHONE_EXIT_TIMEOUT_SECS {
                    *state = PhoneCall::None;
                } else {
                    *state = PhoneCall::Starting { wait_secs, props };
                }
            }
        }
        PhoneCall::Active { props } => {
            if interrupted {
                *state = PhoneCall::None;
            } else if !keep_holding {
                rt.put_ped_phone_away(ped);
                *state = PhoneCall::PuttingAway { secs: 0.0, props };
            }
        }
        PhoneCall::PuttingAway { mut secs, props } => {
            if interrupted {
                *state = PhoneCall::None;
            } else {
                secs += dt;
                if secs >= PHONE_PUT_AWAY_SECS {
                    remove(rt, ped, &props);
                    *state = PhoneCall::None;
                } else {
                    *state = PhoneCall::PuttingAway { secs, props };
                }
            }
        }
    }
}

/// Called by the player, she left her pose with something in her hands.
pub struct Held {
    ped: Entity,
    phone: bool,
    /// Her `PRIMARY_ITEM` and `PRIMARY_CARRIABLE`, read in the pose: the registers are empty once she has left it.
    props: [Entity; 2],
    secs: f32,
    /// Seconds out of her pose.
    free_secs: f32,
    /// Seconds since she was told to put it away.
    asked_secs: Option<f32>,
}

/// Makes her leave her pose at once, calmly: nothing falls, what she holds stays in her hand. `false` when this
/// pose gives her nothing to hold.
pub fn leave_pose(rt: &NativeRuntime, ped: Entity, scenario: u32, player_pos: Vec3) -> bool {
    let holds = holds(scenario) && NEEDED.iter().all(|&id| rt.has_native(id));
    if !holds {
        // Without it her waiting loop plays out first: 3.5-18 s before she walks (17 runs).
        rt.set_ped_should_play_immediate_scenario_exit(ped);
    } else if matches!(scenario, PHONE | BLUNT) {
        rt.set_ped_should_play_quick_scenario_exit(ped, player_pos);
    } else {
        // No quick exit for these, or not always: the prop would vanish at once.
        rt.set_ped_should_play_flee_scenario_exit(ped, player_pos);
    }
    rt.clear_ped_tasks(ped);
    holds
}

/// Same as [`answer_call`], inheriting prop handles captured earlier (e.g. before a `PhoneCall` exited her pose).
pub fn answer_call_with_saved(
    rt: &NativeRuntime,
    list: &mut Vec<Held>,
    ped: Entity,
    scenario: u32,
    player_pos: Vec3,
    saved: [Entity; 2],
) {
    let live = read(rt, ped);
    let props = [
        if live[0].is_valid() { live[0] } else { saved[0] },
        if live[1].is_valid() { live[1] } else { saved[1] },
    ];
    if leave_pose(rt, ped, scenario, player_pos) {
        list.retain(|h| h.ped != ped);
        let phone = !matches!(scenario, SMOKE | BLUNT);
        list.push(Held { ped, phone, props, secs: 0.0, free_secs: 0.0, asked_secs: None });
    }
}

pub fn holds(scenario: u32) -> bool {
    matches!(scenario, PHONE | SELFIE | DRINK_PHONE | SMOKE | BLUNT | LEAN_PHONE)
}

/// The pose she takes back in front of the player: a phone comes out of her pocket, a drink out of nowhere.
pub fn resumed_pose(scenario: u32) -> u32 {
    if scenario == DRINK_PHONE { PHONE } else { scenario }
}

/// Before she takes a pose again: her hands are empty.
pub fn finish(rt: &NativeRuntime, list: &mut Vec<Held>, ped: Entity) {
    list.retain(|h| {
        if h.ped == ped {
            remove(rt, ped, &h.props);
        }
        h.ped != ped
    });
}

pub fn tick(rt: &NativeRuntime, list: &mut Vec<Held>, dt: f32) {
    list.retain_mut(|h| {
        h.secs += dt;
        // Once she runs or is dead, the game alone decides what becomes of it.
        if h.secs > GIVE_UP_SECS || !rt.does_entity_exist(h.ped) || rt.is_entity_dead(h.ped) || rt.is_ped_fleeing(h.ped) {
            return false;
        }
        if let Some(t) = h.asked_secs.as_mut() {
            *t += dt;
            let done = *t >= GESTURE_SECS;
            if done {
                remove(rt, h.ped, &h.props);
            }
            return !done;
        }
        h.free_secs = if rt.is_ped_in_scenario(h.ped) { 0.0 } else { h.free_secs + dt };
        if h.free_secs >= FREE_SECS {
            h.asked_secs = Some(0.0);
            if h.phone {
                rt.put_ped_phone_away(h.ped);
                remove(rt, h.ped, &h.props[1..]);
            } else {
                remove(rt, h.ped, &h.props[..1]);
            }
        }
        true
    });
}

fn read(rt: &NativeRuntime, ped: Entity) -> [Entity; 2] {
    [PRIMARY_ITEM, PRIMARY_CARRIABLE].map(|register| {
        if rt.has_native(native_id::GET_PED_REGISTER_PROP) { rt.get_ped_register_prop(ped, register) } else { Entity::NONE }
    })
}

/// Only what came from her own registers and is still attached to her: never another ped's.
fn remove(rt: &NativeRuntime, ped: Entity, props: &[Entity]) {
    for &prop in props {
        if prop.is_valid() && rt.does_entity_exist(prop) && rt.is_entity_attached_to_entity(prop, ped) {
            rt.delete_prop(prop);
        }
    }
}

