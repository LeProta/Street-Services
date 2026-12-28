// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Her mouth follows her lines: the mouth track the original game stores with each of them
//! (`lips.bin`, generated separately) is written, in memory only, over a face clip of the
//! game that `PLAY_FACIAL_ANIM` then plays. The clip gets its own bytes back after every line.
//! Jason and Lucia use native game lip sync triggered by `PLAY_PED_AMBIENT_SPEECH_NATIVE`.
//!
//! The clip is found by its exact header, then by the checksum of its whole content. Any doubt (two of them, other bytes, a
//! refused read or write): no lips, the face stays as it is today. Memory only goes through `Read/WriteProcessMemory`, which
//! fail instead of crashing on an address that is gone.

use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::bootstrap::{Entity, NativeRuntime, native_id};
use crate::log_line;

const FILE: &str = "lips.bin";
const MAGIC: &[u8] = b"SSLIPS01";
const HEAD: usize = 32;
/// The file and the kept copy hold the clip's bytes masked: the search only meets the game's own ones.
const MASK: u8 = 0x5A;
/// Curves per frame of a line.
const CURVES: usize = 8;
const LINE_FPS: f32 = 30.0;
const CLIP_FPS: f32 = 60.0;
/// The original game's mouth track runs 0.25 s ahead of the voice (median of 207 lines), itself heard a moment after its first samples left.
const LEAD_SECS: f32 = 0.22;
const CLOSE_SECS: f32 = 0.15;
/// The face has blended out of the clip: its bytes can change.
const COOL_SECS: f32 = 1.0;
/// A line longer than the clip: this long before the clip ends, it starts again with the rest of the line.
const RELAY_SECS: f32 = 0.5;
/// What the face still reads of the first run when the second one starts.
const RELAY_KEEP_SECS: f32 = 0.1;
const RETRY_SECS: f32 = 60.0;
/// Every search reads the whole memory of the game: twice as long before each new one, and no more after this many in vain.
const MAX_MISSES: u32 = 5;

/// The line being said by her.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spoken {
    pub ped: Entity,
    /// One more for every line.
    pub n: u32,
    pub bank: u32,
    pub stem: u32,
}

/// `lips.bin`.
#[derive(Debug, Clone, Default)]
pub struct Table {
    dict: u32,
    clip: u32,
    head: [u8; HEAD],
    sum: u32,
    len: usize,
    clip_secs: f32,
    frames: usize,
    fixed: Vec<u8>,
    /// Curve and sign of every moving track.
    slots: Vec<(usize, bool)>,
    tail: Vec<u8>,
    /// Bank, line, place and size in `curves`; sorted.
    lines: Vec<(u32, u32, usize, usize)>,
    curves: Vec<u8>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn size(&mut self) -> Option<usize> {
        self.u32().map(|v| v as usize)
    }
}

impl Table {
    /// `None` unless everything fits.
    fn parse(file: &[u8]) -> Option<Self> {
        let mut r = Reader(file);
        if r.take(MAGIC.len())? != MAGIC {
            return None;
        }
        let mut t = Self { dict: r.u32()?, clip: r.u32()?, head: r.take(HEAD)?.try_into().ok()?, ..Self::default() };
        (t.sum, t.len, t.clip_secs, t.frames) = (r.u32()?, r.size()?, f32::from_bits(r.u32()?), r.size()?);
        let (fixed, slots, tail) = (r.size()?, r.size()?, r.size()?);
        t.fixed = r.take(fixed)?.to_vec();
        t.slots = r.take(slots.checked_mul(2)?)?.as_chunks::<2>().0.iter().map(|s| (usize::from(s[0]), s[1] != 0)).collect();
        t.tail = r.take(tail)?.to_vec();
        for _ in 0..r.size()? {
            t.lines.push((r.u32()?, r.u32()?, r.size()?, r.size()?.checked_mul(CURVES)?));
        }
        t.curves = r.0.to_vec();
        let sane = (1..=21).contains(&slots)
            && t.slots.iter().all(|s| s.0 < CURVES)
            && (1..=4096).contains(&t.frames)
            && (0.5..60.0).contains(&t.clip_secs)
            && fixed + slots * 12 + t.frames * t.frame_len() + tail <= t.len
            && t.len <= 1 << 20
            && t.lines.is_sorted()
            && t.lines.iter().all(|l| l.3 > 0 && l.2.checked_add(l.3).is_some_and(|end| end <= t.curves.len()));
        sane.then_some(t)
    }

    fn frame_len(&self) -> usize {
        (self.slots.len() * 6).div_ceil(32) * 4
    }

    fn curves_of(&self, line: &Spoken) -> Option<&[u8]> {
        let i = self.lines.binary_search_by_key(&(line.bank, line.stem), |l| (l.0, l.1)).ok()?;
        let (_, _, at, len) = self.lines[i];
        Some(&self.curves[at..at + len])
    }

    /// Header of the clip while it holds one of our lines; `None`: as the game has it.
    fn header(&self, ours: bool) -> [u8; HEAD] {
        let mut h = self.head.map(|b| b ^ MASK);
        if ours {
            h[12..16].copy_from_slice(&((self.fixed.len() + self.slots.len() * 12) as u32).to_le_bytes());
            h[24..26].copy_from_slice(&(self.frame_len() as u16).to_le_bytes());
        }
        h
    }

    /// Same clip of the game: what was found of it stays good.
    fn same_clip(&self, other: &Self) -> bool {
        (self.head, self.sum, self.len) == (other.head, other.sum, other.len)
    }

    /// The whole clip, header included, playing `line`: at rest once the line is over. `again`: it starts a second time, this
    /// far into the line. The frames the first run is still on keep their values, so that both show the same mouth.
    fn clip_of(&self, line: &[u8], again: Option<f32>) -> Vec<u8> {
        let last = line.len() / CURVES - 1;
        let at = |frame: usize, curve: usize| f32::from(line[frame.min(last) * CURVES + curve]) / 255.0;
        let top: [f32; CURVES] = std::array::from_fn(|c| (0..=last).map(|f| at(f, c)).fold(0.0, f32::max).max(1e-4));
        let mut out = self.header(true).to_vec();
        out.extend(&self.fixed);
        for &(c, neg) in &self.slots {
            out.extend(6i32.to_le_bytes());
            out.extend((top[c] / 63.0).to_le_bytes());
            out.extend((if neg { -top[c] } else { 0.0 }).to_le_bytes());
        }
        for f in 0..self.frames {
            let secs = f as f32 / CLIP_FPS;
            let secs = secs + again.filter(|at| secs < at - RELAY_KEEP_SECS).unwrap_or(0.0);
            let t = (secs + LEAD_SECS) * LINE_FPS;
            let (i, part) = (t as usize, t.fract());
            let closing = (1.0 - (t - last as f32) / LINE_FPS / CLOSE_SECS).clamp(0.0, 1.0);
            let mut bits = 0u128;
            for (k, &(c, neg)) in self.slots.iter().enumerate() {
                let v = (at(i, c) * (1.0 - part) + at(i + 1, c) * part) * closing / top[c];
                let code = ((if neg { 1.0 - v } else { v }) * 63.0).round().clamp(0.0, 63.0) as u128;
                bits |= code << (6 * k);
            }
            out.extend(&bits.to_le_bytes()[..self.frame_len()]);
        }
        out.extend(&self.tail);
        out.resize(HEAD + self.len, 0);
        out
    }
}

fn checksum(bytes: impl Iterator<Item = u8>) -> u32 {
    bytes.fold(0x811C_9DC5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn peek(at: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    let mut n = 0;
    // SAFETY: `out` is writable over its length; the call itself refuses a source that cannot be read.
    unsafe { ReadProcessMemory(GetCurrentProcess(), at as _, out.as_mut_ptr().cast(), out.len(), &raw mut n) != 0 && n == out.len() }
}

fn poke(at: usize, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::{Diagnostics::Debug::WriteProcessMemory, Threading::GetCurrentProcess};
    let mut n = 0;
    // SAFETY: only called on the clip, right after its header was read back; the call refuses memory that is gone.
    unsafe { WriteProcessMemory(GetCurrentProcess(), at as _, bytes.as_ptr().cast(), bytes.len(), &raw mut n) != 0 && n == bytes.len() }
}

/// The game's clip in memory.
struct Clip {
    at: usize,
    /// Its own bytes, masked.
    own: Vec<u8>,
}

impl Clip {
    /// The clip at `at`, if every byte of it is the expected one.
    fn check(t: &Table, at: usize) -> Option<Self> {
        let mut own = vec![0; HEAD + t.len];
        let read = peek(at, &mut own);
        own.iter_mut().for_each(|b| *b ^= MASK);
        (read && own[..HEAD] == t.head && checksum(own[HEAD..].iter().map(|b| b ^ MASK)) == t.sum).then_some(Self { at, own })
    }

    /// Still there, with the game's bytes or ours.
    fn is_there(&self, t: &Table) -> bool {
        let mut head = [0; HEAD];
        peek(self.at, &mut head) && (head == t.header(false) || head == t.header(true))
    }

    fn restore(&self, t: &Table) {
        if self.is_there(t) {
            let mut own: Vec<u8> = self.own.iter().map(|b| b ^ MASK).collect();
            poke(self.at, &own);
            // Zero unmasked bytes before free so Windows LFH heap never retains a duplicate clip
            // that would cause a subsequent `search()` to see `found.len() == 2` and give up.
            own.fill(0);
            std::hint::black_box(&own);
        }
    }
}

/// Every loaded copy of the clip (cancellable via `cancel`).
fn search(t: &Table, cancel: &std::sync::atomic::AtomicBool) -> Vec<Clip> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    const CHUNK: usize = 1 << 20;
    let mut buf = vec![0u8; CHUNK + HEAD];
    let mine = buf.as_ptr() as usize;
    let first = u64::from_le_bytes(std::array::from_fn(|i| t.head[i] ^ MASK));
    let mut found = Vec::new();
    let mut at = 0x1_0000usize;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Vec::new();
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `info` is writable; any address can be asked about.
        if unsafe { VirtualQuery(at as _, &raw mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return found;
        }
        let (base, end) = (info.BaseAddress as usize, info.BaseAddress as usize + info.RegionSize);
        if end <= at {
            return found;
        }
        if info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE && info.RegionSize > HEAD + t.len {
            for from in (base..end).step_by(CHUNK) {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Vec::new();
                }
                let part = &mut buf[..(CHUNK + HEAD).min(end - from)];
                if (from < mine + CHUNK + HEAD && mine < from + part.len()) || !peek(from, part) {
                    continue;
                }
                for (i, cell) in part.as_chunks::<16>().0.iter().enumerate().take(CHUNK / 16) {
                    if u64::from_le_bytes(std::array::from_fn(|k| cell[k])) == first {
                        found.extend(Clip::check(t, from + i * 16));
                    }
                }
            }
        }
        at = end;
    }
}

#[derive(Default)]
pub struct Lips {
    table: Option<std::sync::Arc<Table>>,
    /// Read since: takes over once the clip has its own bytes back.
    next: Option<Option<std::sync::Arc<Table>>>,
    clip: Option<Clip>,
    search: Option<(Receiver<Vec<Clip>>, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    retry_secs: f32,
    /// Searches in vain, in a row.
    misses: u32,
    /// Last line looked at.
    seen: u32,
    /// Whose lips move, and for how long.
    now: Option<(Entity, f32)>,
    /// The line outlasts the clip: how long it has been playing.
    long: Option<f32>,
    /// Until the clip gets its own bytes back.
    cooling: Option<f32>,
}

/// `lips.bin` of a voice folder.
pub fn read(dir: &Path) -> Option<std::sync::Arc<Table>> {
    let table: Option<std::sync::Arc<Table>> = std::fs::read(dir.join(FILE)).ok().and_then(|f| Table::parse(&f)).map(Into::into);
    log_line(format_args!("lips: {} lines", table.as_ref().map_or(0, |t| t.lines.len())));
    table
}

impl Lips {
    fn cancel_search(&mut self) {
        if let Some((_, cancel)) = self.search.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Without a table the lips stay still.
    pub fn load(&mut self, table: Option<std::sync::Arc<Table>>) {
        self.next = Some(table);
    }

    /// Every tick; `spoken`: the line she is saying now. She stops at once when it is cut.
    pub fn tick(&mut self, rt: &NativeRuntime, on: bool, spoken: Option<&Spoken>, dt: f32) {
        if self.now.is_none()
            && self.cooling.is_none()
            && let Some(next) = self.next.take()
        {
            if !next.as_ref().zip(self.table.as_ref()).is_some_and(|(a, b)| a.same_clip(b)) {
                self.cancel_search();
                (self.clip, self.retry_secs, self.misses) = (None, 0.0, 0);
            }
            self.table = next;
            self.seen = 0;
        }
        let Some(t) = self.table.clone() else { return };
        let on = on && self.next.is_none();
        let fresh = spoken.filter(|s| on && s.n != self.seen);
        if let Some((ped, left)) = &mut self.now {
            *left -= dt;
            if *left <= 0.0 || spoken.is_none_or(|s| s.n != self.seen) || !on {
                if rt.does_entity_exist(*ped) {
                    rt.call_void(native_id::CLEAR_FACIAL_IDLE_ANIM_OVERRIDE, &[ped.a, ped.b]);
                }
                self.now = None;
                self.long = None;
                self.cooling = Some(COOL_SECS);
            }
        }
        if let (Some(at), Some(s)) = (&mut self.long, spoken) {
            *at += dt;
            if *at >= t.clip_secs - RELAY_SECS {
                let at = *at;
                self.long = None;
                if let (Some(clip), Some(line)) = (&self.clip, t.curves_of(s)) {
                    if clip.is_there(&t) && poke(clip.at, &t.clip_of(line, Some(at))) {
                        rt.call_void(native_id::PLAY_FACIAL_ANIM, &[s.ped.a, s.ped.b, u64::from(t.clip), u64::from(t.dict)]);
                    } else {
                        log_line(format_args!("lips: the clip is gone during relay, looking for it again"));
                        self.clip = None;
                        self.cooling = None;
                    }
                }
            }
        }
        if let Some(s) = fresh {
            self.seen = s.n;
            if let (Some(clip), Some(line)) = (&self.clip, t.curves_of(s)) {
                if clip.is_there(&t) && poke(clip.at, &t.clip_of(line, None)) {
                    rt.call_void(native_id::PLAY_FACIAL_ANIM, &[s.ped.a, s.ped.b, u64::from(t.clip), u64::from(t.dict)]);
                    let secs = (line.len() / CURVES) as f32 / LINE_FPS - LEAD_SECS + CLOSE_SECS;
                    self.long = (secs > t.clip_secs - 0.1).then_some(0.0);
                    self.now = Some((s.ped, secs.min(2.0 * (t.clip_secs - RELAY_SECS) - RELAY_KEEP_SECS)));
                    self.cooling = None;
                } else {
                    log_line(format_args!("lips: the clip is gone, looking for it again"));
                    self.clip = None;
                    self.cooling = None;
                }
            }
        }
        if let Some(left) = &mut self.cooling {
            *left -= dt;
            if *left <= 0.0 {
                self.cooling = None;
                self.give_back();
            }
        }
        if on && self.clip.is_none() {
            self.find(rt, &t, dt);
        }
    }

    fn give_back(&self) {
        if let (Some(clip), Some(t)) = (&self.clip, &self.table) {
            clip.restore(t);
        }
    }

    /// In the background: the search takes some seconds.
    fn find(&mut self, rt: &NativeRuntime, t: &std::sync::Arc<Table>, dt: f32) {
        if let Some((rx, _)) = &self.search {
            let mut found = match rx.try_recv() {
                Ok(found) => found,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Vec::new(),
            };
            self.search = None;
            log_line(format_args!("lips: {} clip(s) in memory", found.len()));
            if found.len() == 1 {
                self.clip = found.pop();
                self.misses = 0;
            } else {
                self.misses += 1;
            }
            self.retry_secs = RETRY_SECS * f32::from(1u8 << self.misses.min(MAX_MISSES));
            if self.misses == MAX_MISSES {
                log_line(format_args!("lips: given up, her face stays as the game has it"));
            }
            return;
        }
        if self.misses >= MAX_MISSES {
            return;
        }
        self.retry_secs -= dt;
        if self.retry_secs > 0.0
            || ![native_id::PLAY_FACIAL_ANIM, native_id::CLEAR_FACIAL_IDLE_ANIM_OVERRIDE, native_id::REQUEST_ANIM_DICT, native_id::HAS_ANIM_DICT_LOADED]
                .iter()
                .all(|&n| rt.has_native(n))
        {
            return;
        }
        if !rt.call_bool(native_id::HAS_ANIM_DICT_LOADED, &[u64::from(t.dict)]) {
            rt.call_void(native_id::REQUEST_ANIM_DICT, &[u64::from(t.dict)]);
            return;
        }
        let (tx, rx) = channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let t = t.clone();
        let started = std::thread::Builder::new().name("street_services_lips".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
            // SAFETY: pseudo-handle of this thread.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
            let _ = tx.send(search(&t, &cancel_bg));
        });
        self.search = started.is_ok().then_some((rx, cancel));
        self.retry_secs = RETRY_SECS;
    }
}

impl Drop for Lips {
    fn drop(&mut self) {
        self.cancel_search();
        self.give_back();
    }
}

