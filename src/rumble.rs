// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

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
            return;
        }
        if rt.call_bool(native_id::IS_USING_KEYBOARD_AND_MOUSE, &[0]) {
            return self.stop(rt);
        }
        let ms = (self.left.min(PIECE_SECS) * 1000.0) as u64;
        rt.call_void(native_id::SET_CONTROL_SHAKE, &[0, ms, self.force as u64]);
        self.left -= dt;
    }

    fn start(&mut self, (secs, force): (f32, i32)) {
        (self.left, self.force) = (secs, force);
    }

    /// The act is over, interrupted or frozen. Never cuts a vibration of the game: only while ours lasts.
    pub fn stop(&mut self, rt: &NativeRuntime) {
        self.phase = None;
        if self.left > 0.0 {
            self.left = 0.0;
            rt.call_void(native_id::STOP_CONTROL_SHAKE, &[0]);
        }
    }

    /// She is gone: the next one is a first time.
    pub fn new_client(&mut self) {
        self.finals = 0;
    }
}

