// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Pad vibration of the acts, with the original game's own values: a short one on each stroke of the oral service, a long one at
//! the end of each service. During the two other services the car already shakes the pad: nothing is added there.

use crate::anim_bridge::AnimPhase;
use crate::bootstrap::{NativeRuntime, native_id};
use crate::economy::ServiceTier;

/// `(seconds, strength out of 255)`.
const STROKE: (f32, i32) = (0.2, 84);
/// First service with her, second one, then the others.
const FINALS: [(f32, i32); 3] = [(4.0, 252), (4.0, 210), (3.0, 168)];
/// Asked again every frame for this long: a longer one is lost for good as soon as the car shakes the pad, however
/// little, and would go on if the game stopped calling the mod.
const PIECE_SECS: f32 = 0.15;

const NEEDED: [u64; 3] = [native_id::SET_CONTROL_SHAKE, native_id::STOP_CONTROL_SHAKE, native_id::IS_USING_KEYBOARD_AND_MOUSE];

#[derive(Default)]
pub struct Rumble {
    left: f32,
    force: i32,
    finals: usize,
    /// `true` only once `SET_CONTROL_SHAKE` has actually been called by this mod.
    shaking: bool,
    /// Phase of the act at the last frame.
    phase: Option<AnimPhase>,
}

impl Rumble {
    /// Every frame of a service. `stroke`: the rhythm comes down on this one.
    pub fn follow(&mut self, rt: &NativeRuntime, tier: ServiceTier, phase: AnimPhase, stroke: bool, dt: f32) {
        if !NEEDED.iter().all(|&id| rt.has_native(id)) {
            return;
        }
        let ends = phase == AnimPhase::Exit && self.phase == Some(AnimPhase::Loop);
        self.phase = Some(phase);
        if ends {
            self.start(FINALS[self.finals.min(FINALS.len() - 1)]);
            self.finals += 1;
        } else if stroke && phase == AnimPhase::Loop && tier == ServiceTier::Quick {
            self.start(STROKE);
        }
        if self.left <= 0.0 {
            self.shaking = false;
            return;
        }
        if rt.call_bool(native_id::IS_USING_KEYBOARD_AND_MOUSE, &[0]) {
            // Preserve `self.phase` so a brief mouse nudge does not break the Loop->Exit finale transition,
            // and never call `STOP_CONTROL_SHAKE` unless this mod actually started vibrating.
            self.left = 0.0;
            if self.shaking {
                self.shaking = false;
                rt.call_void(native_id::STOP_CONTROL_SHAKE, &[0]);
            }
            return;
        }
        let ms = (self.left.min(PIECE_SECS) * 1000.0) as u64;
        if ms > 0 {
            rt.call_void(native_id::SET_CONTROL_SHAKE, &[0, ms, self.force as u64]);
            self.shaking = true;
        }
        self.left -= dt;
    }

    fn start(&mut self, (secs, force): (f32, i32)) {
        (self.left, self.force) = (secs, force);
    }

    /// The act is over, interrupted or frozen. Never cuts a vibration of the game: only while ours lasts.
    pub fn stop(&mut self, rt: &NativeRuntime) {
        self.phase = None;
        self.left = 0.0;
        if self.shaking {
            self.shaking = false;
            rt.call_void(native_id::STOP_CONTROL_SHAKE, &[0]);
        }
    }

    /// She is gone: the next one is a first time.
    pub fn new_client(&mut self) {
        self.finals = 0;
    }
}

