// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Where the voices are heard from: camera position and axes, distance curve, pan, closed car.

use crate::bootstrap::{Entity, NativeRuntime, Vec3};
use crate::camera_fp::CamRotUnits;
use crate::voice_stream::Mix;

/// Full volume up to here (m).
const FULL_GAIN_DIST_M: f32 = 2.5;
/// Steepness of the inverse-distance curve beyond it (`1.0` = -6 dB per doubling).
const ROLLOFF: f32 = 0.6;
/// The curve fades to silence between these distances (m).
const FADE_START_M: f32 = 24.0;
const SILENT_DIST_M: f32 = 30.0;
/// Loss of a voice right behind the camera.
const REAR_LOSS: f32 = 0.15;

/// Distance attenuation: full near the camera, soft inverse-distance curve, silent at 30 m.
pub fn distance_gain(dist_m: f32) -> f32 {
    if !dist_m.is_finite() {
        return 0.0;
    }
    let far = (dist_m - FULL_GAIN_DIST_M).max(0.0);
    let fade = ((SILENT_DIST_M - dist_m) / (SILENT_DIST_M - FADE_START_M)).clamp(0.0, 1.0);
    fade / (1.0 + ROLLOFF * far / FULL_GAIN_DIST_M)
}

/// `(right, forward)` of a camera, from its game rotation (order 2) in radians.
pub fn camera_axes(rot: Vec3) -> (Vec3, Vec3) {
    let (sx, cx) = rot.x.sin_cos();
    let (sz, cz) = rot.z.sin_cos();
    (Vec3::new(cz, sz, 0.0), Vec3::new(-sz * cx, cz * cx, sx))
}

/// Unit of `GET_GAMEPLAY_CAM_ROT`: the scripted cameras' one (`known`: forced or probed), as the
/// game's scripts copy one into the other. Not probed yet: an angle beyond a full turn in radians can
/// only be degrees (`seen_degrees` remembers it), else radians, the unit measured in game.
fn gameplay_rot_units(rot: Vec3, known: Option<CamRotUnits>, seen_degrees: &mut bool) -> CamRotUnits {
    *seen_degrees |= [rot.x, rot.y, rot.z].iter().any(|a| a.abs() > std::f32::consts::TAU + 0.01);
    known.unwrap_or(if *seen_degrees { CamRotUnits::Degrees } else { CamRotUnits::Radians })
}

/// `(right, forward)` of the gameplay camera, `None` without `GET_GAMEPLAY_CAM_ROT`.
pub fn gameplay_camera_axes(
    rt: &NativeRuntime,
    known: Option<CamRotUnits>,
    seen_degrees: &mut bool,
) -> Option<(Vec3, Vec3)> {
    let rot = rt.get_gameplay_cam_rot(2)?;
    let rad = match gameplay_rot_units(rot, known, seen_degrees) {
        CamRotUnits::Radians => rot,
        CamRotUnits::Degrees => Vec3::new(rot.x.to_radians(), rot.y.to_radians(), rot.z.to_radians()),
    };
    Some(camera_axes(rad))
}

/// Seen from outside, a closed car muffles whoever speaks in it.
pub fn is_cabin_muffled(enabled: bool, in_car: bool, cam_dist: f32, window_open: bool) -> bool {
    enabled && in_car && !window_open && cam_dist > crate::EXTERIOR_CAM_DIST_M
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Listener {
    pub pos: Vec3,
    pub right: Vec3,
    pub forward: Vec3,
    /// `[voices] volume`.
    pub volume: f32,
    /// Peds heard through the closed car (`Entity::NONE` = nobody).
    pub behind_glass: [Entity; 2],
}

impl Listener {
    /// How `ped`, speaking at `at`, is heard.
    pub fn mix(&self, ped: Entity, at: Vec3) -> Mix {
        let muffled = ped.is_valid() && self.behind_glass.contains(&ped);
        let (dx, dy, dz) = (at.x - self.pos.x, at.y - self.pos.y, at.z - self.pos.z);
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        // Side and rear fade out close to the camera: cabin speech stays natural.
        let prox = ((dist - 0.35) / 1.15).clamp(0.0, 1.0);
        let along = |axis: Vec3| {
            let d = (dx * axis.x + dy * axis.y + dz * axis.z) / dist.max(1e-4);
            if d.is_finite() { d.clamp(-1.0, 1.0) * prox } else { 0.0 }
        };
        let rear = (-along(self.forward)).max(0.0);
        let gain = self.volume * distance_gain(dist) * (1.0 - REAR_LOSS * rear);
        Mix {
            muffled: if muffled { 1.0 } else { 0.0 },
            ..Mix::direct(gain, along(self.right) * 0.85)
        }
    }
}

