// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Real-time PCM output of the voice lines (`waveOut`, one worker thread).
//!
//! The script thread only queues requests and writes the wanted mix of the current line into a
//! [`LiveMix`]. The worker renders ~20 ms chunks and glides to that mix inside each chunk, so gain,
//! pan, filters and echo follow the camera, the car, the place and the NPC while she speaks.
//!
//! No tick from the script thread (pause menu, hitch) holds the line in silence: the game stops the
//! mods while it is paused, so nobody could ask the worker to stop.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::log_line;

/// Low-pass coefficient used when muffled (~1.4 kHz corner at 48 kHz).
const MUFFLE_ALPHA: f32 = 0.17;
/// Calibration of `[voices] volume = 1.0` against the game's ambient speech. The NPC banks sit 1.2 dB
/// above Jason and Lucia: one value fits both.
const REFERENCE_GAIN_SCALE: f32 = 0.68;

// Measured on the voices of the game (`docs/TECHNIQUE.md`). Low-pass coefficients are those of 48 kHz.
/// A closed room: two low-passes in a row, a share that leaks through them, and the level lost.
const WALL_ALPHA: f32 = 0.102;
const WALL_LEAK: f32 = 0.09;
const WALL_GAIN: f32 = 0.75;
/// Highs lost with the distance, beyond the first metres.
const AIR_PER_M: f32 = 0.07;
const AIR_FROM_M: f32 = 2.0;
/// A door, a corner or a tunnel mouth changes the voice in this time.
const TRANSITION_SECS: f32 = 0.5;
/// Echo of a room or a tunnel against the direct voice, at any distance: -10 dB, -16 dB for the highs.
const ECHO_LEVEL: f32 = 0.31;
const ECHO_HIGHS: f32 = 0.5;
const ECHO_LOW_ALPHA: f32 = 0.145;
/// Nothing comes back before 28 ms.
const ECHO_DELAYS_MS: [f32; 8] = [28.1, 31.7, 35.3, 39.1, 43.7, 49.3, 55.1, 61.3];

/// How a line reaches the listener.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mix {
    /// Linear gain (`0.0..=1.0`).
    pub gain: f32,
    /// `-1.0` = hard left, `+1.0` = hard right.
    pub pan: f32,
    /// Heard through the closed car (low-pass): `0.0` = not at all, `1.0` = fully.
    pub muffled: f32,
    /// Distance the highs are lost over (m).
    pub air_m: f32,
    /// Walls in between: `0.0` = clear view, `1.0` = closed room.
    pub wall: f32,
    /// Level the place leaves (linear).
    pub dim: f32,
    /// Decay (-60 dB) of the echo of the place, `0.0` = no echo.
    pub echo_secs: f32,
}

impl Mix {
    /// Nothing between the voice and the ear.
    pub const fn direct(gain: f32, pan: f32) -> Self {
        Self { gain, pan, muffled: 0.0, air_m: 0.0, wall: 0.0, dim: 1.0, echo_secs: 0.0 }
    }

    /// Lines below this gain are skipped (silence: no native fallback).
    const MIN_AUDIBLE_GAIN: f32 = 0.03;

    pub fn is_audible(self) -> bool {
        self.gain >= Self::MIN_AUDIBLE_GAIN
    }
}

/// Milliseconds since the first call (heartbeat clock).
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Wanted mix of one line, shared with the worker.
#[derive(Debug)]
pub struct LiveMix {
    mix: Mutex<Mix>,
    /// The device has its first samples.
    started: AtomicBool,
    /// Last sign of life of the script thread (`now_ms`).
    beat: AtomicU64,
}

impl LiveMix {
    pub fn new(mix: Mix) -> Self {
        Self { mix: Mutex::new(mix), started: AtomicBool::new(false), beat: AtomicU64::new(now_ms()) }
    }

    pub fn set(&self, mix: Mix) {
        *self.mix.lock().unwrap_or_else(PoisonError::into_inner) = mix;
    }

    pub fn get(&self) -> Mix {
        *self.mix.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start(&self) {
        self.started.store(true, Ordering::Release);
    }

    pub fn has_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn beat(&self) {
        self.beat.store(now_ms(), Ordering::Relaxed);
    }

    fn silent_for_ms(&self) -> u64 {
        now_ms().saturating_sub(self.beat.load(Ordering::Relaxed))
    }
}

/// `(data_start, data_end, channels, sample rate)` of a 16-bit PCM RIFF/WAVE buffer; the end never
/// exceeds the buffer, whatever the header of a truncated file says.
fn pcm16_data_chunk(buf: &[u8]) -> Option<(usize, usize, u16, u32)> {
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return None;
    }
    let mut fmt: Option<(u16, u32)> = None;
    let mut pos = 12usize;
    while pos + 8 <= buf.len() {
        let id = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        let size = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        let body = pos + 8;
        let end = body.saturating_add(size).min(buf.len());
        if &id == b"fmt " && end >= body + 16 {
            let format = u16::from_le_bytes([buf[body], buf[body + 1]]);
            let channels = u16::from_le_bytes([buf[body + 2], buf[body + 3]]);
            let rate = u32::from_le_bytes([buf[body + 4], buf[body + 5], buf[body + 6], buf[body + 7]]);
            let bits = u16::from_le_bytes([buf[body + 14], buf[body + 15]]);
            fmt = (format == 1 && bits == 16).then_some((channels, rate));
        } else if &id == b"data" {
            return fmt.map(|(c, r)| (body, end, c, r));
        }
        pos = body.saturating_add(size + (size & 1));
    }
    None
}

/// Left / right gain, low-pass coefficients (`1.0` = transparent) and gain of the echo.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Gains {
    l: f32,
    r: f32,
    cabin: f32,
    air: f32,
    wall: f32,
    echo: f32,
}

impl Gains {
    /// Nothing heard any more, filters as they are.
    fn silent(self) -> Self {
        Self { l: 0.0, r: 0.0, echo: 0.0, ..self }
    }
}

/// Equal-power pan, unity on both sides at the center. The echo has the level of the voice it comes from.
fn gains_of(mix: Mix) -> Gains {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let part = |v: f32| finite(v).clamp(0.0, 1.0);
    let g = part(mix.gain) * REFERENCE_GAIN_SCALE * part(mix.dim) * WALL_GAIN.powf(part(mix.wall));
    let theta = (finite(mix.pan).clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let side = |v: f32| (v * std::f32::consts::SQRT_2 * g).clamp(0.0, 1.0);
    Gains {
        l: side(theta.cos()),
        r: side(theta.sin()),
        cabin: MUFFLE_ALPHA.powf(part(mix.muffled)),
        air: 1.0 / (1.0 + AIR_PER_M * (finite(mix.air_m) - AIR_FROM_M).max(0.0)),
        wall: WALL_ALPHA.powf(part(mix.wall)),
        echo: if mix.echo_secs > 0.0 { g } else { 0.0 },
    }
}

/// Echo of a closed place: delay lines that feed each other. Level independent of the decay.
struct Echo {
    /// Single flat ring buffer backing all 8 delay lines (avoids 8 heap allocations + 16 modulos/sample).
    buf: Vec<f32>,
    offsets: [usize; 8],
    lens: [usize; 8],
    cursors: [usize; 8],
    feedback: [f32; 8],
    last_decay: f32,
    low_alpha: f32,
    level: f32,
    low: f32,
}

impl Echo {
    fn new(rate: u32) -> Self {
        let lens = ECHO_DELAYS_MS.map(|ms| ((ms * rate as f32 / 1_000.0) as usize).max(1));
        let mut offsets = [0usize; 8];
        let mut total = 0usize;
        for i in 0..8 {
            offsets[i] = total;
            total += lens[i];
        }
        let low_alpha = 1.0 - (1.0 - ECHO_LOW_ALPHA).powf(48_000.0 / rate as f32);
        Self {
            buf: vec![0.0; total],
            offsets,
            lens,
            cursors: [0; 8],
            feedback: [0.0; 8],
            last_decay: -1.0,
            low_alpha,
            level: 0.0,
            low: 0.0,
        }
    }

    fn set_decay(&mut self, secs: f32) {
        let secs = if secs.is_finite() { secs.clamp(0.05, 4.0) } else { 0.55 };
        if (secs - self.last_decay).abs() < 1e-4 {
            return;
        }
        self.last_decay = secs;
        self.feedback = ECHO_DELAYS_MS.map(|ms| 10f32.powf(-3.0 * ms / 1_000.0 / secs));
        // Energy of the whole tail for one sample in: `kept / (1 - kept)`.
        let kept = (self.feedback.iter().map(|g| g * g).sum::<f32>() / 8.0).clamp(1e-6, 1.0 - 1e-6);
        self.level = ECHO_LEVEL * ((1.0 - kept) / kept).sqrt();
    }

    /// Left and right echo once `x` has come in.
    fn next(&mut self, x: f32) -> [f32; 2] {
        self.low += self.low_alpha * (x - self.low);
        let input = (ECHO_HIGHS * x + (1.0 - ECHO_HIGHS) * self.low) / 8f32.sqrt();
        let mut back = [0.0; 8];
        for i in 0..8 {
            back[i] = self.buf[self.offsets[i] + self.cursors[i]] * self.feedback[i];
        }
        let mean = back.iter().sum::<f32>() / 4.0;
        for i in 0..8 {
            let cur = self.cursors[i];
            self.buf[self.offsets[i] + cur] = input + back[i] - mean;
            let next = cur + 1;
            self.cursors[i] = if next == self.lens[i] { 0 } else { next };
        }
        // The two ears share half of what they hear.
        let both = back[0] - back[1] + back[2] - back[3] + back[4] - back[5];
        let one = back[6] - back[7];
        [(both + one) * self.level, (both - one) * self.level]
    }
}

/// One decoded line and its position.
struct Line {
    pcm: Vec<i16>,
    channels: usize,
    rate: u32,
    /// Next frame.
    pos: usize,
    cabin: [f32; 2],
    air: [f32; 2],
    wall: [[f32; 2]; 2],
    cur: Gains,
    /// The mix heard now: the place changes slowly (`TRANSITION_SECS`).
    now: Mix,
    /// `0.0..=1.0`: how far the echo has come in.
    echo_in: f32,
    echo: Option<Echo>,
}

impl Line {
    /// Strict: PCM16, mono or stereo, 8-192 kHz. The samples are copied out of the bytes really read.
    fn decode(buf: &[u8], mix: Mix) -> Option<Self> {
        let (body, end, channels, rate) = pcm16_data_chunk(buf)?;
        if !(1..=2).contains(&channels) || !(8_000..=192_000).contains(&rate) {
            return None;
        }
        let pcm = buf[body..end].as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect();
        let finite_or = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        let clean = Mix {
            gain: finite_or(mix.gain, 0.0).clamp(0.0, 1.0),
            pan: finite_or(mix.pan, 0.0).clamp(-1.0, 1.0),
            muffled: finite_or(mix.muffled, 0.0).clamp(0.0, 1.0),
            air_m: finite_or(mix.air_m, 0.0).max(0.0),
            wall: finite_or(mix.wall, 0.0).clamp(0.0, 1.0),
            dim: finite_or(mix.dim, 1.0).clamp(0.0, 1.0),
            echo_secs: if mix.echo_secs.is_finite() && mix.echo_secs > 0.0 { mix.echo_secs.clamp(0.05, 4.0) } else { 0.0 },
        };
        let mut line = Self {
            pcm,
            channels: usize::from(channels),
            rate,
            pos: 0,
            cabin: [0.0; 2],
            air: [0.0; 2],
            wall: [[0.0; 2]; 2],
            cur: gains_of(clean),
            now: clean,
            echo_in: if clean.echo_secs > 0.0 { 1.0 } else { 0.0 },
            echo: None,
        };
        line.cur = line.toward(clean);
        Some(line)
    }

    fn frames(&self) -> usize {
        self.pcm.len() / self.channels
    }

    /// The line and its echo are over.
    fn is_over(&self) -> bool {
        let tail = if self.echo.is_some() { self.now.echo_secs * self.rate as f32 } else { 0.0 };
        self.pos >= self.frames() + tail as usize
    }

    /// Gains of the next chunk on the way to `mix`: gain, pan and distance at once, the place little by little.
    fn toward(&mut self, mix: Mix) -> Gains {
        let step = 1.0 / (TRANSITION_SECS * CHUNKS_PER_SEC as f32);
        let slide = |from: f32, to: f32| if to.is_finite() { from + (to - from).clamp(-step, step) } else { from };
        let echoes = mix.echo_secs.is_finite() && mix.echo_secs > 0.0;
        self.echo_in = slide(self.echo_in, if echoes { 1.0 } else { 0.0 });
        self.now = Mix {
            muffled: slide(self.now.muffled, mix.muffled),
            wall: slide(self.now.wall, mix.wall),
            dim: slide(self.now.dim, mix.dim),
            // An echo that fades out keeps its decay.
            echo_secs: if echoes { mix.echo_secs.clamp(0.05, 4.0) } else if self.echo_in > 0.0 { self.now.echo_secs } else { 0.0 },
            ..mix
        };
        if self.now.echo_secs > 0.0 {
            self.echo.get_or_insert_with(|| Echo::new(self.rate)).set_decay(self.now.echo_secs);
        } else {
            self.echo = None;
        }
        let g = gains_of(self.now);
        let at_rate = |alpha: f32| 1.0 - (1.0 - alpha).powf(48_000.0 / self.rate as f32);
        Gains { cabin: at_rate(g.cabin), air: at_rate(g.air), wall: at_rate(g.wall), echo: g.echo * self.echo_in, ..g }
    }

    /// Fills `out` (interleaved stereo) with the next frames, gliding to `target`; past the end, the echo alone.
    fn render(&mut self, target: Gains, out: &mut [i16]) {
        let frames = (out.len() / 2).max(1) as f32;
        let step = |to: f32, from: f32| (to - from) / frames;
        let step = Gains {
            l: step(target.l, self.cur.l),
            r: step(target.r, self.cur.r),
            cabin: step(target.cabin, self.cur.cabin),
            air: step(target.air, self.cur.air),
            wall: step(target.wall, self.cur.wall),
            echo: step(target.echo, self.cur.echo),
        };
        for frame in out.as_chunks_mut::<2>().0 {
            self.cur.l += step.l;
            self.cur.r += step.r;
            self.cur.cabin += step.cabin;
            self.cur.air += step.air;
            self.cur.wall += step.wall;
            self.cur.echo += step.echo;
            let at = self.pos * self.channels;
            let mut heard = match self.pcm.get(at..at + self.channels) {
                Some(&[x]) => [f32::from(x); 2],
                Some(&[l, r]) => [f32::from(l), f32::from(r)],
                _ => [0.0; 2],
            };
            self.pos += 1;
            for (ear, x) in heard.iter_mut().enumerate() {
                let [near, far] = &mut self.wall[ear];
                self.cabin[ear] += self.cur.cabin * (*x - self.cabin[ear]);
                self.air[ear] += self.cur.air * (self.cabin[ear] - self.air[ear]);
                *near += self.cur.wall * (self.air[ear] - *near);
                *far += self.cur.wall * (*near - *far);
                *x = *far + WALL_LEAK * (self.air[ear] - *far);
            }
            let echo = self.echo.as_mut().map_or([0.0; 2], |e| e.next((heard[0] + heard[1]) / 2.0));
            for ((s, g), (x, e)) in frame.iter_mut().zip([self.cur.l, self.cur.r]).zip(heard.into_iter().zip(echo)) {
                *s = (x * g + e * self.cur.echo).round().clamp(-32768.0, 32767.0) as i16;
            }
        }
        self.cur = target;
    }
}

/// What the worker writes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Play,
    /// Fade to silence in one chunk, then end the line.
    End,
    /// Fade to silence in one chunk, then wait for the script thread.
    Hold,
    /// Held: nothing to write.
    Wait,
}

/// No tick for this long: the game is paused or hangs.
const STALE_MS: u64 = 250;
/// A line held longer than this is dropped.
const HOLD_MAX_MS: u64 = 2_000;

fn next_step(stopped: bool, over: bool, held: bool, silent_ms: u64) -> Next {
    if stopped || over || silent_ms > HOLD_MAX_MS {
        Next::End
    } else if silent_ms <= STALE_MS {
        Next::Play
    } else if held {
        Next::Wait
    } else {
        Next::Hold
    }
}

enum Request {
    Play(PlayRequest),
    Stop,
}

struct PlayRequest {
    path: PathBuf,
    mix: Arc<LiveMix>,
    generation: u64,
}

/// Incremented by every stop: the worker ends the lines asked for before it.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static WORKER: OnceLock<Mutex<Sender<Request>>> = OnceLock::new();

/// Queues `path`; `false` when the worker cannot run.
pub fn play(path: PathBuf, mix: Arc<LiveMix>) -> bool {
    let req = PlayRequest { path, mix, generation: GENERATION.load(Ordering::Acquire) };
    worker().is_some_and(|w| w.lock().is_ok_and(|tx| tx.send(Request::Play(req)).is_ok()))
}

/// Drops every line asked for so far; the worker fades the current one out. Never blocks.
pub fn stop() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some(w) = WORKER.get()
        && let Ok(tx) = w.lock()
    {
        let _ = tx.send(Request::Stop);
    }
}

fn worker() -> Option<&'static Mutex<Sender<Request>>> {
    if let Some(w) = WORKER.get() {
        return Some(w);
    }
    let (tx, rx) = channel::<Request>();
    std::thread::Builder::new()
        .name("street_services_voice".into())
        .spawn(move || run(&rx))
        .inspect_err(|e| log_line(format_args!("voice: thread not started: {e}")))
        .ok()?;
    let _ = WORKER.set(Mutex::new(tx));
    WORKER.get()
}

/// Wait between two looks at the output while a line plays.
const POLL: Duration = Duration::from_millis(5);
/// Keep an idle `WaveOut` open briefly between back-to-back dialogue lines, then close so newly
/// plugged headsets are still picked up automatically.
const IDLE_CLOSE: Duration = Duration::from_secs(6);
/// A buffer lasts 20 ms: with none given back for this long, the device is gone.
const STALL: Duration = Duration::from_secs(1);

fn run(rx: &Receiver<Request>) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    // SAFETY: pseudo-handle of this thread. A late chunk is an audible gap.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let mut active: Option<Player> = None;
    let mut idle_out: Option<(u32, WaveOut, Instant)> = None;
    let mut next: Option<PlayRequest> = None;
    loop {
        let msg = if active.is_some() {
            rx.recv_timeout(POLL)
        } else if let Some((_, _, since)) = &idle_out {
            let left = IDLE_CLOSE.saturating_sub(since.elapsed());
            if left.is_zero() {
                idle_out = None;
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(left)
            }
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match msg {
            Ok(Request::Play(req)) => next = Some(req),
            Ok(Request::Stop) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let Some(p) = active.as_mut()
            && !p.pump(next.is_some())
        {
            if let Some(done) = active.take()
                && done.out.is_idle()
            {
                idle_out = Some((done.line.rate, done.out, Instant::now()));
            }
        }
        if active.is_none()
            && idle_out.as_ref().is_some_and(|(_, _, since)| since.elapsed() >= IDLE_CLOSE)
        {
            idle_out = None;
        }
        // One line at a time: the current one has faded out first.
        if active.is_none()
            && let Some(req) = next.take()
        {
            let reuse = idle_out.take();
            active = Player::start(&req, reuse.map(|(r, o, _)| (r, o)));
            if let Some(p) = active.as_mut()
                && !p.pump(false)
            {
                if let Some(done) = active.take()
                    && done.out.is_idle()
                {
                    idle_out = Some((done.line.rate, done.out, Instant::now()));
                }
            }
        }
    }
}

/// A line on the output device.
struct Player {
    line: Line,
    mix: Arc<LiveMix>,
    generation: u64,
    out: WaveOut,
    ended: bool,
    held: bool,
    /// Last buffer queued, or last time none was.
    moved: Instant,
}

impl Player {
    fn start(req: &PlayRequest, reuse: Option<(u32, WaveOut)>) -> Option<Self> {
        if req.generation != GENERATION.load(Ordering::Acquire) {
            return None;
        }
        let buf = std::fs::read(&req.path)
            .inspect_err(|e| log_line(format_args!("voice: {} not read: {e}", req.path.display())))
            .ok()?;
        let Some(line) = Line::decode(&buf, req.mix.get()) else {
            log_line(format_args!("voice: {} is not a PCM16 WAV, skipped", req.path.display()));
            return None;
        };
        let out = match reuse {
            Some((rate, out)) if rate == line.rate => out,
            _ => WaveOut::open(line.rate)?,
        };
        Some(Self { line, mix: req.mix.clone(), generation: req.generation, out, ended: false, held: false, moved: Instant::now() })
    }

    /// Refills the free buffers. `false` once the line is over and heard, or the device is gone.
    fn pump(&mut self, replaced: bool) -> bool {
        while let Some(i) = self.out.free_slot() {
            if self.ended {
                break;
            }
            let stopped = replaced || self.generation != GENERATION.load(Ordering::Acquire);
            let step = next_step(stopped, self.line.is_over(), self.held, self.mix.silent_for_ms());
            let (target, playing) = match step {
                Next::Wait => break,
                Next::Play => {
                    self.held = false;
                    (self.line.toward(self.mix.get()), true)
                }
                Next::End => {
                    // Never emit a 20 ms blip or signal `mix.start()` if cancelled before first play or already silenced.
                    if self.held || !self.mix.has_started() {
                        self.ended = true;
                        break;
                    }
                    self.held = true;
                    self.ended = true;
                    (self.line.cur.silent(), false)
                }
                Next::Hold => {
                    if !self.held && !stopped && !self.line.is_over() {
                        log_line(format_args!("voice: silenced, the game stopped ticking"));
                    }
                    self.held = true;
                    (self.line.cur.silent(), false)
                }
            };
            self.line.render(target, self.out.buffer(i));
            if !self.out.submit(i) {
                return false;
            }
            self.moved = Instant::now();
            if playing {
                self.mix.start();
            }
        }
        if self.out.is_idle() {
            self.moved = Instant::now();
            return !self.ended;
        }
        if self.moved.elapsed() > STALL {
            log_line(format_args!("voice: the audio output stopped answering, line dropped"));
            return false;
        }
        true
    }
}

/// Chunks queued on the device: 4 x 20 ms rides out a late wake-up and stays under the 100 ms a
/// listener would notice when the camera turns.
const SLOTS: usize = 4;
const CHUNKS_PER_SEC: u32 = 50;

/// `waveOut` device, 16-bit stereo, with its fixed ring of buffers.
struct WaveOut {
    handle: windows_sys::Win32::Media::Audio::HWAVEOUT,
    slots: std::mem::ManuallyDrop<Box<[Slot; SLOTS]>>,
}

/// The driver keeps the address of `hdr` and of the samples until the buffer is given back: both live
/// in heap memory that is neither moved nor resized before `Drop`. Aligned, as `WAVEHDR` is packed.
#[repr(C, align(16))]
struct Slot {
    hdr: windows_sys::Win32::Media::Audio::WAVEHDR,
    pcm: Vec<i16>,
    queued: bool,
}

const HDR_SIZE: u32 = size_of::<windows_sys::Win32::Media::Audio::WAVEHDR>() as u32;

impl WaveOut {
    /// Opens the current default device (so a headset plugged in meanwhile is used by the next line).
    fn open(rate: u32) -> Option<Self> {
        use windows_sys::Win32::Media::Audio::{
            CALLBACK_NULL, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, waveOutOpen, waveOutPrepareHeader,
        };
        let fmt = WAVEFORMATEX {
            wFormatTag: 1, // WAVE_FORMAT_PCM
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = std::ptr::null_mut();
        // SAFETY: `handle` and `fmt` outlive the call; no callback.
        let err = unsafe { waveOutOpen(&raw mut handle, WAVE_MAPPER, &raw const fmt, 0, 0, CALLBACK_NULL) };
        if err != 0 {
            log_line(format_args!("voice: no audio output (waveOutOpen error {err})"));
            return None;
        }
        let samples = (rate / CHUNKS_PER_SEC) as usize * 2;
        let slots = Box::new([(); SLOTS].map(|()| Slot {
            hdr: WAVEHDR::default(),
            pcm: vec![0; samples],
            queued: false,
        }));
        let mut out = Self { handle, slots: std::mem::ManuallyDrop::new(slots) };
        for s in out.slots.iter_mut() {
            s.hdr.lpData = s.pcm.as_mut_ptr().cast();
            s.hdr.dwBufferLength = (samples * 2) as u32;
            // SAFETY: header and samples stay in place until `Drop` unprepares them.
            let err = unsafe { waveOutPrepareHeader(out.handle, &raw mut s.hdr, HDR_SIZE) };
            if err != 0 {
                log_line(format_args!("voice: no audio buffer (waveOutPrepareHeader error {err})"));
                return None;
            }
        }
        Some(out)
    }

    /// The driver finished with slot `i` (or never had it).
    fn is_free(&self, i: usize) -> bool {
        use windows_sys::Win32::Media::Audio::WHDR_DONE;
        let s = &self.slots[i];
        if !s.queued {
            return true;
        }
        // SAFETY: aligned (see `Slot`); volatile + Acquire fence prevents `pcm` writes from reordering before `WHDR_DONE`.
        let done = unsafe { (&raw const s.hdr.dwFlags).read_volatile() } & WHDR_DONE != 0;
        if done {
            std::sync::atomic::fence(Ordering::Acquire);
        }
        done
    }

    fn free_slot(&self) -> Option<usize> {
        (0..SLOTS).find(|&i| self.is_free(i))
    }

    fn is_idle(&self) -> bool {
        (0..SLOTS).all(|i| self.is_free(i))
    }

    /// Samples of slot `i`, which must be free.
    fn buffer(&mut self, i: usize) -> &mut [i16] {
        debug_assert!(self.is_free(i));
        &mut self.slots[i].pcm
    }

    fn submit(&mut self, i: usize) -> bool {
        use windows_sys::Win32::Media::Audio::waveOutWrite;
        let s = &mut self.slots[i];
        // SAFETY: prepared header of this device, not queued.
        s.queued = unsafe { waveOutWrite(self.handle, &raw mut s.hdr, HDR_SIZE) } == 0;
        s.queued
    }
}

impl Drop for WaveOut {
    fn drop(&mut self) {
        use windows_sys::Win32::Media::Audio::{waveOutClose, waveOutReset, waveOutUnprepareHeader};
        // SAFETY: the reset gives every buffer back before they are unprepared and freed. A device that is gone may
        // still write to the ones it kept: these are never freed.
        unsafe {
            waveOutReset(self.handle);
            let idle = self.is_idle();
            for s in self.slots.iter_mut() {
                waveOutUnprepareHeader(self.handle, &raw mut s.hdr, HDR_SIZE);
            }
            waveOutClose(self.handle);
            if idle {
                std::mem::ManuallyDrop::drop(&mut self.slots);
            }
        }
    }
}

