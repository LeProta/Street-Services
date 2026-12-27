// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Her animations: the `.zcd` files of `play\mods\street_services\animations\` take the place of the
//! game's clip dictionaries of the same name, with no archive rebuilt and no other DLL.
//!
//! The game registers each streamed file with `RegisterStreamingFile(out, handle)`. The mod's files go
//! into its raw streamer (files read from the disk), and a dictionary they replace is registered with
//! their handle instead of the archive's.
//!
//! Method and vtable offsets from vicerpf-modloader 0.2.6 (`vicerpf_mods.cpp`), MIT License,
//! Copyright (c) 2026 Ethan Aldrich.

use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::bootstrap::{install_detour, is_readable};
use crate::log_line;

/// Folder of the clips, in the mods folder.
pub const DIR: &str = "street_services\\animations";

const REGISTER_RVA: usize = 0x0258_E220;
/// `RegisterStreamingFile` up to its call of [`STORE_OF_RVA`]. The relative addresses in it are those of
/// the other constants, so equal bytes vouch for them too.
const REGISTER_BYTES: [u8; 61] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x48, 0x49, 0x89, 0xCE, 0x48, 0x8B,
    0x0D, 0xF6, 0x68, 0x34, 0x07, 0x89, 0xD6, 0xE8, 0xAF, 0xE7, 0x96, 0x02, 0x48, 0x89, 0xC7, 0x48, 0x8B, 0x00, 0x89, 0xF2, 0x48,
    0x89, 0xF9, 0xFF, 0x90, 0xC0, 0x02, 0x00, 0x00, 0x89, 0xC1, 0xE8, 0x37, 0x0A, 0x02, 0x03, 0x48, 0x85, 0xC0, 0x74,
];
/// Whole instructions the detour takes over: `push r15; push r14; push r13`.
const REGISTER_DISPLACED: usize = 6;
const REGISTRY_RVA: usize = 0x098D_4B30;
const COLLECTION_RVA: usize = 0x04EF_C9F0;
const STORE_OF_RVA: usize = 0x055A_EC90;
const REGISTER_ONE_RVA: usize = 0x0258_E470;
/// The game's own registration of one file from the disk, up to its read of [`RAW_RVA`].
const REGISTER_ONE_BYTES: [u8; 54] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x48, 0x89, 0xD1, 0xB2, 0x01, 0xE8, 0xF9, 0x9F,
    0x3D, 0xFE, 0x48, 0x85, 0xC0, 0x74, 0x64, 0x48, 0x89, 0xC3, 0x48, 0x8B, 0x00, 0x48, 0x89, 0xD9, 0xFF, 0x90, 0xD0, 0x01, 0x00,
    0x00, 0x84, 0xC0, 0x75, 0x07, 0x48, 0x8B, 0x1D, 0x1A, 0x9B, 0x63, 0x05,
];
const RAW_RVA: usize = 0x07BC_7FC0;

// Virtual functions of a collection, then of a type's store (byte offsets).
const ENTRY_INDEX: usize = 0x2A8;
const HASH32: usize = 0x2B0;
const HASH64: usize = 0x2B8;
const FILE_TYPE: usize = 0x2C0;
const COLLECTION_ID: usize = 0x3D0;
const STORE_FIND: usize = 0x10;
const STORE_WIDE: usize = 0xC8;

/// `*out` for a file the game did not take.
const REFUSED: u32 = 0x0FFF_FFFF;
/// A store's answer for a name it does not have (low 22 bits).
const NO_SLOT: u32 = 0x3F_FFFF;
/// The game copies a path into 256 bytes.
const MAX_PATH_BYTES: usize = 255;

type RegisterFn = unsafe extern "system" fn(*mut u32, u32) -> *mut u32;

/// What the module calls in the game.
struct Game {
    /// Address of the pointer to the collections' registry.
    registry: usize,
    /// Address of the pointer to the raw streamer.
    raw: usize,
    collection: unsafe extern "system" fn(usize, u32) -> usize,
    store_of: unsafe extern "system" fn(u32) -> usize,
}

struct Clip {
    name: String,
    path: CString,
    handle: u32,
    file_type: u32,
    hash: u32,
    key: u64,
    /// In the raw streamer, and not refused.
    ready: bool,
    /// Streaming index the game gave it, and its place in the store then.
    index: Option<u32>,
    slot: u32,
}

struct Clips {
    /// Collection id of the raw streamer, once the clips are in it.
    raw_id: Option<u32>,
    list: Vec<Clip>,
    /// One at least was left out.
    incomplete: bool,
}

static ORIG_REGISTER: AtomicUsize = AtomicUsize::new(0);
static GAME: OnceLock<Game> = OnceLock::new();
static CLIPS: Mutex<Clips> = Mutex::new(Clips { raw_id: None, list: Vec::new(), incomplete: false });

fn lock(clips: &Mutex<Clips>) -> MutexGuard<'_, Clips> {
    clips.lock().unwrap_or_else(|e| e.into_inner())
}

/// `false`: clips are installed but some were left out, or the game did not take them all. Their names then still lead to the
/// game's own clips (music), which must not play in their place.
pub fn usable() -> bool {
    lock(&CLIPS).usable()
}

/// Before the game starts: it registers its files right away.
pub fn install(base: usize, mods_dir: &Path) {
    let (list, incomplete) = read_dir(&mods_dir.join(DIR));
    let count = list.len();
    {
        let mut clips = lock(&CLIPS);
        (clips.list, clips.incomplete) = (list, incomplete);
    }
    if count == 0 {
        return;
    }
    if !matches(base + REGISTER_RVA, &REGISTER_BYTES, REGISTER_DISPLACED) || !matches(base + REGISTER_ONE_RVA, &REGISTER_ONE_BYTES, 0) {
        return log_line(format_args!("clips: streaming functions not recognized, {count} clips not used"));
    }
    // SAFETY: the bytes checked above hold these addresses.
    let game = unsafe {
        Game {
            registry: base + REGISTRY_RVA,
            raw: base + RAW_RVA,
            collection: std::mem::transmute::<usize, unsafe extern "system" fn(usize, u32) -> usize>(base + COLLECTION_RVA),
            store_of: std::mem::transmute::<usize, unsafe extern "system" fn(u32) -> usize>(base + STORE_OF_RVA),
        }
    };
    let _ = GAME.set(game);
    let hook = hook_register as *const () as usize;
    match unsafe { install_detour(base + REGISTER_RVA, &REGISTER_BYTES[..REGISTER_DISPLACED], &[], hook, &ORIG_REGISTER) } {
        Ok(()) => log_line(format_args!("clips: {count} read from {DIR}")),
        Err(e) => log_line(format_args!("clips: not used ({e})")),
    }
}

/// `skip`: first bytes left to `install_detour`, which accepts another mod's jump there.
fn matches(at: usize, bytes: &[u8], skip: usize) -> bool {
    // SAFETY: readable, checked first.
    is_readable(at, bytes.len()) && unsafe { std::slice::from_raw_parts((at + skip) as *const u8, bytes.len() - skip) } == &bytes[skip..]
}

/// The clips of `dir`, and whether some are missing: a file left out, or a folder without any. No folder: nothing is missing.
fn read_dir(dir: &Path) -> (Vec<Clip>, bool) {
    let Ok(files) = std::fs::read_dir(dir) else { return (Vec::new(), false) };
    let (mut list, mut found) = (Vec::new(), 0);
    for path in files.flatten().map(|f| f.path()) {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zcd")) {
            continue;
        }
        found += 1;
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let text = path.to_string_lossy().replace('/', "\\");
        if text.len() > MAX_PATH_BYTES {
            log_line(format_args!("clips: {name} left out, path longer than {MAX_PATH_BYTES} bytes"));
        } else if !is_resource_file(&path) {
            log_line(format_args!("clips: {name} left out, damaged file"));
        } else if let Ok(path) = CString::new(text) {
            list.push(Clip { name, path, handle: 0, file_type: 0, hash: 0, key: 0, ready: false, index: None, slot: NO_SLOT });
        }
    }
    let incomplete = found == 0 || list.len() < found;
    (list, incomplete)
}

/// Validates a `.zcd` header by reading only its first 16 bytes instead of the whole archive.
fn is_resource_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    let mut head = [0u8; 16];
    f.read_exact(&mut head).is_ok() && is_resource_header(&head, meta.len())
}

fn is_resource_header(head: &[u8; 16], file_len: u64) -> bool {
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    file_len > 16
        && head.starts_with(b"RSC8")
        && head[4] != 0
        && file_len == 16 + u64::from(word(8) & 0x7FFF_FFF0) + u64::from(word(12) & 0xFFFF_FFF0)
}

/// Address of the virtual function at `offset` of `obj`.
unsafe fn method(obj: usize, offset: usize) -> usize {
    unsafe { *((*(obj as *const usize) + offset) as *const usize) }
}

unsafe fn ask(obj: usize, offset: usize, handle: u32) -> u64 {
    let f: unsafe extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(method(obj, offset)) };
    unsafe { f(obj, handle) }
}

impl Clips {
    fn usable(&self) -> bool {
        !self.incomplete && self.list.iter().all(|c| c.index.is_some())
    }
}

/// Metadata needed to query a clip's store slot without holding `CLIPS` locked.
#[derive(Clone, Copy)]
struct SlotQuery {
    file_type: u32,
    hash: u32,
    key: u64,
}

impl SlotQuery {
    /// The place the store of its type has for its name.
    unsafe fn find_slot(self, game: &Game) -> u32 {
        #[repr(C)]
        struct Key {
            kind: u32,
            key: u64,
        }
        let store = unsafe { (game.store_of)(self.file_type) };
        if store == 0 {
            return NO_SLOT;
        }
        let wide: unsafe extern "system" fn(usize) -> bool = unsafe { std::mem::transmute(method(store, STORE_WIDE)) };
        let find: unsafe extern "system" fn(usize, *mut u32, *const Key) -> usize = unsafe { std::mem::transmute(method(store, STORE_FIND)) };
        let key = if unsafe { wide(store) } { Key { kind: 4, key: self.key } } else { Key { kind: 3, key: u64::from(self.hash) } };
        let mut slot = u32::MAX;
        unsafe { find(store, &mut slot, &key) };
        slot & NO_SLOT
    }
}

enum Answer {
    /// Not one of ours.
    Game,
    /// Already registered.
    Known(u32),
    /// Position in the list, handle to register instead, and store query metadata.
    Ours(usize, u32, SlotQuery),
}

/// Registers every clip in the raw streamer without holding `clips` locked during game calls.
unsafe fn ensure_prepared(game: &Game, clips: &Mutex<Clips>) -> Option<u32> {
    let paths: Vec<(String, CString)> = {
        let guard = lock(clips);
        if let Some(id) = guard.raw_id {
            return Some(id);
        }
        guard.list.iter().map(|c| (c.name.clone(), c.path.clone())).collect()
    };
    let raw = unsafe { *(game.raw as *const usize) };
    if raw == 0 {
        return None;
    }
    let id_fn: unsafe extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(method(raw, COLLECTION_ID)) };
    let add: unsafe extern "system" fn(usize, *const std::ffi::c_char) -> u64 = unsafe { std::mem::transmute(method(raw, ENTRY_INDEX)) };
    let id = unsafe { id_fn(raw) };
    let mut prepared = Vec::with_capacity(paths.len());
    for (name, path) in &paths {
        let raw_entry = unsafe { add(raw, path.as_ptr()) };
        if raw_entry >= u64::from(u16::MAX) {
            log_line(format_args!("clips: {name} refused by the raw streamer"));
            prepared.push((0u32, 0u32, 0u32, 0u64, false));
            continue;
        }
        let handle = id << 16 | (raw_entry as u32);
        let file_type = unsafe { ask(raw, FILE_TYPE, handle) } as u32;
        let hash = unsafe { ask(raw, HASH32, handle) } as u32;
        let key = unsafe { ask(raw, HASH64, handle) };
        prepared.push((handle, file_type, hash, key, hash != 0));
    }
    let mut guard = lock(clips);
    if let Some(existing) = guard.raw_id {
        return Some(existing);
    }
    guard.raw_id = Some(id);
    for (c, (handle, file_type, hash, key, ready)) in guard.list.iter_mut().zip(prepared) {
        (c.handle, c.file_type, c.hash, c.key, c.ready) = (handle, file_type, hash, key, ready);
    }
    Some(id)
}

unsafe fn answer(game: &Game, clips: &Mutex<Clips>, handle: u32) -> Answer {
    let Some(raw_id) = (unsafe { ensure_prepared(game, clips) }) else {
        return Answer::Game;
    };
    if raw_id == (handle >> 16) {
        return Answer::Game;
    }
    // Call game streaming methods completely outside `CLIPS` lock to prevent re-entrancy deadlocks.
    let from = unsafe { (game.collection)(*(game.registry as *const usize), handle) };
    if from == 0 {
        return Answer::Game;
    }
    // The hash only for a type of ours: the models alone are over a hundred thousand files.
    let file_type = unsafe { ask(from, FILE_TYPE, handle) } as u32;
    let type_known = lock(clips).list.iter().any(|c| c.ready && c.file_type == file_type);
    if !type_known {
        return Answer::Game;
    }
    let hash = unsafe { ask(from, HASH32, handle) } as u32;
    let found = {
        let guard = lock(clips);
        guard
            .list
            .iter()
            .position(|c| c.ready && c.file_type == file_type && c.hash == hash)
            .map(|i| {
                let c = &guard.list[i];
                (i, c.handle, c.index, c.slot, SlotQuery { file_type: c.file_type, hash: c.hash, key: c.key })
            })
    };
    let Some((i, ours, index, slot, query)) = found else { return Answer::Game };
    // The game stops when a name it is using is registered again, and drops some files when a save is loaded.
    match index {
        Some(idx) if slot != NO_SLOT && unsafe { query.find_slot(game) } == slot => Answer::Known(idx),
        _ => Answer::Ours(i, ours, query),
    }
}

/// `clips` is never locked while any game streaming function runs.
unsafe fn register(game: &Game, clips: &Mutex<Clips>, orig: RegisterFn, out: *mut u32, handle: u32) {
    let (i, ours, query) = match unsafe { answer(game, clips, handle) } {
        Answer::Game => {
            unsafe { orig(out, handle) };
            return;
        }
        Answer::Known(index) => return unsafe { *out = index },
        Answer::Ours(i, ours, query) => (i, ours, query),
    };
    // The result is in `*out`: what the function returns means nothing.
    unsafe { orig(out, ours) };
    let index = unsafe { *out };
    let fallback_out = if index == REFUSED {
        unsafe { orig(out, handle) };
        unsafe { *out }
    } else {
        index
    };
    let new_slot = if index != REFUSED { unsafe { query.find_slot(game) } } else { NO_SLOT };
    let mut clips = lock(clips);
    let c = &mut clips.list[i];
    if index != REFUSED {
        c.index = Some(index);
        c.slot = new_slot;
    } else if fallback_out != REFUSED {
        // The game took its own file and not this one.
        (c.ready, c.index) = (false, None);
        return log_line(format_args!("clips: {} refused by the game, its own clip stays", c.name));
    } else {
        return;
    }
    let placed = clips.list.iter().filter(|c| c.index.is_some()).count();
    if placed == clips.list.len() {
        crate::log_once(crate::clips::PLACED_TAG, format_args!("clips: all {placed} in place of the game's"));
    }
}

const PLACED_TAG: u64 = 0x5353_434C_4950_5331;

unsafe extern "system" fn hook_register(out: *mut u32, handle: u32) -> *mut u32 {
    // SAFETY: set by `install_detour` before the jump here is written.
    let orig: RegisterFn = unsafe { std::mem::transmute(ORIG_REGISTER.load(Ordering::Acquire)) };
    match GAME.get() {
        Some(game) => unsafe { register(game, &CLIPS, orig, out, handle) },
        None => {
            unsafe { orig(out, handle) };
        }
    }
    out
}

