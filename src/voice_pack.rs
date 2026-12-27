// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! External voice pack: GTA-style street voice banks (PCM16 `.wav`) played by `voice_stream`.
//! It is the prostitute's only voice (no native game fallback).
//!
//! Layout (`play\mods\street_services\voices\` by default, `[voices] dir` in the `.ini`):
//! one sub-folder per voice bank (e.g. `s_f_y_hooker_01_white_full_01\`), each holding
//! `<speech_context>_<NN>.wav` files (e.g. `hooker_offer_service_01.wav`).
//! Only `s_f_y_hooker_*_white_*` / `s_f_y_hooker_*_black_*` folders are NPC banks, split into
//! two pools. Each NPC is locked to one bank of the pool matching her model (`assign_npc_bank`),
//! drawn from a shuffled bag so every folder of a pool is used before any comes back.
//!
//! Gain, pan, cabin low-pass (`listener`) and place (`acoustics`) are refreshed every tick while a line plays.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bootstrap::{Entity, joaat};
use crate::lips::Spoken;
use crate::log_line;
use crate::voice_stream::{self, LiveMix, Mix};

#[derive(Debug, Clone)]
pub struct WavEntry {
    pub path: PathBuf,
    /// Lowercase file stem (e.g. `"insult_subtle_01"`) cached at load time for whitelist/blacklist filtering.
    pub stem: String,
    /// Duration in seconds parsed from the WAV header at load time (zero script-thread disk I/O).
    pub duration_secs: f32,
}

struct VoiceBank {
    /// Folder name (lowercase): identity of the bank across reloads.
    folder: String,
    lines: HashMap<String, Vec<WavEntry>>,
}

/// NPC voice pool, from the bank folder name (`_white_` / `_black_`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePool {
    White,
    Black,
}

/// Takes that do not suit a mugging (transcribed on 25/12/2026): she sends him away,
/// talks to a client or about him, or complains.
pub const NOT_AT_A_MUGGING: [(&str, &str); 21] = [
    ("s_f_y_hooker_01_white_full_01", "shout_threaten_ped_01"),
    ("s_f_y_hooker_01_white_full_01", "shout_threaten_ped_02"),
    ("s_f_y_hooker_01_white_full_01", "shout_threaten_ped_03"),
    ("s_f_y_hooker_01_white_full_03", "shout_threaten_ped_01"),
    ("s_f_y_hooker_01_white_full_03", "shout_threaten_ped_02"),
    ("s_f_y_hooker_01_white_full_03", "shout_threaten_ped_03"),
    ("s_f_y_hooker_01_white_full_03", "shout_threaten_ped_04"),
    ("s_f_y_hooker_02_white_full_01", "shout_threaten_ped_01"),
    ("s_f_y_hooker_02_white_full_01", "shout_threaten_ped_02"),
    ("s_f_y_hooker_02_white_full_01", "shout_threaten_ped_03"),
    ("s_f_y_hooker_02_white_full_02", "shout_threaten_ped_01"),
    ("s_f_y_hooker_02_white_full_02", "shout_threaten_ped_03"),
    ("s_f_y_hooker_02_white_full_02", "won_dispute_01"),
    ("s_f_y_hooker_02_white_full_03", "shout_threaten_ped_01"),
    ("s_f_y_hooker_02_white_full_03", "shout_threaten_ped_02"),
    ("s_f_y_hooker_02_white_full_03", "generic_curse_high_04"),
    ("s_f_y_hooker_03_black_full_01", "shout_threaten_ped_01"),
    ("s_f_y_hooker_03_black_full_03", "shout_threaten_ped_01"),
    ("s_f_y_hooker_03_black_full_03", "shout_threaten_ped_02"),
    ("s_f_y_hooker_03_black_full_03", "shout_threaten_ped_03"),
    ("s_f_y_hooker_03_black_full_03", "shout_threaten_ped_04"),
];

/// Installed, but never given to anybody.
pub const DISCARDED_BANK: &str = "s_f_y_hooker_01_white_full_02";

/// `(voice, its cries of pain and death)`. the original game shares the cry banks between all women: each voice of the
/// mod always keeps the same one.
const CRY_BANKS: [(&str, &str); 7] = [
    ("s_f_y_hooker_01_white_full_01", "pain_female_normal_10"),
    ("s_f_y_hooker_01_white_full_03", "pain_female_normal_02"),
    ("s_f_y_hooker_02_white_full_01", "pain_female_normal_12"),
    ("s_f_y_hooker_02_white_full_02", "pain_female_normal_05"),
    ("s_f_y_hooker_02_white_full_03", "pain_female_normal_07"),
    ("s_f_y_hooker_03_black_full_01", "pain_female_normal_09"),
    ("s_f_y_hooker_03_black_full_03", "pain_female_normal_06"),
];

/// `s_f_y_hooker_<NN>_white_*` -> `White`, `s_f_y_hooker_<NN>_black_*` -> `Black`;
/// any other folder is not an NPC bank (`None`).
fn hooker_bank_pool(folder_lc: &str) -> Option<VoicePool> {
    if folder_lc == DISCARDED_BANK {
        return None;
    }
    let rest = folder_lc.strip_prefix("s_f_y_hooker_")?;
    if rest.contains("_white_") {
        Some(VoicePool::White)
    } else if rest.contains("_black_") {
        Some(VoicePool::Black)
    } else {
        None
    }
}

/// Bank locked to one NPC until she is released.
#[derive(Debug, Clone)]
struct BankLock {
    model_key: u64,
    pool: VoicePool,
    folder: String,
    /// Index of `folder` in the loaded pack (`None` = folder gone after a reload: silence).
    bank: Option<usize>,
}

/// Rotation cursor owners of the two protagonist banks (NPC banks use their index).
const JASON_CURSOR: usize = usize::MAX - 1;
const LUCIA_CURSOR: usize = usize::MAX;

pub struct VoicePack {
    /// NPC banks (sorted by folder name) with their pool.
    banks: Vec<(VoicePool, VoiceBank)>,
    /// `ped` handle -> her locked bank, kept until `retain_npc_banks` drops her.
    assigned: HashMap<(u64, u64), BankLock>,
    /// Per pool: shuffled banks left to draw before the bag is refilled.
    bags: [Vec<usize>; 2],
    /// Per pool: last bank drawn (never drawn twice in a row across a refill).
    last_drawn: [Option<usize>; 2],
    bag_rng: u64,
    /// The missing-bank error of this pool was already logged.
    empty_pool_logged: [bool; 2],
    /// `debug_log`: one line per bank assignment and per clip.
    debug_log: bool,
    /// Spoken game lines of Jason (`player_jason\`, Track B).
    jason_bank: Option<VoiceBank>,
    /// Spoken game lines of Lucia (`player_lucia\`, Track B).
    lucia_bank: Option<VoiceBank>,
    /// Rotation per `(bank, context or @moment)`: every `.wav` of a context, and every context of a
    /// moment, plays before any repeats, without interference between banks.
    cursors: HashMap<(usize, String), usize>,
    /// Mix of the last line queued since the last `stop()`.
    live: Option<Arc<LiveMix>>,
    /// Her last line, for her lips.
    pub spoken: Option<Spoken>,
    /// The protagonist's line, when it came after hers, for his lips.
    his: Option<Spoken>,
}

impl Default for VoicePack {
    fn default() -> Self {
        Self {
            banks: Vec::new(),
            assigned: HashMap::new(),
            bags: [Vec::new(), Vec::new()],
            last_drawn: [None; 2],
            bag_rng: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64),
            empty_pool_logged: [false; 2],
            debug_log: false,
            jason_bank: None,
            lucia_bank: None,
            cursors: HashMap::new(),
            live: None,
            spoken: None,
            his: None,
        }
    }
}

impl Drop for VoicePack {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `hooker_offer_service_02` -> `hooker_offer_service` (strips one trailing `_<digits>` variant suffix).
fn context_of(stem: &str) -> String {
    let base = match stem.rsplit_once('_') {
        Some((base, suffix)) if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => stem,
    };
    base.to_ascii_lowercase()
}

/// A line never counts for longer than this.
pub const MAX_LINE_SECS: f32 = 60.0;

fn read_wav_duration_secs_with_len(path: &Path, known_len: u64) -> f32 {
    use std::io::{Read, Seek, SeekFrom};
    const FALLBACK: f32 = 2.2;
    const MAX_CHUNKS: usize = 64;
    let Ok(mut f) = std::fs::File::open(path) else {
        return FALLBACK;
    };
    let mut head = [0u8; 256];
    let Ok(n) = f.read(&mut head) else {
        return FALLBACK;
    };
    if n < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return FALLBACK;
    }
    let file_len = if known_len > 0 { known_len } else { f.metadata().map_or(0, |m| m.len()) };
    // Id, size and the first 12 bytes of the chunk at `pos`; read apart past the initial header buffer.
    let mut chunk = |pos: u64| -> Option<([u8; 20], usize)> {
        let mut c = [0u8; 20];
        if let Some(b) = head[..n].get(pos as usize..).and_then(|b| b.first_chunk()) {
            return Some((*b, 20));
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let got = f.read(&mut c).ok()?;
        (got >= 8).then_some((c, got))
    };
    let mut byte_rate = 0u32;
    let mut pos = 12u64;
    for _ in 0..MAX_CHUNKS {
        let Some((c, got)) = chunk(pos) else { break };
        let size = u64::from(u32::from_le_bytes([c[4], c[5], c[6], c[7]]));
        let body = pos + 8;
        if &c[..4] == b"fmt " && got == 20 {
            byte_rate = u32::from_le_bytes([c[16], c[17], c[18], c[19]]);
        } else if &c[..4] == b"data" && byte_rate > 0 {
            // A copy cut short holds less than it says.
            let size = size.min(file_len.saturating_sub(body));
            return (size as f32 / byte_rate as f32).clamp(0.35, MAX_LINE_SECS);
        }
        pos = body + size + (size & 1);
    }
    FALLBACK
}

/// Folder names that must never enter the NPC prostitute (`s_f_y_hooker_*`) bank pool.
fn is_reserved_player_dir(name_lower: &str, jason_name: &str, lucia_name: &str) -> bool {
    name_lower == jason_name
        || name_lower == lucia_name
        || name_lower.starts_with("player_")
        || name_lower.starts_with("jason")
        || name_lower.starts_with("lucia")
}

/// Checks whether a protagonist voice context (and optional WAV file stem) passes the
/// user-configurable `[voices]` whitelist & blacklist (case-insensitive, zero I/O).
pub fn matches_voice_filter(
    context: &str,
    stem: Option<&str>,
    whitelist: &[String],
    blacklist: &[String],
) -> bool {
    let ctx_lc = context.to_ascii_lowercase();
    let stem_lc = stem.map(|s| s.to_ascii_lowercase());
    let matches_list = |list: &[String]| {
        list.iter().any(|tok| {
            let t = tok.trim();
            !t.is_empty()
                && (t.eq_ignore_ascii_case(&ctx_lc)
                    || stem_lc.as_deref().is_some_and(|st| t.eq_ignore_ascii_case(st)))
        })
    };
    if matches_list(blacklist) {
        return false;
    }
    if !whitelist.is_empty() && !matches_list(whitelist) {
        return false;
    }
    true
}

fn load_single_bank(bank_dir: &Path) -> Option<VoiceBank> {
    let files = std::fs::read_dir(bank_dir).ok()?;
    let mut lines: HashMap<String, Vec<WavEntry>> = HashMap::new();
    for file in files.flatten() {
        let path = file.path();
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let file_len = file.metadata().map_or(0, |m| m.len());
        let duration_secs = read_wav_duration_secs_with_len(&path, file_len);
        let stem_lc = stem.to_ascii_lowercase();
        let ctx = context_of(&stem_lc);
        lines.entry(ctx).or_default().push(WavEntry {
            path,
            stem: stem_lc,
            duration_secs,
        });
    }
    for variants in lines.values_mut() {
        variants.sort_by(|a, b| a.path.cmp(&b.path));
    }
    let folder = bank_dir.file_name()?.to_str()?.to_ascii_lowercase();
    (!lines.is_empty()).then_some(VoiceBank { folder, lines })
}

fn resolve_player_dir(base_dir: &Path, configured: &str) -> Option<PathBuf> {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    Some(if p.is_absolute() { p } else { base_dir.join(p) })
}

impl VoicePack {
    /// Scans `dir` once (at startup or config reload) into NPC hooker banks (`s_f_y_hooker_*`,
    /// when `load_npc_banks == true`) plus optional Track B game protagonist banks
    /// (`player_jason_dir` / `player_lucia_dir`), caching every WAV's duration & stem so
    /// playback on the script thread performs zero file I/O.
    pub fn load_with_players(
        dir: &Path,
        load_npc_banks: bool,
        player_jason_dir: &str,
        player_lucia_dir: &str,
    ) -> Self {
        let mut pack = Self::default();
        let jason_path = resolve_player_dir(dir, player_jason_dir);
        let lucia_path = resolve_player_dir(dir, player_lucia_dir);
        let jason_name = jason_path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let lucia_name = lucia_path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if let Some(jp) = jason_path.as_deref() {
            pack.jason_bank = load_single_bank(jp);
        }
        if let Some(lp) = lucia_path.as_deref() {
            pack.lucia_bank = load_single_bank(lp);
        }

        if load_npc_banks
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut bank_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            bank_dirs.sort();
            for bank_dir in bank_dirs {
                let folder_lc = bank_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if is_reserved_player_dir(&folder_lc, &jason_name, &lucia_name) {
                    continue;
                }
                let Some(pool) = hooker_bank_pool(&folder_lc) else {
                    continue;
                };
                if let Some(mut bank) = load_single_bank(&bank_dir) {
                    if let Some((_, cries)) = CRY_BANKS.iter().find(|(voice, _)| *voice == bank.folder) {
                        match load_single_bank(&dir.join(cries)) {
                            Some(cries) => bank.lines.extend(cries.lines),
                            None => log_line(format_args!("{cries} missing: {} never cries in pain", bank.folder)),
                        }
                    }
                    pack.banks.push((pool, bank));
                }
            }
        }
        pack
    }

    pub fn player_line_count(&self, is_lucia: bool) -> usize {
        let bank = if is_lucia { &self.lucia_bank } else { &self.jason_bank };
        bank.as_ref()
            .map_or(0, |b| b.lines.values().map(Vec::len).sum())
    }

    pub fn bank_count(&self) -> usize {
        self.banks.len()
    }

    pub fn line_count(&self) -> usize {
        self.banks
            .iter()
            .map(|(_, b)| b.lines.values().map(Vec::len).sum::<usize>())
            .sum()
    }

    /// Number of loaded NPC banks in `pool`.
    pub fn pool_bank_count(&self, pool: VoicePool) -> usize {
        self.banks.iter().filter(|(p, _)| *p == pool).count()
    }

    /// Draws the next bank of `pool` from its shuffled bag (every bank once before any comes back), rather one that no
    /// woman still followed has.
    fn draw_bank(&mut self, pool: VoicePool) -> Option<usize> {
        let p = pool as usize;
        let used: Vec<usize> = self.assigned.values().filter_map(|l| l.bank).collect();
        let free = |i: &usize| !used.contains(i);
        let one_is_free = (0..self.banks.len()).any(|i| self.banks[i].0 == pool && free(&i));
        if self.bags[p].is_empty() || (one_is_free && !self.bags[p].iter().any(free)) {
            let mut bag: Vec<usize> = (0..self.banks.len()).filter(|&i| self.banks[i].0 == pool).collect();
            for i in (1..bag.len()).rev() {
                // splitmix64 step.
                self.bag_rng = self.bag_rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut x = self.bag_rng;
                x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                x ^= x >> 31;
                bag.swap(i, (x % (i as u64 + 1)) as usize);
            }
            if bag.len() > 1 && bag.last().copied() == self.last_drawn[p] {
                let last = bag.len() - 1;
                bag.swap(0, last);
            }
            self.bags[p] = bag;
        }
        let at = self.bags[p].iter().rposition(free).or(self.bags[p].len().checked_sub(1))?;
        let idx = self.bags[p].remove(at);
        self.last_drawn[p] = Some(idx);
        Some(idx)
    }

    /// Locks `ped` to one bank of `pool` and returns its index. The lock lasts while the ped keeps
    /// `model_key` (a recycled handle with another model is re-assigned), whatever the number of
    /// NPCs, and survives a reload by folder name (`inherit_npc_state`).
    /// `None` (silence) when `pool` has no bank: never a bank of the other pool.
    pub fn assign_npc_bank(&mut self, ped: Entity, model_key: u64, pool: VoicePool) -> Option<usize> {
        if !ped.is_valid() {
            return None;
        }
        let key = (ped.a, ped.b);
        if let Some(lock) = self.assigned.get(&key)
            && lock.model_key == model_key
        {
            return lock.bank;
        }
        let Some(idx) = self.draw_bank(pool) else {
            self.assigned.remove(&key);
            if !std::mem::replace(&mut self.empty_pool_logged[pool as usize], true) {
                log_line(format_args!(
                    "ERROR voice pool {pool:?} has no bank: her lines stay silent (model_key={model_key:#x}, never the other pool)"
                ));
            }
            return None;
        };
        let folder = self.banks[idx].1.folder.clone();
        if self.debug_log {
            log_line(format_args!(
                "voice assign ped=({:#x}, {:#x}) model_key={model_key:#x} pool={pool:?} bank_folder={folder} moment=- context=- wav_file=-",
                ped.a, ped.b
            ));
        }
        self.assigned.insert(key, BankLock { model_key, pool, folder, bank: Some(idx) });
        Some(idx)
    }

    /// `ped` already holds a playable bank (used when her model cannot be read for a frame).
    pub fn has_npc_bank(&self, ped: Entity) -> bool {
        self.locked_bank(ped).is_some()
    }

    /// Frees the lock of every NPC `keep` rejects (despawned, dead or handed back to the game).
    pub fn retain_npc_banks(&mut self, keep: impl Fn(Entity) -> bool) {
        self.assigned.retain(|&(a, b), _| keep(Entity { a, b }));
    }

    /// Carries the locks, the bags and the rotations of the replaced pack over by folder name: an
    /// NPC keeps her folder through a reload (silence if it is gone, never another voice).
    pub fn inherit_npc_state(&mut self, old: &Self) {
        let new_index = |folder: &str| self.banks.iter().position(|(_, b)| b.folder == folder);
        let moved = |i: usize| old.banks.get(i).and_then(|(_, b)| new_index(&b.folder));
        let assigned = old
            .assigned
            .iter()
            .map(|(&k, l)| (k, BankLock { bank: new_index(&l.folder), ..l.clone() }))
            .collect();
        let bags = [0, 1].map(|p: usize| old.bags[p].iter().filter_map(|&i| moved(i)).collect());
        let last_drawn = old.last_drawn.map(|l| l.and_then(moved));
        let cursors = old
            .cursors
            .iter()
            .filter_map(|((i, ctx), &c)| {
                let i = if *i >= JASON_CURSOR { Some(*i) } else { moved(*i) };
                Some(((i?, ctx.clone()), c))
            })
            .collect();
        self.assigned = assigned;
        self.bags = bags;
        self.last_drawn = last_drawn;
        self.cursors = cursors;
    }

    pub fn set_debug_log(&mut self, on: bool) {
        self.debug_log = on;
    }

    /// Index of the bank locked to `ped` (`None` = not assigned: silence).
    fn locked_bank(&self, ped: Entity) -> Option<usize> {
        self.assigned.get(&(ped.a, ped.b))?.bank
    }

    /// Next index of the rotation `key` of `owner` (starts at `variant` on first use): every value
    /// under `len` comes out before any repeats.
    fn next_index(&mut self, owner: usize, key: &str, len: usize, variant: usize) -> usize {
        let cursor = self.cursors.entry((owner, key.to_string())).or_insert(variant);
        let idx = *cursor % len.max(1);
        *cursor = cursor.wrapping_add(1);
        idx
    }

    /// Next line of `moment` in `ped`'s locked bank: the contexts she has take turns, then the
    /// files of the chosen context. `None` (silence) when her bank has none of them.
    pub fn pick_npc_line(
        &mut self,
        ped: Entity,
        moment: &str,
        contexts: &[&str],
        variant: usize,
    ) -> Option<(String, WavEntry)> {
        let idx = self.locked_bank(ped)?;
        let prev_stem = self.spoken.as_ref().filter(|s| s.ped == ped).map(|s| s.stem);
        // Collect only indices/references to candidate takes (clone only the single winning `WavEntry`).
        let mut present: Vec<(&str, usize, Option<u32>)> = Vec::new();
        {
            let bank = &self.banks.get(idx)?.1;
            let is_ambush = moment.starts_with("Ambush");
            let unfit = |e: &WavEntry| {
                is_ambush
                    && NOT_AT_A_MUGGING
                        .iter()
                        .any(|(f, s)| bank.folder.eq_ignore_ascii_case(f) && e.stem.eq_ignore_ascii_case(s))
            };
            for &c in contexts {
                let Some(all) = bank.lines.get(c) else { continue };
                let mut count = 0usize;
                let mut only_stem = None;
                for e in all {
                    if !unfit(e) {
                        count += 1;
                        if count == 1 {
                            only_stem = Some(joaat(&e.stem));
                        }
                    }
                }
                if count > 0 {
                    present.push((c, count, if count == 1 { only_stem } else { None }));
                }
            }
        }
        if present.is_empty() {
            return None;
        }
        let ctx_key = format!("@{moment}");
        let mut choice = self.next_index(idx, &ctx_key, present.len(), variant);
        // Avoid repeating the exact same file back-to-back across moments that share a single-file context
        // (e.g. `generic_hows_it_going` shared by `StreetNearby` and `ApproachingCar`).
        if present.len() > 1
            && let Some(prev) = prev_stem
            && present[choice].1 == 1
            && present[choice].2 == Some(prev)
        {
            choice = self.next_index(idx, &ctx_key, present.len(), variant);
        }
        let (ctx_str, count, _) = present[choice];
        let take_idx = self.next_index(idx, ctx_str, count, variant);
        let bank = &self.banks.get(idx)?.1;
        let is_ambush = moment.starts_with("Ambush");
        let entry = bank
            .lines
            .get(ctx_str)?
            .iter()
            .filter(|e| {
                !(is_ambush
                    && NOT_AT_A_MUGGING
                        .iter()
                        .any(|(f, s)| bank.folder.eq_ignore_ascii_case(f) && e.stem.eq_ignore_ascii_case(s)))
            })
            .nth(take_idx)?
            .clone();
        Some((ctx_str.to_string(), entry))
    }

    fn queue_entry(&mut self, entry: &WavEntry, mix: Mix) -> Option<f32> {
        let live = Arc::new(LiveMix::new(mix));
        voice_stream::play(entry.path.clone(), live.clone()).then(|| {
            self.live = Some(live);
            entry.duration_secs
        })
    }

    /// `true` once the audio worker has submitted the first playable chunk of the current line.
    pub fn has_started(&self) -> bool {
        self.live.as_ref().is_some_and(|l| l.has_started())
    }

    /// Every tick while the game runs: the current line goes on (`mix`: how its speaker is heard now).
    pub fn refresh(&self, mix: Option<Mix>) {
        if let Some(live) = &self.live {
            if let Some(mix) = mix {
                live.set(mix);
            }
            live.beat();
        }
    }

    fn last_spoken(&self) -> Option<&Spoken> {
        self.his.as_ref().or(self.spoken.as_ref())
    }

    /// The last line, once its sound has started: the worker first fades out the one before it.
    pub fn heard(&self) -> Option<&Spoken> {
        self.last_spoken().filter(|_| self.live.as_ref().is_some_and(|l| l.has_started()))
    }

    /// Queues her next line of `moment` (`pick_npc_line`) on the voice worker, returning its duration (s).
    pub fn play_npc(
        &mut self,
        ped: Entity,
        moment: &str,
        contexts: &[&str],
        variant: usize,
        mix: Mix,
    ) -> Option<(String, f32)> {
        if !mix.is_audible() {
            return None;
        }
        let (ctx, entry) = self.pick_npc_line(ped, moment, contexts, variant)?;
        let dur = self.queue_entry(&entry, mix)?;
        if let Some(bank) = self.locked_bank(ped) {
            let n = self.last_spoken().map_or(0, |s| s.n) + 1;
            // Her face is left alone during a service.
            let bank = if moment == "InService" { 0 } else { joaat(&self.banks[bank].1.folder) };
            self.spoken = Some(Spoken { ped, n, bank, stem: joaat(&entry.stem) });
            self.his = None;
        }
        if self.debug_log
            && let Some(l) = self.assigned.get(&(ped.a, ped.b))
        {
            log_line(format_args!(
                "voice play ped=({:#x}, {:#x}) model_key={:#x} pool={:?} bank_folder={} moment={moment} context={ctx} wav_file={}.wav",
                ped.a, ped.b, l.model_key, l.pool, l.folder, entry.stem
            ));
        }
        Some((ctx, dur))
    }

    /// Next allowed line of `moment` for the protagonist (contexts take turns, then their files),
    /// after the `[voices]` whitelist / blacklist.
    pub fn pick_player_line(
        &mut self,
        is_lucia: bool,
        moment: &str,
        contexts: &[&str],
        whitelist: &[String],
        blacklist: &[String],
        variant: usize,
    ) -> Option<(String, WavEntry)> {
        let mut allowed: Vec<(&str, usize)> = Vec::new();
        {
            let bank = if is_lucia { &self.lucia_bank } else { &self.jason_bank }.as_ref()?;
            for &ctx in contexts {
                let Some(files) = bank.lines.get(ctx) else { continue };
                let count = files
                    .iter()
                    .filter(|e| matches_voice_filter(ctx, Some(&e.stem), whitelist, blacklist))
                    .count();
                if count > 0 {
                    allowed.push((ctx, count));
                }
            }
        }
        if allowed.is_empty() {
            return None;
        }
        let owner = if is_lucia { LUCIA_CURSOR } else { JASON_CURSOR };
        let (ctx, count) = allowed[self.next_index(owner, &format!("@{moment}"), allowed.len(), variant)];
        let file = self.next_index(owner, ctx, count, variant);
        let bank = if is_lucia { &self.lucia_bank } else { &self.jason_bank }.as_ref()?;
        let entry = bank
            .lines
            .get(ctx)?
            .iter()
            .filter(|e| matches_voice_filter(ctx, Some(&e.stem), whitelist, blacklist))
            .nth(file)?
            .clone();
        Some((ctx.to_string(), entry))
    }

    /// Queues the protagonist's next line of `moment`, returning its context and duration (s).
    #[allow(clippy::too_many_arguments)]
    pub fn play_player(
        &mut self,
        (ped, is_lucia): (Entity, bool),
        moment: &str,
        contexts: &[&str],
        whitelist: &[String],
        blacklist: &[String],
        variant: usize,
        mix: Mix,
    ) -> Option<(String, f32)> {
        if !mix.is_audible() {
            return None;
        }
        let (ctx, entry) = self.pick_player_line(is_lucia, moment, contexts, whitelist, blacklist, variant)?;
        let dur = self.queue_entry(&entry, mix)?;
        if let Some(bank) = if is_lucia { &self.lucia_bank } else { &self.jason_bank } {
            let n = self.last_spoken().map_or(0, |s| s.n) + 1;
            self.his = Some(Spoken { ped, n, bank: joaat(&bank.folder), stem: joaat(&entry.stem) });
        }
        Some((ctx, dur))
    }

    /// Fades out any line of this pack and drops the pending ones. Never blocks.
    pub fn stop(&mut self) {
        if self.live.take().is_some() {
            voice_stream::stop();
        }
    }
}

