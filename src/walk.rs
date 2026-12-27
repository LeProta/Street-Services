// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Her walks to a window, a door or her spot: the game finds the way, this watches that she gets there.

use crate::bootstrap::Vec3;

/// Measured in game.
pub const WALK_MPS: f32 = 1.7;
const STEP_M: f32 = 0.4;
const STUCK_SECS: f32 = 1.0;
/// Before her first step: the end of her pose may swallow the order, given again then.
/// Twice more makes 6.5 s: some poses take 4.5 s to leave.
const START_SECS: f32 = 2.5;
/// After a new order: she turns, then starts again.
const RESTART_SECS: f32 = 2.0;
const TURN_RAD: f32 = 0.25;
/// Straight ahead from here, where the game slows her down next to the car.
const LAST_STEPS_M: f32 = 1.5;
/// The car moved: a new order, at most twice a second.
const GOAL_MOVED_M: f32 = 0.5;
const REORDER_SECS: f32 = 0.5;
/// Within reach of the window: `EncounterPhase::ApproachingVehicle` takes it from there.
const CLOSE_M: f32 = 1.25;
const THERE_M: f32 = 0.6;
const ASIDE_SECS: f32 = 2.5;

/// Where to send her now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Order {
    /// By the game's own way.
    Goal,
    /// Straight ahead.
    LastSteps,
    /// Something the game does not see on its way: a step back and aside first.
    Aside(Vec3),
}

#[derive(Debug, Clone, Copy)]
pub struct Walk {
    sent_to: Option<Vec3>,
    order_secs: f32,
    /// How far she was when sent straight ahead.
    straight: Option<f32>,
    /// Where, how long at most, and whether she then goes straight ahead.
    aside: Option<(Vec3, f32, bool)>,
    /// The game's way made her walk.
    started: bool,
    tries: u8,
    from: Option<(Vec3, f32)>,
    still_secs: f32,
    patience: f32,
}

impl Default for Walk {
    fn default() -> Self {
        Self { sent_to: None, order_secs: 0.0, straight: None, aside: None, started: false, tries: 0, from: None, still_secs: 0.0, patience: START_SECS }
    }
}

impl Walk {
    /// Every frame: what to order her, if anything. `clear`: nothing between her and the goal, asked only for the last steps.
    pub fn next(&mut self, pos: Vec3, heading: f32, goal: Vec3, dt: f32, clear: impl Fn() -> bool) -> Option<Order> {
        self.order_secs += dt;
        let Some(sent_to) = self.sent_to else { return self.go(goal) };
        let left = pos.dist_2d(goal);
        let stuck = self.stuck(pos, heading, dt);
        if let Some((to, secs, straight)) = &mut self.aside {
            *secs -= dt;
            let straight = *straight;
            if !(stuck || *secs <= 0.0 || pos.dist_2d(*to) < 0.5) {
                return None;
            }
            self.go(goal);
            if straight {
                self.straight = Some(left);
                return Some(Order::LastSteps);
            }
            return Some(Order::Goal);
        }
        if stuck && self.straight.is_some() && left > THERE_M {
            return self.go(goal);
        }
        if stuck && left > CLOSE_M {
            self.tries = self.tries.saturating_add(1);
            // The game's way has short stops of its own: the same order first, a step aside only after that.
            let again = if self.started { 1 } else { 2 };
            if self.tries <= again {
                return self.go(goal);
            }
            let first_side = (self.tries - again) % 2 == 1;
            let side = if first_side { 1.5 } else { -1.5 };
            let (x, y) = ((goal.x - pos.x) / left, (goal.y - pos.y) / left);
            let to = Vec3::new(pos.x - x * 0.7 - y * side, pos.y - y * 0.7 + x * side, pos.z);
            // The game may find no way at all: straight ahead then, and each way in turn.
            self.aside = Some((to, ASIDE_SECS, first_side != self.started));
            return Some(Order::Aside(to));
        }
        if let Some(from) = self.straight {
            // Relative to the car: it may move a little.
            return if left > from + 1.0 { self.go(goal) } else { None };
        }
        if left <= LAST_STEPS_M && self.order_secs >= REORDER_SECS && clear() {
            self.straight = Some(LAST_STEPS_M);
            return Some(Order::LastSteps);
        }
        if sent_to.dist_2d(goal) > GOAL_MOVED_M && self.order_secs >= REORDER_SECS { self.go(goal) } else { None }
    }

    fn go(&mut self, goal: Vec3) -> Option<Order> {
        (self.sent_to, self.order_secs, self.straight, self.aside) = (Some(goal), 0.0, None, None);
        Some(Order::Goal)
    }

    /// Every frame of a walk: `true` once each time she has stopped getting anywhere, without turning.
    fn stuck(&mut self, pos: Vec3, heading: f32, dt: f32) -> bool {
        self.still_secs += dt;
        let (p, h) = *self.from.get_or_insert((pos, heading));
        let walks = p.dist_2d(pos) >= STEP_M;
        if walks || ((heading - h) / 2.0).sin().abs() * 2.0 > TURN_RAD {
            (self.from, self.still_secs) = (Some((pos, heading)), 0.0);
            if walks {
                self.patience = STUCK_SECS;
                if self.aside.is_none() && !std::mem::replace(&mut self.started, true) {
                    self.tries = 0;
                }
            }
            return false;
        }
        let stuck = self.still_secs >= self.patience;
        if stuck {
            (self.still_secs, self.patience) = (0.0, RESTART_SECS);
        }
        stuck
    }

    /// Held up by something else (hands up): she starts again afterwards.
    pub fn pause(&mut self) {
        self.sent_to = None;
        (self.from, self.still_secs, self.patience) = (None, 0.0, RESTART_SECS);
    }
}

