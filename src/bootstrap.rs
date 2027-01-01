// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Standalone self-bootstrap, safe memory/detour layer, native dispatcher,
//! script-thread tick election, native prompt literal text bridge, and read-only entity pool scanner
//! for `street_services.dll`.
//!
//! Zero VISE / zero VISF (`xinput1_4.dll`, `vise_core.dll`, `ViceHook.dll`, `bbc_mods.dll`
//! are never imported, loaded, or required).
//!
//! Coexistence guarantees:
//! - Skips the launcher and `bbc-mod-manager.exe` in `DllMain`.
//! - Finds the game whether it is mapped before this DLL (scan) or after it (Windows' own DLL notification),
//!   whatever loader maps it and with whatever call.
//! - Zero blocking I/O in `DllMain`.
//! - Never writes to `mainCRTStartup` (`+0x056A_1EC8`): other loaders refuse the game unless its 14 bytes are
//!   the original ones. The one-shot trampoline is on `__scrt_common_main_seh` (`+0x056A_1D54`), where
//!   `mainCRTStartup` jumps, and chains with a detour that is already there.
//! - Detours ONLY `PLAYER_PED_ID` (`+0x0450_4480`, verified 7-byte prologue) for once-per-frame
//!   script-thread execution.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::hash::{BuildHasherDefault, Hasher};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HMODULE, HWND};
use windows_sys::Win32::System::Diagnostics::Debug::{FlushInstructionCache, ReadProcessMemory};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, PAGE_WRITECOPY, VirtualAlloc, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId,
};

use crate::log_line;

// ============================================================================
// Verified constants of the game's executable
//   BLAKE3:  b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93
//   SHA-256: e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993
//   PE Timestamp: 0x6AF7_83D4 (1794606036) | SizeOfImage: 0x0B06_D000
// ============================================================================

pub const TITLE_TIMESTAMP: u32 = 0x6AF7_83D4;
pub const TITLE_SIZE_OF_IMAGE: u32 = 0x0B06_D000;

/// Verified `mainCRTStartup` RVA in the game's executable.
pub const TITLE_ENTRY_RVA: usize = 0x056A_1EC8;
const TITLE_ENTRY_BYTES: [u8; 14] = [
    0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
    0xE8, 0x0B, 0x00, 0x00, 0x00, // call __security_init_cookie
    0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
    0xE9, // jmp __scrt_common_main_seh
];
/// Verified 16 bytes immediately following `TITLE_ENTRY_RVA + 14` so we can verify
/// the image even when another mod already wrote `FF 25` over `[0..14]`.
const TITLE_POST_ENTRY_BYTES: [u8; 16] = [
    0x7A, 0xFE, 0xFF, 0xFF, 0xCC, 0xCC, 0x48, 0x89,
    0x5C, 0x24, 0x20, 0x55, 0x48, 0x8B, 0xEC, 0x48,
];

/// Verified `__scrt_common_main_seh` RVA: only `mainCRTStartup` leads there, with its last jump.
const TITLE_MAIN_RVA: usize = 0x056A_1D54;
/// Nothing relative to RIP, and no branch of the game lands inside. The 14th byte is in the middle of
/// `mov ecx, 1`, which ends at `TITLE_MAIN_DISPLACED`: these bytes are put back before they run.
const TITLE_MAIN_BYTES: [u8; 14] = [
    0x48, 0x89, 0x5C, 0x24, 0x08, // mov [rsp+8], rbx
    0x57, // push rdi
    0x48, 0x83, 0xEC, 0x30, // sub rsp, 0x30
    0xB9, 0x01, 0x00, 0x00, // mov ecx, 1
];
/// Verified 16 bytes immediately following `TITLE_MAIN_RVA + 14`.
const TITLE_POST_MAIN_BYTES: [u8; 16] = [
    0x00, 0xE8, 0x28, 0xB9, 0xF3, 0xFF, 0x84, 0xC0,
    0x0F, 0x84, 0x30, 0x01, 0x00, 0x00, 0x40, 0x32,
];
/// Length of the whole instructions under the 14-byte jump.
const TITLE_MAIN_DISPLACED: usize = 15;

/// Verified `PLAYER_PED_ID` native handler RVA & 7-byte prologue (`push rsi; push rdi; push rbx; sub rsp, 0x30`).
pub const RVA_PLAYER_PED_ID_NATIVE: usize = 0x0450_4480;
const PLAYER_PED_ID_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30];

/// Verified global pool headers in `.data`.
pub const RVA_PED_POOL: usize = 0x0ABB_6918;
pub const RVA_VEHICLE_POOL: usize = 0x0ABB_E8C8;

/// Verified `CEntity` / `CBaseModelInfo` field offsets.
pub const ENT_MODEL_INFO_OFF: usize = 0x20;
pub const ENT_TYPE_OFF: usize = 0x30;
/// Forward vector `(fx, fy, fz, _)`, read directly by `GET_ENTITY_FORWARD_VECTOR` (`+0x5DAB210`).
pub const ENT_FORWARD_OFF: usize = 0x50;
pub const ENT_POS_OFF: usize = 0x70;
pub const MI_KEY64_OFF: usize = 0x60;
pub const ENTITY_TYPE_PED: u8 = 3;
const SECTOR_SIZE: f32 = 32.0;

/// Verified native-lock + UI prompt literal-text chain RVAs (verified byte-for-byte in `.text`).
/// Bottom-center HUD objective helpers were intentionally removed so the mod never draws or clears
/// mission objectives on screen.
pub const RVA_OBJ_NATIVE_LOCK: usize = 0x0AAD_44E0;
pub const RVA_OBJ_LOCK_FN: usize = 0x0000_4B40;
pub const RVA_OBJ_UNLOCK_FN: usize = 0x04D9_DAB0;
/// `CScriptHudPrompt* lookup(int32 handle)` called by `HUD::_UI_PROMPT_SET_TEXT_HASH` (`+0x450BFB0`).
pub const RVA_PROMPT_LOOKUP_FN: usize = 0x029E_8D30;
/// `void set_literal_text(CScriptHudPrompt* prompt, const char* utf8)` (`atString::Set(&prompt+0xB50)`).
pub const RVA_PROMPT_SET_LITERAL_FN: usize = 0x056C_66E0;
/// `bool awareness_add(u8 player_idx, CPed* ped)` called by `PLAYER::_0x45CF7A3B32D3D988` (`+0x4504B70`).
pub const RVA_AWARENESS_ADD_FN: usize = 0x0451_47C0;
/// `bool awareness_rem(u8 player_idx, CPed* ped)` called by `PLAYER::_0x68BFF247DAC48441` (`+0x450A590`).
pub const RVA_AWARENESS_REM_FN: usize = 0x0450_D2F0;

const AWARENESS_ADD_PROLOGUE: [u8; 16] = [
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xD6, 0xE8, 0x63, 0xBB, 0xF9, 0xFB, 0x48, 0x85, 0xC0,
];
const AWARENESS_REM_PROLOGUE: [u8; 16] = [
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xD6, 0xE8, 0x33, 0x30, 0xFA, 0xFB, 0x48, 0x85, 0xC0,
];

const OBJ_LOCK_PROLOGUE: [u8; 15] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x8B, 0x69, 0x1C,
];
const OBJ_UNLOCK_PROLOGUE: [u8; 6] = [0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10];
const PROMPT_LOOKUP_PROLOGUE: [u8; 16] = [
    0x56, 0x48, 0x83, 0xEC, 0x20, 0xE8, 0x36, 0x38, 0xED, 0xFD, 0x48, 0x85, 0xC0, 0x74, 0x1B, 0x4C,
];
const PROMPT_SET_LITERAL_PROLOGUE: [u8; 16] = [
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x48, 0x81, 0xC1, 0x50, 0x0B, 0x00, 0x00, 0xE8,
];

pub const MIN_USER_ADDR: usize = 0x1_0000;
pub const MAX_USER_ADDR: usize = 0x0000_7FFF_FFFF_0000;

// ============================================================================
// Self-bootstrap state (chained __scrt_common_main_seh trampoline)
// ============================================================================

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// Exact 14 bytes observed at `TITLE_MAIN_RVA` before installing our one-shot trampoline
/// (supports unpatched `TITLE_MAIN_BYTES`, sibling `FF 25` trampolines and MinHook `E9 rel32` stubs).
static SAVED_ENTRY_LO: AtomicU64 = AtomicU64::new(0);
static SAVED_ENTRY_HI: AtomicU64 = AtomicU64::new(0);
static ENTRY_INSTALLED: AtomicBool = AtomicBool::new(false);
static BOOTSTRAPPED: AtomicBool = AtomicBool::new(false);
static SELF_MODULE: AtomicUsize = AtomicUsize::new(0);
static DLL_NOTIFICATION_COOKIE: AtomicUsize = AtomicUsize::new(0);

/// Computes Jenkins one-at-a-time (JOAAT) lowercase 32-bit hash used across RAGE.
/// Pre-finalized lowercase Jenkins one-at-a-time hash (`sub_144FC21F0`), without the final
/// avalanche mix (`h += h << 3; h ^= h >> 11; h += h << 15`). Required by
/// `PLAY_PED_AMBIENT_SPEECH_NATIVE` and `DOES_CONTEXT_EXIST_FOR_THIS_PED`, which run the final
/// mix internally (`sub_1412B7BD0`, `sub_142A9D2E0`).
pub const fn joaat_partial(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h
}

pub const fn joaat(s: &str) -> u32 {
    let mut h = joaat_partial(s);
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

// ============================================================================
// Safe memory helpers
// ============================================================================

/// Copies `len` bytes at `addr` to `to`; `false` when they cannot all be read. `VirtualQuery` tells it too, but walks the whole
/// region of the address: milliseconds each time in the game's heap (measured), so only for long ranges.
///
/// # Safety
/// `to` must have room for `len` bytes.
unsafe fn copy_mem(addr: usize, to: *mut c_void, len: usize) -> bool {
    addr >= MIN_USER_ADDR
        && addr.checked_add(len).is_some_and(|end| end <= MAX_USER_ADDR)
        && unsafe { ReadProcessMemory(GetCurrentProcess(), addr as *const c_void, to, len, std::ptr::null_mut()) } != 0
}

pub fn is_readable(addr: usize, len: usize) -> bool {
    const READ_MASK: u32 = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    if len == 0 {
        return true;
    }
    let mut page = std::mem::MaybeUninit::<[u8; 0x1000]>::uninit();
    if len <= size_of_val(&page) {
        return unsafe { copy_mem(addr, page.as_mut_ptr().cast(), len) };
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if addr < MIN_USER_ADDR || end > MAX_USER_ADDR {
        return false;
    }
    let mut cur = addr;
    while cur < end {
        let mut mbi = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::zeroed();
        let got = unsafe {
            VirtualQuery(
                cur as *const c_void,
                mbi.as_mut_ptr(),
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            return false;
        }
        let mbi = unsafe { mbi.assume_init() };
        if mbi.State != MEM_COMMIT
            || (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0
            || (mbi.Protect & READ_MASK) == 0
        {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

pub fn is_committed_exec(addr: usize, len: usize) -> bool {
    // Callers also read bytes from this range, so exclude execute-only `PAGE_EXECUTE`.
    const EXEC_READ_MASK: u32 =
        PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
    if len == 0 {
        return true;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if addr < MIN_USER_ADDR || end > MAX_USER_ADDR {
        return false;
    }
    let mut cur = addr;
    while cur < end {
        let mut mbi = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::zeroed();
        let got = unsafe {
            VirtualQuery(
                cur as *const c_void,
                mbi.as_mut_ptr(),
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            return false;
        }
        let mbi = unsafe { mbi.assume_init() };
        if mbi.State != MEM_COMMIT
            || (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0
            || (mbi.Protect & EXEC_READ_MASK) == 0
        {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

#[inline]
pub fn read_mem<T: Copy>(addr: usize) -> Option<T> {
    let mut out = std::mem::MaybeUninit::<T>::uninit();
    // SAFETY: `out` is filled whole, from memory the caller says holds a `T`.
    unsafe { copy_mem(addr, out.as_mut_ptr().cast(), size_of::<T>()).then(|| out.assume_init()) }
}

/// Copies a contiguous slice of `T` from `addr` in one `ReadProcessMemory` call.
#[inline]
pub fn read_mem_slice<T: Copy>(addr: usize, out: &mut [T]) -> bool {
    let Some(bytes) = out.len().checked_mul(size_of::<T>()) else {
        return false;
    };
    if bytes == 0 {
        return true;
    }
    // SAFETY: `out` is writable for `bytes` bytes and `T: Copy` has no drop invariants.
    unsafe { copy_mem(addr, out.as_mut_ptr().cast(), bytes) }
}

pub fn check_prologue(addr: usize, expected: &[u8]) -> bool {
    let mut actual = [0u8; 32];
    // SAFETY: no longer than `actual`.
    expected.len() <= actual.len()
        && unsafe { copy_mem(addr, actual.as_mut_ptr().cast(), expected.len()) }
        && actual[..expected.len()] == *expected
}

/// Whether the game function at `addr` can be called: its own first bytes, or a jump put there
/// by a detour (`E9 rel32` or `FF 25 rel32`) that leads to executable memory.
pub fn is_callable_fn(addr: usize, prologue: &[u8]) -> bool {
    if check_prologue(addr, prologue) {
        return true;
    }
    let Some(head) = read_mem::<[u8; 6]>(addr) else {
        return false;
    };
    let rel = |at: usize| i32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as isize;
    let dest = match head {
        [0xE9, ..] => Some((addr + 5).wrapping_add_signed(rel(1))),
        [0xFF, 0x25, ..] => read_mem::<usize>((addr + 6).wrapping_add_signed(rel(2))),
        _ => None,
    };
    dest.is_some_and(|d| d != addr && is_committed_exec(d, 1))
}

// ============================================================================
// Finding the game + chained __scrt_common_main_seh trampoline
// ============================================================================

pub fn utf16_filename_eq_ascii_ignore_case(path: &[u16], expected_lower_ascii: &[u8]) -> bool {
    let start = path
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let name = &path[start..];
    if name.len() != expected_lower_ascii.len() {
        return false;
    }
    name.iter()
        .zip(expected_lower_ascii.iter())
        .all(|(&wc, &eb)| wc <= 0x7F && (wc as u8).to_ascii_lowercase() == eb)
}

fn is_gui_launcher_host() -> bool {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) }
        as usize;
    if n == 0 || n >= buf.len() {
        return false;
    }
    let slice = &buf[..n];
    utf16_filename_eq_ascii_ignore_case(slice, b"vodka-launcher.exe")
        || utf16_filename_eq_ascii_ignore_case(slice, b"bbc-mod-manager.exe")
}

fn store_saved_entry(bytes: [u8; 14]) {
    let mut lo = [0u8; 8];
    let mut hi = [0u8; 8];
    lo.copy_from_slice(&bytes[0..8]);
    hi[0..6].copy_from_slice(&bytes[8..14]);
    SAVED_ENTRY_LO.store(u64::from_le_bytes(lo), Ordering::Release);
    SAVED_ENTRY_HI.store(u64::from_le_bytes(hi), Ordering::Release);
}

fn load_saved_entry() -> [u8; 14] {
    let lo = SAVED_ENTRY_LO.load(Ordering::Acquire).to_le_bytes();
    let hi = SAVED_ENTRY_HI.load(Ordering::Acquire).to_le_bytes();
    let mut out = [0u8; 14];
    out[0..8].copy_from_slice(&lo);
    out[8..14].copy_from_slice(&hi[0..6]);
    out
}

/// Validates the first 14 bytes of `mainCRTStartup` or `__scrt_common_main_seh`:
/// accepts the `original` bytes, a sibling `FF 25 <disp32>` indirect jump,
/// or a MinHook `E9 <rel32>` detour (e.g. `vicerpf_mods.dll` via `LdrRegisterDllNotification`).
fn classify_entry_stub(
    entry_addr: usize,
    head: &[u8; 14],
    original: &[u8; 14],
    self_trampoline: usize,
) -> Option<[u8; 14]> {
    if head == original {
        return Some(*head);
    }
    if head[0] == 0xFF && head[1] == 0x25 {
        let disp = i32::from_le_bytes(head[2..6].try_into().ok()?) as isize;
        let ptr_addr = (entry_addr as isize).checked_add(6)?.checked_add(disp)? as usize;
        let dest = read_mem::<usize>(ptr_addr)?;
        if dest != 0 && dest != self_trampoline && is_committed_exec(dest, 1) {
            return Some(*head);
        }
        return None;
    }
    if head[0] == 0xE9 {
        let rel = i32::from_le_bytes(head[1..5].try_into().ok()?) as isize;
        let dest = (entry_addr as isize).checked_add(5)?.checked_add(rel)? as usize;
        if dest != 0 && dest != self_trampoline && is_committed_exec(dest, 1) {
            return Some(*head);
        }
    }
    None
}

/// The 14 bytes at `addr`, if they are `original` or another mod's jump, with the `post` bytes behind them.
fn title_code_head(addr: usize, original: &[u8; 14], post: &[u8; 16]) -> Option<[u8; 14]> {
    if !is_committed_exec(addr, 30) || !check_prologue(addr + 14, post) {
        return None;
    }
    classify_entry_stub(addr, &read_mem(addr)?, original, title_entry_trampoline as *const () as usize)
}

/// Recognises the game and returns the 14 bytes found at `__scrt_common_main_seh`.
unsafe fn detect_title_image(base: usize) -> Option<[u8; 14]> {
    if base < MIN_USER_ADDR || (base & 0xFFF) != 0 {
        return None;
    }
    if read_mem::<u16>(base) != Some(0x5A4D) {
        return None;
    }
    let pe_off = read_mem::<u32>(base + 0x3C)? as usize;
    if pe_off > 0x1000 || read_mem::<u32>(base + pe_off) != Some(0x0000_4550) {
        return None;
    }
    let ts = read_mem::<u32>(base + pe_off + 8)?;
    let opt_magic = read_mem::<u16>(base + pe_off + 24)?;
    let size_of_image = read_mem::<u32>(base + pe_off + 24 + 56)?;
    if opt_magic != 0x020B
        || ts != TITLE_TIMESTAMP
        // Larger: a loader that makes a Windows program of the game adds sections behind the original's.
        || size_of_image < TITLE_SIZE_OF_IMAGE
    {
        return None;
    }
    // Another mod may have armed `mainCRTStartup` already: it is only recognised, never written to.
    title_code_head(base + TITLE_ENTRY_RVA, &TITLE_ENTRY_BYTES, &TITLE_POST_ENTRY_BYTES)?;
    title_code_head(base + TITLE_MAIN_RVA, &TITLE_MAIN_BYTES, &TITLE_POST_MAIN_BYTES)
}

unsafe fn arm_one_shot_entry_hook(base: usize, saved_entry: [u8; 14]) -> bool {
    let target = (base + TITLE_MAIN_RVA) as *mut u8;
    let mut old = 0u32;
    if unsafe { VirtualProtect(target.cast(), 14, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    store_saved_entry(saved_entry);
    let mut stub = [0u8; 14];
    stub[0..6].copy_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    let dest = title_entry_trampoline as *const () as u64;
    stub[6..14].copy_from_slice(&dest.to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(stub.as_ptr(), target, 14);
        let mut ign = 0u32;
        VirtualProtect(target.cast(), 14, old, &mut ign);
        FlushInstructionCache((-1isize) as *mut c_void, target.cast(), 14);
    }
    true
}

/// `LDR_DLL_NOTIFICATION_DATA` of a DLL that was loaded.
#[repr(C)]
struct LoadedDll {
    flags: u32,
    full_name: *const c_void,
    base_name: *const c_void,
    base: usize,
    size: u32,
}

/// Windows calls it for every module it maps, before any of its code runs.
unsafe extern "system" fn on_dll_notification(reason: u32, dll: *const LoadedDll, _context: *mut c_void) {
    const LOADED: u32 = 1;
    if reason == LOADED && !dll.is_null() && !ENTRY_INSTALLED.load(Ordering::Acquire) {
        let base = unsafe { (*dll).base };
        if let Some(saved_entry) = unsafe { detect_title_image(base) } {
            unsafe { arm_title(base, saved_entry) };
        }
    }
}

/// For a loader that maps the game after its mods. ntdll has no import library for this one.
fn watch_for_title() -> bool {
    type Register = unsafe extern "system" fn(
        u32,
        unsafe extern "system" fn(u32, *const LoadedDll, *mut c_void),
        *mut c_void,
        *mut *mut c_void,
    ) -> i32;
    let ntdll = unsafe { GetModuleHandleW(windows_sys::core::w!("ntdll.dll")) };
    let Some(register) = (unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) }) else {
        return false;
    };
    let register: Register = unsafe { std::mem::transmute(register) };
    let mut cookie = std::ptr::null_mut();
    if unsafe { register(0, on_dll_notification, std::ptr::null_mut(), &mut cookie) } == 0 {
        DLL_NOTIFICATION_COOKIE.store(cookie as usize, Ordering::Release);
        return true;
    }
    false
}

fn unregister_title_watch() {
    let cookie = DLL_NOTIFICATION_COOKIE.swap(0, Ordering::AcqRel);
    if cookie == 0 {
        return;
    }
    type Unregister = unsafe extern "system" fn(*mut c_void) -> i32;
    let ntdll = unsafe { GetModuleHandleW(windows_sys::core::w!("ntdll.dll")) };
    if let Some(unreg) = unsafe { GetProcAddress(ntdll, c"LdrUnregisterDllNotification".as_ptr().cast()) } {
        let unreg: Unregister = unsafe { std::mem::transmute(unreg) };
        let _ = unsafe { unreg(cookie as *mut c_void) };
    }
}

/// Arms the one-shot trampoline once. `false`: the game's code could not be written.
unsafe fn arm_title(base: usize, saved_entry: [u8; 14]) -> bool {
    if ENTRY_INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return true;
    }
    TITLE_BASE.store(base, Ordering::Release);
    let armed = unsafe { arm_one_shot_entry_hook(base, saved_entry) };
    if !armed {
        ENTRY_INSTALLED.store(false, Ordering::Release);
    }
    armed
}

/// Where the jump in the `saved` bytes of `entry` leads. `None`: no jump, they are the game's own.
fn behind_entry(entry: usize, saved: &[u8; 14]) -> Option<usize> {
    let to = |at: usize, rel: &[u8]| Some((entry + at + 4).wrapping_add_signed(i32::from_le_bytes(rel.try_into().ok()?) as isize));
    match saved {
        [0xFF, 0x25, 0, 0, 0, 0, dest @ ..] => Some(u64::from_le_bytes(*dest) as usize),
        [0xFF, 0x25, rel @ ..] => read_mem(to(2, &rel[..4])?),
        [0xE9, rel @ ..] => to(1, &rel[..4]),
        _ => None,
    }
}

/// `__scrt_common_main_seh` for want of putting its bytes back: the instructions under our jump, then the rest.
#[unsafe(naked)]
unsafe extern "system" fn title_main_relay(param: *mut c_void) -> u32 {
    std::arch::naked_asm!(
        "mov [rsp + 8], rbx",
        "push rdi",
        "sub rsp, 0x30",
        "mov ecx, 1",
        "mov rax, [rip + {base}]",
        "add rax, {rest}",
        "jmp rax",
        base = sym TITLE_BASE,
        rest = const TITLE_MAIN_RVA + TITLE_MAIN_DISPLACED,
    )
}

unsafe extern "system" fn title_entry_trampoline(param: *mut c_void) -> u32 {
    let base = TITLE_BASE.load(Ordering::Acquire);
    let main_addr = base + TITLE_MAIN_RVA;
    let saved_entry = load_saved_entry();

    let target = main_addr as *mut u8;
    let mut old = 0u32;
    let restored = unsafe { VirtualProtect(target.cast(), 14, PAGE_EXECUTE_READWRITE, &mut old) } != 0;
    if restored {
        unsafe { std::ptr::copy_nonoverlapping(saved_entry.as_ptr(), target, 14) };
        let mut ign = 0u32;
        unsafe {
            VirtualProtect(target.cast(), 14, old, &mut ign);
            FlushInstructionCache((-1isize) as *mut c_void, target.cast(), 14);
        }
    }

    if !BOOTSTRAPPED.swap(true, Ordering::AcqRel) {
        unregister_title_watch();
        crate::street_services_init(base);
    }

    // Resume directly at `main_addr`, which now holds the exact 14 bytes found there
    // (unpatched `__scrt_common_main_seh`, or another mod's `FF 25` or `E9`).
    type Entry = unsafe extern "system" fn(*mut c_void) -> u32;
    let next = if restored {
        main_addr
    } else {
        // Our own jump is still there: going back to it would never end.
        behind_entry(main_addr, &saved_entry).unwrap_or(title_main_relay as *const () as usize)
    };
    let next_fn: Entry = unsafe { std::mem::transmute(next) };
    unsafe { next_fn(param) }
}

const DLL_PROCESS_DETACH: u32 = 0;
const DLL_PROCESS_ATTACH: u32 = 1;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst: HMODULE,
    reason: u32,
    reserved: *mut c_void,
) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        SELF_MODULE.store(hinst as usize, Ordering::Release);
        unsafe { DisableThreadLibraryCalls(hinst) };
        if !is_gui_launcher_host() {
            // Mapped already: the loader loads its mods after the game. Not yet: Windows will tell.
            match find_title() {
                Some((base, saved_entry)) => {
                    unsafe { arm_title(base, saved_entry) };
                }
                None => {
                    watch_for_title();
                }
            }
        }
    } else if reason == DLL_PROCESS_DETACH && reserved.is_null() {
        unregister_title_watch();
    }
    1
}

/// The game's image if it is in memory, with the bytes at `__scrt_common_main_seh`.
fn find_title() -> Option<(usize, [u8; 14])> {
    let mut at = MIN_USER_ADDR;
    while at < MAX_USER_ADDR {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        if info.State == MEM_COMMIT
            && info.AllocationBase as usize == base
            && info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
            && let Some(saved_entry) = unsafe { detect_title_image(base) }
        {
            return Some((base, saved_entry));
        }
        let next = base.saturating_add(info.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    None
}

/// The folder of this DLL: the mod's files are next to it, whatever loaded it.
pub(crate) fn dll_dir() -> Option<PathBuf> {
    let module = SELF_MODULE.load(Ordering::Acquire) as HMODULE;
    if module.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    PathBuf::from(OsString::from_wide(&buf[..n])).parent().map(PathBuf::from)
}

// ============================================================================
// Self-contained x86-64 inline detour engine (with external detour chaining)
// ============================================================================

const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = 14;
const MAX_DISPLACED: usize = 19;
const SLOT: usize = (JUMP_LEN + MAX_DISPLACED + JUMP_LEN).next_multiple_of(16);
const PAGE: usize = 0x1000;
const REACH: usize = 0x6000_0000;

static RELAY_PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn alloc_near(target: usize) -> Result<usize, String> {
    const GRANULE: usize = 0x1_0000;
    let above = target.next_multiple_of(GRANULE);
    for k in 0..(1usize << 14) {
        for hint in [
            target.checked_sub(GRANULE + k * GRANULE),
            Some(above + k * GRANULE),
        ] {
            let Some(hint) = hint else { continue };
            let p = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    PAGE,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p as usize);
            }
        }
    }
    Err(format!("no free relay page near {target:#x}"))
}

fn alloc_relay_slot(target: usize) -> Result<(usize, usize), String> {
    let mut pages = RELAY_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves =
        |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(i) => i,
        None => {
            let page = alloc_near(target)?;
            pages.push((page, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    pages[index].1 = used + SLOT;
    Ok((page, page + used))
}

/// Installs a 5-byte `E9 rel32` detour at `target`, verifying `displaced` bytes first (or
/// chaining cleanly onto an existing `E9` external detour).
///
/// # Safety
/// Must be called before the title starts executing on worker threads.
pub unsafe fn install_detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), String> {
    let len = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(format!("invalid detour length {len}"));
    }
    if !is_committed_exec(target, len) {
        return Err(format!("target {target:#x} (+{len}) is not committed executable"));
    }

    let current = unsafe { std::slice::from_raw_parts(target as *const u8, len) };
    if current != displaced {
        // Support chaining onto an already-installed `E9 rel32` detour.
        if current[0] == 0xE9 {
            let old_rel = i32::from_le_bytes([current[1], current[2], current[3], current[4]]);
            let prev_dest = (target + 5).wrapping_add_signed(old_rel as isize);
            if prev_dest != target && is_committed_exec(prev_dest, 1) {
                let (page, relay) = alloc_relay_slot(target)?;
                let new_rel = i32::try_from(relay as i64 - (target + 5) as i64)
                    .map_err(|_| format!("chained relay {relay:#x} out of rel32 reach"))?;
                let mut stub = [0u8; JUMP_LEN];
                stub[0..6].copy_from_slice(&JUMP);
                stub[6..14].copy_from_slice(&(hook as u64).to_le_bytes());
                unsafe {
                    let mut old = 0u32;
                    if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0
                    {
                        return Err(format!("VirtualProtect(relay {page:#x}) failed"));
                    }
                    std::ptr::copy_nonoverlapping(stub.as_ptr(), relay as *mut u8, stub.len());
                    VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
                    FlushInstructionCache(GetCurrentProcess(), relay as *const _, stub.len());
                    original.store(prev_dest, Ordering::Release);

                    if VirtualProtect(target as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old) == 0
                    {
                        return Err(format!("VirtualProtect(target {target:#x}) failed"));
                    }
                    std::ptr::copy_nonoverlapping(
                        new_rel.to_le_bytes().as_ptr(),
                        (target + 1) as *mut u8,
                        4,
                    );
                    VirtualProtect(target as *const _, 5, old, &mut old);
                    FlushInstructionCache(GetCurrentProcess(), target as *const _, 5);
                }
                return Ok(());
            }
        }
        return Err(format!("prologue mismatch at {target:#x}"));
    }

    let (page, relay) = alloc_relay_slot(target)?;
    let copy = relay + JUMP_LEN;

    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &at in rip_relative {
        let field = JUMP_LEN + at;
        let old = i32::from_le_bytes(code[field..field + 4].try_into().unwrap());
        let aimed = (target + at + 4).wrapping_add_signed(old as isize);
        let new = i32::try_from(aimed as i64 - (copy + at + 4) as i64)
            .map_err(|_| format!("RIP target {aimed:#x} out of rel32 reach"))?;
        code[field..field + 4].copy_from_slice(&new.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + len) as u64).to_le_bytes());
    let jump = i32::try_from(relay as i64 - (target + 5) as i64)
        .map_err(|_| format!("relay {relay:#x} out of rel32 reach"))?;

    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(format!("VirtualProtect(relay {page:#x}) failed"));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
        original.store(copy, Ordering::Release);

        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(format!("VirtualProtect(target {target:#x}) failed"));
        }
        let entry = std::slice::from_raw_parts_mut(target as *mut u8, len);
        entry[0] = 0xE9;
        entry[1..5].copy_from_slice(&jump.to_le_bytes());
        entry[5..].fill(0xCC);
        VirtualProtect(target as *const _, len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    Ok(())
}

// ============================================================================
// Native VM types & verified .pdata/.text native handler scanner
// ============================================================================

/// 16-byte opaque game script entity reference (2 VM cells).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Entity {
    pub a: u64,
    pub b: u64,
}

impl Entity {
    pub const NONE: Self = Self { a: 0, b: 0 };

    #[inline]
    pub fn is_valid(self) -> bool {
        self.a != 0 || self.b != 0
    }
}

/// 16-byte game script Vector3 (`x, y` packed in cell 0, `z, _w` in cell 1).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub _w: f32,
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z, _w: 0.0 }
    }

    #[inline]
    pub fn dist_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    #[inline]
    pub fn dist(self, other: Self) -> f32 {
        self.dist_sq(other).sqrt()
    }

    #[inline]
    pub fn dist_2d(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }

    #[inline]
    pub fn is_finite_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.z.is_finite()
            && self.x.abs() < 25_000.0
            && self.y.abs() < 25_000.0
            && self.z.abs() < 5_000.0
    }

    #[inline]
    pub fn to_cells(self) -> [u64; 2] {
        let c0 = (self.x.to_bits() as u64) | ((self.y.to_bits() as u64) << 32);
        let c1 = self.z.to_bits() as u64;
        [c0, c1]
    }

    #[inline]
    pub fn from_cells(cells: [u64; 2]) -> Self {
        Self {
            x: f32::from_bits(cells[0] as u32),
            y: f32::from_bits((cells[0] >> 32) as u32),
            z: f32::from_bits(cells[1] as u32),
            _w: 0.0,
        }
    }
}

/// `GET_FRAME_TIME` frozen (pause menu / time step `0`).
#[inline]
pub fn is_frozen_frame_time(raw_dt: f32) -> bool {
    !raw_dt.is_finite() || raw_dt <= 0.0001
}

/// Clamps a raw frame time to a usable step (`1/60` for frozen or absurd values).
#[inline]
pub fn sanitize_frame_time(raw_dt: f32) -> f32 {
    if raw_dt.is_finite() && raw_dt > 0.0001 && raw_dt < 0.25 {
        raw_dt
    } else {
        1.0 / 60.0
    }
}

/// HUD objective text: drops control characters and bounds the result to `max_bytes`
/// **UTF-8 bytes** on a char boundary (the game slot is a 256-byte C string).
pub fn sanitize_hud_text(text: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_bytes));
    for c in text.chars().filter(|&c| c >= ' ' && c != '\x7f') {
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    out
}

#[repr(C)]
pub struct NativeContext {
    pub args: *mut u64,
    pub ret: *mut u64,
    pub argc: i32,
    pub retc: i32,
}

pub type NativeHandler = unsafe extern "C" fn(*mut NativeContext);

/// Verified native IDs (all 103 verified directly against the game's executable `.pdata`).
#[allow(dead_code)]
pub mod native_id {
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_FRAME_COUNT: u64 = 0x030E_FF3E_8820_56A7;
    pub const GET_FRAME_TIME: u64 = 0xEB31_C3C7_A18D_FDD6;
    pub const GET_ID_OF_THIS_THREAD: u64 = 0x9410_969F_AAAD_A3CB;

    // Entity
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const IS_ENTITY_DEAD: u64 = 0x18AF_B445_82A4_E077;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_SPEED: u64 = 0x5ACC_207E_0494_5AEF;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const SET_ENTITY_HEALTH: u64 = 0x7420_54EA_53D8_9812;
    pub const GET_ENTITY_MAX_HEALTH: u64 = 0x92E8_F3C3_EA28_A89F;
    pub const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
    pub const GET_ENTITY_ROTATION: u64 = 0x3CD3_4B70_1F63_5079;
    pub const GET_OFFSET_FROM_ENTITY_IN_WORLD_COORDS: u64 = 0x4F1E_D7B7_E766_0CD7;
    pub const GET_WORLD_POSITION_OF_ENTITY_BONE: u64 = 0xCB97_E35A_7D30_5AF1;
    pub const ATTACH_ENTITY_TO_ENTITY: u64 = 0x54F8_6920_9464_42C7;
    pub const DETACH_ENTITY: u64 = 0x4071_352C_9B32_1629;
    pub const IS_ENTITY_ATTACHED_TO_ENTITY: u64 = 0x6B68_FAC1_EAB5_C3AD;
    pub const SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
    pub const SET_ENTITY_NO_COLLISION_ENTITY: u64 = 0x7DDC_3C72_1FC8_40F9;
    /// `+0x3C05850`, 13 cells (entity, type, force, offset, bone, 5 flags), corroborated.
    pub const APPLY_FORCE_TO_ENTITY: u64 = 0xCCC0_F63B_0EA1_70A2;

    // Ped
    pub const CREATE_PED_ASYNC: u64 = 0x84FA_C91E_D5FE_7B56;
    pub const CREATE_OBJECT_ASYNC: u64 = 0xB5D9_3148_0F97_5EE7;
    pub const DELETE_PED: u64 = 0x066C_9A3A_33F1_0EBF;
    pub const SET_PED_AS_NO_LONGER_NEEDED: u64 = 0xC9AB_631C_DA6A_22BD;
    pub const IS_PED_IN_ANY_VEHICLE: u64 = 0xE2DA_35F4_6685_4298;
    pub const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
    pub const IS_PED_IN_VEHICLE: u64 = 0xD864_4624_5C11_B5F8;
    pub const IS_PED_SITTING_IN_VEHICLE: u64 = 0x86DC_F03D_57F7_55E2;
    pub const IS_PED_IN_COMBAT: u64 = 0x9959_D871_B7A6_0E03;
    pub const IS_PED_SHOOTING: u64 = 0x32F8_0E5E_CB9E_97D7;
    pub const IS_PED_ARMED: u64 = 0xF5C1_568E_3496_F097;
    pub const SET_BLOCKING_OF_NON_TEMPORARY_EVENTS: u64 = 0x9268_240B_6075_56B2;
    pub const SET_PED_INTO_VEHICLE: u64 = 0x61E3_F9C2_08A4_F29D;
    pub const CLEAR_PED_TASKS: u64 = 0xE950_0D32_1E10_C3ED;
    pub const CLEAR_PED_TASKS_IMMEDIATELY: u64 = 0x834C_DF67_555C_B075;
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const SET_PED_CAN_HEAD_IK: u64 = 0xD3AA_CF23_3EE3_E7F6;
    pub const SET_IK_TARGET: u64 = 0x9031_1326_3CD8_863E;
    pub const PLAY_PED_AMBIENT_SPEECH_NATIVE: u64 = 0xD72B_DB9D_71FB_0122;
    pub const GET_CURRENT_LANGUAGE: u64 = 0x397C_A033_246E_825A;
    pub const GET_PED_BONE_COORDS: u64 = 0xBF17_94B1_E83F_8039;
    pub const GET_PED_BONE_INDEX: u64 = 0x41A5_51CE_C0BD_72F7;
    pub const GET_ENTITY_BONE_INDEX_BY_NAME: u64 = 0x3893_EDB1_4535_7016;
    pub const GET_MODEL_DIMENSIONS: u64 = 0x2FAB_5818_2347_222A;
    pub const SET_SCRIPTED_ANIM_SEAT_OFFSET: u64 = 0xD902_0AF1_FD9C_13AF;

    // Vehicle
    pub const GET_VEHICLE_BODY_HEALTH: u64 = 0x81CC_3E91_BDEE_C47A;
    pub const GET_VEHICLE_ENGINE_HEALTH: u64 = 0xBC4D_DF7E_6F24_0053;
    pub const GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS: u64 = 0xEA19_D1F9_563A_A0E3;
    pub const IS_VEHICLE_SEAT_FREE: u64 = 0x355B_131B_1FAD_3E4E;
    /// 7 cells: ped, vehicle, seat, side, on entry. Checked in game: false on both sides of the passenger seat with a car
    /// against its door.
    pub const IS_ENTRY_POINT_FOR_SEAT_CLEAR: u64 = 0x0B5C_14A8_7F22_334D;
    pub const GET_PED_IN_VEHICLE_SEAT: u64 = 0x8F49_AC99_44BF_22DD;
    pub const IS_VEHICLE_DRIVEABLE: u64 = 0xF09D_8C86_4792_D64E;
    pub const SET_VEHICLE_HANDBRAKE: u64 = 0x3B16_68EF_6E41_AE51;

    // Task & Anim
    pub const TASK_GO_TO_COORD_ANY_MEANS: u64 = 0x8705_C177_A43B_B734;
    pub const TASK_GO_STRAIGHT_TO_COORD_RELATIVE_TO_ENTITY: u64 = 0x1FBF_2ED1_9E1C_9F48;
    pub const TASK_ACHIEVE_HEADING: u64 = 0x6780_E0C2_6C46_C5C8;
    pub const TASK_ENTER_VEHICLE: u64 = 0xB92F_6357_3DF1_AF55;
    pub const TASK_LEAVE_ANY_VEHICLE: u64 = 0xC090_DDB8_AFB2_AB20;
    pub const TASK_FLEE_PED: u64 = 0x9202_8316_02BA_E8A5;
    pub const TASK_WANDER_STANDARD: u64 = 0xD8B0_95E4_4463_1F88;
    pub const TASK_TURN_PED_TO_FACE_ENTITY: u64 = 0xEEAC_AC53_A52D_C2BF;
    pub const TASK_START_SCENARIO_IN_PLACE_HASH: u64 = 0xEDD6_EAB0_ADB4_ABC9;
    pub const PLAY_ENTITY_SCRIPTED_ANIM: u64 = 0xB818_030E_885E_113A;
    pub const STOP_ANIM_PLAYBACK: u64 = 0x2DC7_3A2E_11F7_366D;
    /// `PED::FORCE_PED_AI_AND_ANIMATION_UPDATE` (`+0x4BC9FF0`, 4 cells: ped, bool, bool), corroborated.
    pub const FORCE_PED_AI_AND_ANIMATION_UPDATE: u64 = 0xEDB7_D5E5_DDF7_BC7F;
    /// `PED::SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT` (`+0x4462480`, 2 cells: ped), corroborated.
    pub const SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT: u64 = 0xADDB_C5CF_0E3F_C5AC;
    /// `PED::SET_PED_SHOULD_PLAY_QUICK_SCENARIO_EXIT` (5 cells: ped, vector3, int), checked in game.
    pub const SET_PED_SHOULD_PLAY_QUICK_SCENARIO_EXIT: u64 = 0x6D68_EE83_B9C7_FCBD;
    /// `PED::SET_PED_SHOULD_PLAY_FLEE_SCENARIO_EXIT` (5 cells: ped, vector3, int), checked in game.
    pub const SET_PED_SHOULD_PLAY_FLEE_SCENARIO_EXIT: u64 = 0x13CC_E58F_1112_7050;
    /// Unnamed (8 cells: ped, 0, mode, seconds or -1.0, 0, 0, 0): the ped holds/uses a mobile phone.
    /// Probed without crash in game (modes 0 and 4); which mode holds it to the ear needs visual check.
    pub const START_PED_PHONE: u64 = 0x2EFD_EBB5_CEDC_5AA1;
    /// Unnamed (4 cells: ped, 0, 0): the ped puts its phone in its pocket, walking or not (checked in game).
    pub const STOP_PED_PHONE: u64 = 0x90BB_F180_2913_0F9D;
    /// `PED::_GET_PED_REGISTER_PROP` (4 cells: ped, joaat of the register, bool -> entity), checked in game.
    pub const GET_PED_REGISTER_PROP: u64 = 0x743F_FF14_B2F2_D1C2;
    /// `ENTITY::SET_ENTITY_AS_MISSION_ENTITY` (4 cells: entity, bool, bool), corroborated.
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
    /// `ENTITY::DELETE_ENTITY` (1 cell: pointer), corroborated.
    pub const DELETE_ENTITY: u64 = 0x42E6_5B68_B32C_7387;
    pub const IS_ENTITY_PLAYING_ANIM: u64 = 0x593B_6EB7_211B_62A3;
    pub const REQUEST_ANIM_DICT: u64 = 0xCDE0_6B4B_579D_5D52;
    pub const HAS_ANIM_DICT_LOADED: u64 = 0xFF64_BF35_D800_9017;
    /// `PED::PLAY_FACIAL_ANIM` (ped, clip hash, dictionary hash).
    pub const PLAY_FACIAL_ANIM: u64 = 0x5363_FF12_1E19_A357;
    /// `PED::CLEAR_FACIAL_IDLE_ANIM_OVERRIDE` (ped): ends it.
    pub const CLEAR_FACIAL_IDLE_ANIM_OVERRIDE: u64 = 0xE114_E7D0_8D9D_A933;
    pub const DOES_ANIM_DICT_EXIST: u64 = 0xF280_EAF2_AC80_BB34;
    pub const REMOVE_ANIM_DICT: u64 = 0xAC5C_C2B9_B89C_EBAF;

    // Camera
    pub const CREATE_CAMERA_WITH_PARAMS: u64 = 0xD81D_29F4_6746_6460;
    pub const DESTROY_CAM: u64 = 0x2802_AEBA_B198_1F49;
    pub const DOES_CAM_EXIST: u64 = 0x89B0_28FB_EAC5_2BA8;
    pub const RENDER_SCRIPT_CAMS: u64 = 0x1B6B_D1B0_CCD7_EE98;
    pub const SET_CAM_ACTIVE: u64 = 0x9EC7_FF37_78D6_A435;
    pub const SET_CAM_COORD: u64 = 0x611B_6219_0611_82BE;
    pub const SET_CAM_ROT: u64 = 0xF528_78E6_9C20_597E;
    pub const SET_CAM_FOV: u64 = 0x7726_2BD6_D899_91A6;
    pub const SET_CAM_NEAR_CLIP: u64 = 0x8D59_EC9B_56DB_FD7D;

    // Clock / Weather / World / Safety
    pub const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
    pub const GET_RAIN_LEVEL: u64 = 0x3ECF_DDB4_6CE4_A0B3;
    pub const GET_PREV_WEATHER_TYPE_HASH_NAME: u64 = 0x4358_CD16_B414_BD51;
    pub const GET_PLAYER_WANTED_LEVEL: u64 = 0xF674_0262_543A_CD06;
    pub const VI_RAISE_PLAYER_WANTED_LEVEL: u64 = 0x88C9_7E5E_37D8_2C5F;
    pub const RESTORE_PED_STAMINA: u64 = 0x7640_5DE0_98A9_7F2F;
    pub const VI_CHARGE_SPECIAL_ABILITY: u64 = 0x8C63_A232_9E25_363C;
    pub const SET_HEALTH_RECHARGE_MULTIPLIER: u64 = 0x57C5_EAAF_21E4_E6F8;
    pub const GET_SAFE_COORD_FOR_PED: u64 = 0x75BE_6635_49E3_7178;
    pub const GET_GROUND_Z_AND_NORMAL: u64 = 0x9CE6_1954_D5D6_3565;
    pub const IS_POINT_ON_ROAD: u64 = 0x03AC_94F6_EDA4_0B54;
    pub const GET_CLOSEST_VEHICLE_NODE_WITH_HEADING: u64 = 0x34DB_CCAB_DC30_02B3;
    /// `(position, &density, &flags)`; density: 0-1 for alleys and private lanes, 4 to 9 for streets (seen in game).
    /// `_GET_GROUND_Z_AND_MATERIAL_FOR_3D_COORD`: position, two flags, then height, material (joaat of its name), unknown.
    pub const GROUND_MATERIAL: u64 = 0x004F_7197_441A_49C1;
    pub const IS_ENTITY_A_VEHICLE: u64 = 0xA033_13B3_3C26_950B;
    pub const GET_VEHICLE_NODE_PROPERTIES: u64 = 0x578E_FCBC_A05A_775E;
    pub const IS_BULLET_IN_AREA: u64 = 0x788D_2861_39AD_02CF;
    pub const HAS_BULLET_IMPACTED_IN_AREA: u64 = 0x30BE_E7EB_3EAC_1A43;
    pub const IS_EXPLOSION_IN_SPHERE: u64 = 0x27D3_446F_29D2_27B9;

    // Inventory / Pad / Native UI Prompts
    pub const INVENTORY_OF_PED: u64 = 0x5C09_919C_EC2D_CB5D;
    pub const ITEM_COUNT_BY_ID: u64 = 0x0368_8421_1878_0FA2;
    pub const IS_CONTROL_JUST_PRESSED: u64 = 0xE224_B6D0_A7FB_E8EF;

    // Native bottom-right UI prompts (verified RVAs & hashes from natives-1794606036.json)
    pub const UI_PROMPT_REGISTER_BEGIN: u64 = 0xA5AE_6BE6_FB06_821B;
    pub const UI_PROMPT_REGISTER_END: u64 = 0x5DD5_2746_0855_D969;
    pub const UI_PROMPT_DELETE: u64 = 0xB2EC_30A6_FF12_1772;
    pub const UI_PROMPT_IS_VALID: u64 = 0x22EA_7656_CB8B_9604;
    pub const UI_PROMPT_IS_ENABLED: u64 = 0x4A74_80D7_F2FF_1220;
    pub const UI_PROMPT_SET_CONTROL_ACTION: u64 = 0x6B5F_7DA7_4ACA_D48B;
    pub const UI_PROMPT_SET_TEXT_HASH: u64 = 0x62CF_E87A_B90C_8339;
    pub const UI_PROMPT_SET_PRIORITY: u64 = 0x2F2E_9D76_35DB_0AD7;
    pub const UI_PROMPT_SET_TRANSPORT_MODE: u64 = 0x38C5_99AA_7891_B5CA;
    pub const UI_PROMPT_SET_STANDARD_MODE: u64 = 0x6688_8BE4_3399_A986;
    pub const UI_PROMPT_SET_ENABLED: u64 = 0xC59C_F2DE_75F0_4B2F;
    pub const UI_PROMPT_SET_VISIBLE: u64 = 0x021F_8A11_8EDE_A533;
    pub const UI_PROMPT_IS_JUST_PRESSED: u64 = 0xE2C0_533A_D878_339E;

    // ---- Added after cross-checking `vicehook/data/natives-1794606036.json` (NativeDB of
    // the game's executable, PE timestamp 1794606036). Each id, its handler RVA and
    // its VM cell count come from that table; every caller still gates on `rt.has_native(..)`.
    /// `CAM::GET_CAM_ROT` (`+0x3CD0CA0`, 2 cells: cam, rot order), corroborated.
    pub const GET_CAM_ROT: u64 = 0xDAB1_8776_6406_94A8;
    /// `CAM::GET_GAMEPLAY_CAM_COORD` (`+0x3CD1E40`, 0 cells), corroborated.
    pub const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
    /// `PAD::DISABLE_CONTROL_ACTION` (`+0x4BC94F0`, 3 cells: pad, action, disable related), verified-high.
    pub const DISABLE_CONTROL_ACTION: u64 = 0xF863_0943_0166_4992;
    /// `PAD::ENABLE_CONTROL_ACTION` (`+0x4BC9A60`, 3 cells: pad, action, enable related), verified-high.
    pub const ENABLE_CONTROL_ACTION: u64 = 0xA29B_3EAA_CAED_DFDA;
    /// `PAD::SET_INPUT_EXCLUSIVE` (`+0x4BD72C0`, 2 cells: pad, action), corroborated.
    pub const SET_INPUT_EXCLUSIVE: u64 = 0x11D6_124E_121B_891A;
    /// `ENTITY::IS_ENTITY_ON_FIRE` (`+0x3C0E2C0`, 2 cells), corroborated.
    pub const IS_ENTITY_ON_FIRE: u64 = 0x31DA_83C1_E428_3C8E;
    /// `ENTITY::IS_ENTITY_IN_WATER` (`+0x3C0E0A0`, 2 cells), corroborated.
    pub const IS_ENTITY_IN_WATER: u64 = 0x53BB_98DC_221A_3EDA;
    /// `ENTITY::IS_ENTITY_UPSIDEDOWN` (`+0x3C0E6F0`, 2 cells), corroborated.
    pub const IS_ENTITY_UPSIDEDOWN: u64 = 0xBE55_26B5_EF62_1C25;
    /// `CAM::IS_SPHERE_VISIBLE` (`+0x3CD4A50`, 3 cells: vector3, radius), corroborated.
    pub const IS_SPHERE_VISIBLE: u64 = 0x05D6_7639_D16B_E4A0;
    /// Scenario points of the map (read in the game's scripts, checked in game). A point is 2 cells, `(id, 0)`.
    /// `_GET_PED_HAS_INTERACTED_WITH_PLAYER` (ped, player index, kind, milliseconds). Kinds measured in game:
    /// 54 when he greets, 31 when he antagonizes.
    pub const HAS_INTERACTED_WITH_PLAYER: u64 = 0xBB49_54CB_6B81_BC0A;
    pub const GET_PLAYER_INDEX: u64 = 0x26A8_372B_B81C_7A4F;
    pub const IS_ANY_SPEECH_PLAYING: u64 = 0xA05C_6136_8D6F_8DCA;
    /// `GET_SCENARIO_POINTS_IN_AREA` (position, radius, &list), returns the count.
    pub const GET_SCENARIO_POINTS_IN_AREA: u64 = 0x1421_E34A_CBA1_3C48;
    pub const DOES_SCENARIO_POINT_EXIST: u64 = 0x6918_6B2E_7BEB_8A53;
    pub const GET_SCENARIO_POINT_COORDS: u64 = 0xDE9F_8FD6_57BA_D22C;
    pub const GET_SCENARIO_POINT_HEADING: u64 = 0xB455_7A3C_46C1_58E7;
    pub const GET_SCENARIO_POINT_TYPE: u64 = 0x5197_8550_56DB_AF4A;
    pub const IS_SCENARIO_POINT_ACTIVE: u64 = 0xA9FF_9AF6_F33C_92BE;
    pub const SET_SCENARIO_POINT_ACTIVE: u64 = 0xFB06_C111_111B_7D6C;
    pub const GET_SCENARIO_POINT_USER: u64 = 0xAC96_4F1D_A459_A66A;
    /// Ray answered at once (from, to, flags, ignored entity, 4), then its result (handle, &hit, &at, &normal, &entity, 0).
    pub const START_SHAPE_TEST_RAY: u64 = 0x5CE1_AA79_C886_F927;
    pub const GET_SHAPE_TEST_RESULT: u64 = 0xAEF7_04E2_1217_5383;
    /// Interior an entity is in, interior of the camera on screen (scripted ones too); 0 outside. Seen in game.
    pub const GET_INTERIOR_FROM_ENTITY: u64 = 0xA89B_909E_4BE8_9767;
    pub const GET_INTERIOR_FROM_PRIMARY_VIEW: u64 = 0x0EDA_39AA_4375_D7E0;
    pub const GET_ROOM_KEY_FROM_ENTITY: u64 = 0x14AD_5039_F891_B91F;
    /// `VEHICLE::SET_VEHICLE_LIGHTS` (`+0x4A93C10`, 3 cells: vehicle, mode), corroborated.
    pub const SET_VEHICLE_LIGHTS: u64 = 0x6AD3_5182_9D60_F5F1;
    /// `CAM::GET_IS_LOADING_SCREEN_ACTIVE` (`+0x3CCE040`, 0 cells), corroborated.
    pub const GET_IS_LOADING_SCREEN_ACTIVE: u64 = 0x6F9A_64F3_8E2B_40A7;
    /// `CAM::IS_SCREEN_FADED_OUT` (`+0x3CD4910`, 0 cells), corroborated.
    pub const IS_SCREEN_FADED_OUT: u64 = 0x20D0_07B8_0AB8_D37F;
    /// `STREAMING::IS_PLAYER_SWITCH_IN_PROGRESS` (`+0x445FE00`, 0 cells), corroborated.
    pub const IS_PLAYER_SWITCH_IN_PROGRESS: u64 = 0xAD68_86E2_12DF_34E0;
    /// `VEHICLE::ROLL_DOWN_WINDOW` (`+0x4A8DA70`, 3 cells: vehicle, window_idx), inferred-medium
    /// (corroborated in `story000_script.rpf` calls with `0`=FL, `1`=FR).
    pub const ROLL_DOWN_WINDOW: u64 = 0x295C_2A6C_00FD_3840;
    /// `VEHICLE::ROLL_UP_WINDOW` (`+0x4A8DB30`, 3 cells: vehicle, window_idx), inferred-medium
    /// (corroborated in `story000_script.rpf` calls with `0`=FL, `1`=FR).
    pub const ROLL_UP_WINDOW: u64 = 0xDA11_EA31_D6B9_4BA3;
    /// `VEHICLE::IS_VEHICLE_WINDOW_INTACT` (`+0x4A8ABD0`, 3 cells: vehicle, window_idx -> bool), corroborated.
    pub const IS_VEHICLE_WINDOW_INTACT: u64 = 0xC1FA_4ED3_F186_EF59;
    /// `AUDIO::IS_AMBIENT_SPEECH_PLAYING` (`+0x4BF5270`, 2 cells: ped -> bool), corroborated.
    pub const IS_AMBIENT_SPEECH_PLAYING: u64 = 0x66F8_4052_6F8D_374B;
    /// `CAM::GET_GAMEPLAY_CAM_ROT` (`+0x3CD1FC0`, 1 cell: rot_order -> vector3), corroborated.
    pub const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;
    /// `PED::IS_PED_MALE` (`+0x4BD10A0`, 2 cells: ped -> bool), corroborated.
    pub const IS_PED_MALE: u64 = 0x8B77_45B9_9260_A055;
    /// `PLAYER::VI_GET_SECONDARY_PLAYER_PED` (`+0x4500980`, 0 cells -> entity), verified-descriptive.
    pub const VI_GET_SECONDARY_PLAYER_PED: u64 = 0xDA47_D31E_9BE2_9968;
    /// `ENTITY::HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED` (`+0x3C0D050`, 2 cells: entity -> bool), corroborated.
    pub const HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED: u64 = 0xD2AD_2781_66CB_163B;
    /// `ENTITY::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY` (6 cells: victim, author, bool, bool -> bool), corroborated.
    pub const HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY: u64 = 0xEEBC_5379_8491_8413;
    /// `PED::GET_PED_SOURCE_OF_DEATH` (2 cells: ped -> entity), corroborated.
    pub const GET_PED_SOURCE_OF_DEATH: u64 = 0x147B_8D73_6C37_49B2;
    /// `ENTITY::_FIND_ENTITY_LOOTING_PED` (2 cells: body -> who searches it), name from ViceHook, checked in game.
    pub const FIND_ENTITY_LOOTING_PED: u64 = 0x3197_B0F7_10D2_6128;
    /// `ENTITY::_IS_ENTITY_FULLY_LOOTED` (2 cells: body -> bool), name from ViceHook, checked in game.
    pub const IS_ENTITY_FULLY_LOOTED: u64 = 0xFD17_A8A9_721B_E166;
    /// `ENTITY::HAS_ENTITY_BEEN_DAMAGED_BY_ANY_VEHICLE` (`+0x3C0D0B0`, 2 cells: entity -> bool), corroborated.
    pub const HAS_ENTITY_BEEN_DAMAGED_BY_ANY_VEHICLE: u64 = 0x219A_3BDC_96A2_83D9;
    /// `PED::IS_PED_USING_ANY_SCENARIO` (3 cells: ped, bool -> bool), corroborated.
    pub const IS_PED_USING_ANY_SCENARIO: u64 = 0x7F07_AEBC_A854_B5CF;
    /// `AUDIO::STOP_PED_SPEAKING` (3 cells: ped, bool).
    pub const STOP_PED_SPEAKING: u64 = 0xAADF_1C2C_629B_28BF;
    /// `AUDIO::DISABLE_PED_PAIN_AUDIO` (3 cells: ped, bool): the game's scripts call it so; measured in game, her
    /// cry at a bullet is gone, which `STOP_PED_SPEAKING` leaves.
    pub const DISABLE_PED_PAIN_AUDIO: u64 = 0x6BF0_4F17_565B_E3E1;
    /// `PED::IS_PED_FLEEING` (`+0x4BD05E0`, 2 cells: ped -> bool), corroborated.
    pub const IS_PED_FLEEING: u64 = 0xC7E0_7B7D_4433_1FF4;
    /// `PED::_IS_PED_INTIMIDATED` (2 cells: ped -> bool): hands up in front of a weapon (measured in game).
    pub const IS_PED_INTIMIDATED: u64 = 0x47C1_D415_A888_64AA;
    /// `ENTITY::IS_ENTITY_ON_SCREEN` (2 cells: entity -> bool): in the frame, hidden by something or not.
    pub const IS_ENTITY_ON_SCREEN: u64 = 0x2724_87E0_9EC3_EA2A;
    /// `EVENT::IS_SHOCKING_EVENT_IN_SPHERE` (`+0x3C0EF50`, 4 cells: event_type, pos, radius -> bool), corroborated.
    pub const IS_SHOCKING_EVENT_IN_SPHERE: u64 = 0xF9F2_9CAB_624B_81E9;
    /// `ENTITY::IS_ENTITY_ATTACHED` (`+0x3C0DC90`, 2 cells: entity -> bool), corroborated.
    pub const IS_ENTITY_ATTACHED: u64 = 0x40A6_3F48_1195_29C5;
    /// `PED::IS_PED_DUCKING` (`+0x4BD0260`, 2 cells: ped -> bool), inferred-medium.
    pub const IS_PED_DUCKING: u64 = 0x4A3A_1814_99F7_9EF6;
    /// `MISC::GET_GAME_TIMER` (`+0x3E85810`, 0 cells -> ms), verified-high; stops while the game is paused.
    pub const GET_GAME_TIMER: u64 = 0x582C_0998_B098_1713;
    /// `PAD::SET_CONTROL_SHAKE` (pad, milliseconds, strength 0-255) and `STOP_CONTROL_SHAKE` (pad): read on the motors of
    /// a virtual pad. The strength drives the small motor, and the large one above ~100.
    pub const SET_CONTROL_SHAKE: u64 = 0xECA7_2F2A_B74C_7793;
    pub const STOP_CONTROL_SHAKE: u64 = 0xA173_2372_C73E_95CF;
    /// `PAD::IS_USING_KEYBOARD_AND_MOUSE` (pad): follows the last device touched.
    pub const IS_USING_KEYBOARD_AND_MOUSE: u64 = 0xD81D_48E7_5A8E_2B98;
    /// `ENTITY::HAS_ENTITY_CLEAR_LOS_TO_COORD` (`+0x3C0D220`, 6 cells: entity, coord, 2 flags), corroborated,
    /// disassembled; the flags are calibrated live (`world_watch.rs`).
    pub const HAS_ENTITY_CLEAR_LOS_TO_COORD: u64 = 0x3945_91B3_F362_40B7;
    /// `VEHICLE::GET_VEHICLE_DOOR_LOCK_STATUS` (`+0x4A86480`, 2 cells -> int), corroborated.
    pub const GET_VEHICLE_DOOR_LOCK_STATUS: u64 = 0xB0DB_962C_3798_02EB;
    /// `VEHICLE::SET_VEHICLE_DOORS_LOCKED` (`+0x4A92FE0`, 3 cells: vehicle, status), corroborated.
    pub const SET_VEHICLE_DOORS_LOCKED: u64 = 0xF8A2_AA26_6908_7595;
    /// `TASK::TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT` (`+0x44C8410`, 5 cells: ped, vehicle, int), corroborated; from the passenger's seat, seen in game.
    pub const TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT: u64 = 0x4259_BC14_8557_FDF6;
    /// `VEHICLE::IS_VEHICLE_A_CONVERTIBLE` (`+0x4A89C00`, 3 cells: vehicle, bool), inferred-high.
    pub const IS_VEHICLE_A_CONVERTIBLE: u64 = 0x4393_C2F1_8484_220C;
    /// `GRAPHICS::DRAW_LIGHT_WITH_RANGE` (`+0x3C07A90`, 7 cells: coord, r, g, b, range, intensity), one frame.
    /// Disassembled, seen in the game's scripts and in game. `SET_VEHICLE_INTERIORLIGHT` has no visible effect.
    pub const DRAW_LIGHT_WITH_RANGE: u64 = 0xF206_D80B_2D26_1FB3;
    /// `PED::GET_PED_RELATIONSHIP_GROUP_HASH` (`+0x4BCD6A0`, 2 cells: ped -> group), corroborated.
    pub const GET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x9D26_A0FB_8242_2FB7;
    /// `PED::GET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH` (`+0x4BCD640`, 2 cells: ped -> group), corroborated.
    pub const GET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH: u64 = 0xE84E_1C71_BD02_2F0F;
    /// `PED::SET_PED_RELATIONSHIP_GROUP_HASH` (`+0x4BDA5D0`, 3 cells: ped, group), corroborated.
    pub const SET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x7D62_226D_37F5_8B53;
    /// `TASK::TASK_COMBAT_PED` (`+0x44C4990`, 8 cells: ped, target, flags, 3 ints), corroborated.
    pub const TASK_COMBAT_PED: u64 = 0xF845_3B7B_0E99_1B7B;
    /// 5 cells: ped, vehicle, speed, driving style, bool.
    pub const TASK_VEHICLE_DRIVE_WANDER: u64 = 0x62CC_82FF_B7FE_BD6A;
    /// 10 cells: ped, 48-byte request, cancel token, task type token (see `NpcSpawner::give_weapon`).
    pub const GIVE_ITEM_TO_PED_ASYNC: u64 = 0xF6B9_0B9A_3B4F_8493;
    pub const HAS_PED_GOT_WEAPON: u64 = 0x770B_D743_7213_4FD0;
    pub const SET_CURRENT_PED_WEAPON: u64 = 0xAB68_83F3_5209_6D4D;
}

/// Native ids are already hashes: hashing them again cost more than the lookup itself.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }
    fn write_u64(&mut self, id: u64) {
        self.0 = id;
    }
}

type HandlerMap = HashMap<u64, usize, BuildHasherDefault<IdHasher>>;

pub struct NativeRuntime {
    base: usize,
    handlers: HandlerMap,
    orig_player_ped_id: usize,
    fn_get_frame_count: usize,
    fn_get_thread_id: usize,
    prompt_literal: Option<PromptLiteralFns>,
    awareness: Option<AwarenessFns>,
}

static RUNTIME: OnceLock<NativeRuntime> = OnceLock::new();
static ORIG_PLAYER_PED_ID: AtomicUsize = AtomicUsize::new(0);
static TICKING: AtomicBool = AtomicBool::new(false);

/// Scans PE `.pdata` (`RUNTIME_FUNCTION`) and `.text` to bind all unique 64-bit native handlers.
fn scan_native_handlers(base: usize) -> HandlerMap {
    let mut map = HandlerMap::with_capacity_and_hasher(7000, Default::default());
    let mut dup: HashMap<u64, u32> = HashMap::with_capacity(7000);

    let Some(pe_off) = read_mem::<u32>(base + 0x3C).map(|v| v as usize) else {
        return map;
    };
    let Some(num_sec) = read_mem::<u16>(base + pe_off + 6) else {
        return map;
    };
    let Some(opt_sz) = read_mem::<u16>(base + pe_off + 20).map(|v| v as usize) else {
        return map;
    };
    let opt = base + pe_off + 24;
    // DataDirectory[3] = IMAGE_DIRECTORY_ENTRY_EXCEPTION (.pdata)
    let Some(exc_rva) = read_mem::<u32>(opt + 112 + 3 * 8).map(|v| v as usize) else {
        return map;
    };
    let Some(exc_sz) = read_mem::<u32>(opt + 112 + 3 * 8 + 4).map(|v| v as usize) else {
        return map;
    };
    if exc_rva == 0 || exc_sz < 12 {
        return map;
    }

    // Locate `.text` section bounds
    let sec_base = opt + opt_sz;
    let mut text_bounds: Option<(usize, usize)> = None;
    for i in 0..num_sec as usize {
        let s = sec_base + i * 40;
        if let Some(name) = read_mem::<[u8; 8]>(s)
            && &name[..6] == b".text\0"
            && let (Some(vs), Some(va)) = (read_mem::<u32>(s + 8), read_mem::<u32>(s + 12))
        {
            text_bounds = Some((va as usize, va as usize + vs as usize));
            break;
        }
    }
    let Some((t0, t1)) = text_bounds else {
        return map;
    };
    if t1 <= t0 || !is_readable(base + exc_rva, exc_sz) || !is_readable(base + t0, t1 - t0) {
        return map;
    }

    let count = exc_sz / 12;
    let funcs = (base + exc_rva) as *const [u32; 3];
    for i in 0..count {
        let [begin_u32, end_u32, _] = unsafe { funcs.add(i).read_unaligned() };
        let begin = begin_u32 as usize;
        let end = end_u32 as usize;
        if begin < t0 || end > t1 || end.saturating_sub(begin) < 0x10 {
            continue;
        }
        let f_addr = base + begin;
        let scan_len = (end - begin).min(0x50);
        let f = unsafe { std::slice::from_raw_parts(f_addr as *const u8, scan_len) };
        let mut o = 0usize;
        while o + 4 <= scan_len {
            if f[o] == 0x83 && f[o + 1] == 0x79 && f[o + 2] == 0x10 && f[o + 3] == 0x00 {
                let mut tgt_rva: Option<usize> = None;
                let k_lim = (o + 16).min(end - begin - 6);
                let mut k = o + 4;
                while k < k_lim {
                    let b = unsafe { ((f_addr + k) as *const [u8; 6]).read_unaligned() };
                    if b[0] == 0x78 {
                        let rel = b[1] as i8 as isize;
                        tgt_rva = Some((begin + k + 2).wrapping_add_signed(rel));
                        break;
                    }
                    if b[0] == 0x0F && b[1] == 0x88 {
                        let rel = i32::from_le_bytes([b[2], b[3], b[4], b[5]]) as isize;
                        tgt_rva = Some((begin + k + 6).wrapping_add_signed(rel));
                        break;
                    }
                    k += 1;
                }
                if let Some(tr) = tgt_rva
                    && tr >= t0
                    && tr + 24 <= t1
                {
                    let tb = unsafe { std::slice::from_raw_parts((base + tr) as *const u8, 24) };
                    for j in 0..14 {
                        if (tb[j] == 0x48 || tb[j] == 0x49) && (0xB8..=0xBF).contains(&tb[j + 1]) {
                            let id = u64::from_le_bytes(tb[j + 2..j + 10].try_into().unwrap());
                            let c = dup.entry(id).or_insert(0);
                            *c += 1;
                            if *c == 1 {
                                map.insert(id, f_addr);
                            } else {
                                map.remove(&id);
                            }
                            break;
                        }
                    }
                }
                break;
            }
            o += 1;
        }
    }
    map
}

/// What a ray can meet.
const RAY_EVERYTHING: u64 = 511;
const RAY_MAP: u64 = 1;
const RAY_OBJECTS: u64 = 16;

impl NativeRuntime {
    pub fn base(&self) -> usize {
        self.base
    }

    pub fn has_native(&self, id: u64) -> bool {
        self.handlers.contains_key(&id)
    }

    #[inline]
    fn call_i32_noargs(addr: usize) -> i32 {
        if addr == 0 {
            return 0;
        }
        let mut ret_buf = [0u64; 4];
        let mut ctx = NativeContext {
            args: std::ptr::null_mut(),
            ret: ret_buf.as_mut_ptr(),
            argc: 0,
            retc: 4,
        };
        let f: NativeHandler = unsafe { std::mem::transmute(addr) };
        unsafe { f(&mut ctx) };
        ret_buf[0] as i32
    }

    #[inline]
    pub fn call_raw(&self, id: u64, args: &[u64]) -> Option<[u64; 4]> {
        let addr = if id == native_id::PLAYER_PED_ID && self.orig_player_ped_id != 0 {
            self.orig_player_ped_id
        } else {
            *self.handlers.get(&id)?
        };
        let mut arg_buf = [0u64; 16];
        let n = args.len().min(16);
        arg_buf[..n].copy_from_slice(&args[..n]);
        let mut ret_buf = [0u64; 4];
        let mut ctx = NativeContext {
            args: arg_buf.as_mut_ptr(),
            ret: ret_buf.as_mut_ptr(),
            argc: n as i32,
            retc: 4,
        };
        let f: NativeHandler = unsafe { std::mem::transmute(addr) };
        unsafe { f(&mut ctx) };
        Some(ret_buf)
    }

    #[inline]
    pub fn call_entity(&self, id: u64, args: &[u64]) -> Entity {
        self.call_raw(id, args)
            .map_or(Entity::NONE, |r| Entity { a: r[0], b: r[1] })
    }

    #[inline]
    pub fn call_vec3(&self, id: u64, args: &[u64]) -> Vec3 {
        self.call_raw(id, args)
            .map_or(Vec3::default(), |r| Vec3::from_cells([r[0], r[1]]))
    }

    #[inline]
    pub fn call_i32(&self, id: u64, args: &[u64]) -> i32 {
        self.call_raw(id, args).map_or(0, |r| r[0] as i32)
    }

    #[inline]
    pub fn call_u32(&self, id: u64, args: &[u64]) -> u32 {
        self.call_raw(id, args).map_or(0, |r| r[0] as u32)
    }

    #[inline]
    pub fn call_u64(&self, id: u64, args: &[u64]) -> u64 {
        self.call_raw(id, args).map_or(0, |r| r[0])
    }

    #[inline]
    pub fn call_f32(&self, id: u64, args: &[u64]) -> f32 {
        self.call_raw(id, args)
            .map_or(0.0, |r| f32::from_bits(r[0] as u32))
    }

    #[inline]
    pub fn call_bool(&self, id: u64, args: &[u64]) -> bool {
        self.call_raw(id, args).is_some_and(|r| (r[0] & 0xFF) != 0)
    }

    #[inline]
    pub fn call_void(&self, id: u64, args: &[u64]) {
        let _ = self.call_raw(id, args);
    }

    // ---- High-level typed native helpers ----

    pub fn player_ped_id(&self) -> Entity {
        self.call_entity(native_id::PLAYER_PED_ID, &[])
    }

    pub fn frame_count(&self) -> i64 {
        self.call_i32(native_id::GET_FRAME_COUNT, &[]) as i64
    }

    pub fn frame_time(&self) -> f32 {
        sanitize_frame_time(self.raw_frame_time())
    }

    /// Unclamped `GET_FRAME_TIME` (`0.0` while the game time step is frozen).
    pub fn raw_frame_time(&self) -> f32 {
        self.call_f32(native_id::GET_FRAME_TIME, &[])
    }

    /// Loading screen, faded-out screen or character switch.
    pub fn is_world_loading(&self) -> bool {
        let flag = |id: u64| self.has_native(id) && self.call_bool(id, &[]);
        flag(native_id::GET_IS_LOADING_SCREEN_ACTIVE)
            || flag(native_id::IS_SCREEN_FADED_OUT)
            || flag(native_id::IS_PLAYER_SWITCH_IN_PROGRESS)
    }

    /// Pause / loading guard. The game exposes no `IS_PAUSE_MENU_ACTIVE` (absent from the
    /// NativeDB), so this combines the loading screen, a faded-out screen, a character
    /// switch and a frozen game time step (`raw_dt <= 0.0001`, deduced pause-menu behaviour).
    pub fn is_world_paused_or_loading(&self, raw_dt: f32) -> bool {
        is_frozen_frame_time(raw_dt) || self.is_world_loading()
    }

    pub fn does_entity_exist(&self, e: Entity) -> bool {
        e.is_valid() && self.call_bool(native_id::DOES_ENTITY_EXIST, &[e.a, e.b])
    }

    /// Who searches this body now, and whether nothing is left on it. `None`: the game has no such natives.
    pub fn body_search(&self, body: Entity) -> Option<(Entity, bool)> {
        if !self.has_native(native_id::FIND_ENTITY_LOOTING_PED) || !self.has_native(native_id::IS_ENTITY_FULLY_LOOTED) {
            return None;
        }
        let args = [body.a, body.b];
        Some((self.call_entity(native_id::FIND_ENTITY_LOOTING_PED, &args), self.call_bool(native_id::IS_ENTITY_FULLY_LOOTED, &args)))
    }

    pub fn is_entity_dead(&self, e: Entity) -> bool {
        !e.is_valid() || self.call_bool(native_id::IS_ENTITY_DEAD, &[e.a, e.b])
    }

    pub fn set_entity_visible(&self, e: Entity, visible: bool) {
        if e.is_valid() {
            self.call_void(native_id::SET_ENTITY_VISIBLE, &[e.a, e.b, u64::from(visible)]);
        }
    }

    #[allow(dead_code)]
    pub fn set_entity_coords_no_offset(&self, e: Entity, pos: Vec3) {
        if e.is_valid() && pos.is_finite_valid() {
            let cells = pos.to_cells();
            self.call_void(
                native_id::SET_ENTITY_COORDS_NO_OFFSET,
                &[e.a, e.b, cells[0], cells[1], 0, 0, 0, 0],
            );
        }
    }

    /// Same native with its first flag set: a seated ped leaves her seat with her tasks and pose kept
    /// (measured in game), where `clear_ped_tasks_immediately` drops the pose in one frame.
    pub fn set_entity_coords_keep_tasks(&self, e: Entity, pos: Vec3) {
        if e.is_valid() && pos.is_finite_valid() {
            let cells = pos.to_cells();
            self.call_void(
                native_id::SET_ENTITY_COORDS_NO_OFFSET,
                &[e.a, e.b, cells[0], cells[1], 1, 0, 0, 0],
            );
        }
    }

    pub fn get_entity_coords(&self, e: Entity) -> Vec3 {
        if !e.is_valid() {
            return Vec3::default();
        }
        self.call_vec3(native_id::GET_ENTITY_COORDS, &[e.a, e.b, 0])
    }

    pub fn get_entity_heading(&self, e: Entity) -> f32 {
        self.call_f32(native_id::GET_ENTITY_HEADING, &[e.a, e.b])
    }

    #[allow(dead_code)]
    pub fn get_entity_rotation(&self, e: Entity) -> Vec3 {
        self.call_vec3(native_id::GET_ENTITY_ROTATION, &[e.a, e.b, 2])
    }

    pub fn get_entity_speed(&self, e: Entity) -> f32 {
        self.call_f32(native_id::GET_ENTITY_SPEED, &[e.a, e.b])
    }

    pub fn get_entity_health(&self, e: Entity) -> i32 {
        self.call_i32(native_id::GET_ENTITY_HEALTH, &[e.a, e.b])
    }

    pub fn get_entity_max_health(&self, e: Entity) -> i32 {
        self.call_i32(native_id::GET_ENTITY_MAX_HEALTH, &[e.a, e.b, 0])
    }

    pub fn set_entity_health(&self, e: Entity, health: i32) {
        self.call_void(
            native_id::SET_ENTITY_HEALTH,
            &[e.a, e.b, health as u32 as u64, 0, 0, 0, 0],
        );
    }

    pub fn get_entity_model_key(&self, e: Entity) -> u64 {
        if !e.is_valid() {
            return 0;
        }
        self.call_u64(native_id::GET_ENTITY_MODEL, &[e.a, e.b])
    }

    pub fn get_offset_from_entity_in_world_coords(&self, e: Entity, offset: Vec3) -> Vec3 {
        let o = offset.to_cells();
        self.call_vec3(
            native_id::GET_OFFSET_FROM_ENTITY_IN_WORLD_COORDS,
            &[e.a, e.b, o[0], o[1]],
        )
    }

    #[allow(dead_code)]
    pub fn get_ped_bone_coords(&self, ped: Entity, bone_id: i32, offset: Vec3) -> Vec3 {
        let o = offset.to_cells();
        self.call_vec3(
            native_id::GET_PED_BONE_COORDS,
            &[ped.a, ped.b, bone_id as u32 as u64, o[0], o[1]],
        )
    }

    #[allow(dead_code)]
    pub fn get_ped_bone_index(&self, ped: Entity, bone_id: i32) -> i32 {
        self.call_i32(
            native_id::GET_PED_BONE_INDEX,
            &[ped.a, ped.b, bone_id as u32 as u64],
        )
    }

    pub fn get_entity_bone_index_by_name(&self, e: Entity, bone_name: &str) -> i32 {
        if !e.is_valid() {
            return -1;
        }
        self.call_i32(
            native_id::GET_ENTITY_BONE_INDEX_BY_NAME,
            &[e.a, e.b, joaat(bone_name) as u64],
        )
    }

    pub fn get_model_dimensions(&self, model_key: u64) -> Option<(Vec3, Vec3)> {
        if model_key == 0 || !self.has_native(native_id::GET_MODEL_DIMENSIONS) {
            return None;
        }
        let mut min_v = Vec3::default();
        let mut max_v = Vec3::default();
        let _ = self.call_raw(
            native_id::GET_MODEL_DIMENSIONS,
            &[model_key, (&raw mut min_v) as u64, (&raw mut max_v) as u64],
        )?;
        if min_v.is_finite_valid() && max_v.is_finite_valid() && max_v.x > 0.2 {
            Some((min_v, max_v))
        } else {
            None
        }
    }

    pub fn get_world_position_of_entity_bone(&self, e: Entity, bone_index: i32) -> Vec3 {
        self.call_vec3(
            native_id::GET_WORLD_POSITION_OF_ENTITY_BONE,
            &[e.a, e.b, bone_index as u32 as u64],
        )
    }

    pub fn is_ped_in_any_vehicle(&self, ped: Entity) -> bool {
        self.call_bool(native_id::IS_PED_IN_ANY_VEHICLE, &[ped.a, ped.b, 0, 0, 0])
    }

    pub fn get_vehicle_ped_is_using(&self, ped: Entity) -> Entity {
        self.call_entity(native_id::GET_VEHICLE_PED_IS_USING, &[ped.a, ped.b, 0])
    }

    pub fn is_ped_in_vehicle(&self, ped: Entity, veh: Entity) -> bool {
        self.call_bool(
            native_id::IS_PED_IN_VEHICLE,
            &[ped.a, ped.b, veh.a, veh.b, 0, 0, 0],
        )
    }

    pub fn is_ped_sitting_in_vehicle(&self, ped: Entity, veh: Entity) -> bool {
        self.call_bool(
            native_id::IS_PED_SITTING_IN_VEHICLE,
            &[ped.a, ped.b, veh.a, veh.b],
        )
    }

    pub fn is_ped_in_combat(&self, ped: Entity) -> bool {
        self.call_bool(native_id::IS_PED_IN_COMBAT, &[ped.a, ped.b, 0, 0])
    }

    pub fn is_ped_shooting(&self, ped: Entity) -> bool {
        self.call_bool(native_id::IS_PED_SHOOTING, &[ped.a, ped.b])
    }

    pub fn is_ped_armed(&self, ped: Entity) -> bool {
        // flags = 7 (melee + firearms + throwables)
        self.call_bool(native_id::IS_PED_ARMED, &[ped.a, ped.b, 7])
    }

    pub fn set_blocking_non_temp_events(&self, ped: Entity, block: bool) {
        self.call_void(
            native_id::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS,
            &[ped.a, ped.b, u64::from(block)],
        );
    }

    pub fn set_ped_into_vehicle(&self, ped: Entity, veh: Entity, seat: i32) {
        self.call_void(
            native_id::SET_PED_INTO_VEHICLE,
            &[ped.a, ped.b, veh.a, veh.b, seat as u32 as u64],
        );
    }

    pub fn clear_ped_tasks(&self, ped: Entity) {
        self.call_void(native_id::CLEAR_PED_TASKS, &[ped.a, ped.b, 1, 1]);
    }

    /// Verified `ATTACH_ENTITY_TO_ENTITY` (`+0x3C05B90`, 14 cells):
    /// attaches `entity` to `target`'s `bone_index` with local `offset` and Euler `rot` (**radians**).
    #[allow(clippy::too_many_arguments)]
    pub fn attach_entity_to_entity(
        &self,
        entity: Entity,
        target: Entity,
        bone_index: i32,
        offset: Vec3,
        rot_rad: Vec3,
        collision: bool,
        is_ped: bool,
        fixed_rot: bool,
        rot_order: i32,
    ) {
        if !entity.is_valid() || !target.is_valid() {
            return;
        }
        let o = offset.to_cells();
        let r = rot_rad.to_cells();
        self.call_void(
            native_id::ATTACH_ENTITY_TO_ENTITY,
            &[
                entity.a,
                entity.b,
                target.a,
                target.b,
                bone_index as u32 as u64,
                o[0],
                o[1],
                r[0],
                r[1],
                0, // soft_pinning
                u64::from(collision),
                u64::from(is_ped),
                u64::from(fixed_rot),
                rot_order as u32 as u64,
            ],
        );
    }

    /// Verified `DETACH_ENTITY` (`+0x3C071E0`, 4 cells).
    pub fn detach_entity(&self, entity: Entity, dynamic: bool, collision: bool) {
        if entity.is_valid() {
            self.call_void(
                native_id::DETACH_ENTITY,
                &[entity.a, entity.b, u64::from(dynamic), u64::from(collision)],
            );
        }
    }

    /// Verified `IS_ENTITY_ATTACHED_TO_ENTITY` (`+0x3C0DC20`, 4 cells).
    pub fn is_entity_attached_to_entity(&self, e1: Entity, e2: Entity) -> bool {
        e1.is_valid()
            && e2.is_valid()
            && self.call_bool(
                native_id::IS_ENTITY_ATTACHED_TO_ENTITY,
                &[e1.a, e1.b, e2.a, e2.b],
            )
    }

    /// Verified `SET_ENTITY_COLLISION` (`+0x3C134D0`, 5 cells).
    pub fn set_entity_collision(&self, entity: Entity, enabled: bool, keep_physics: bool) {
        if entity.is_valid() {
            self.call_void(
                native_id::SET_ENTITY_COLLISION,
                &[entity.a, entity.b, u64::from(enabled), u64::from(keep_physics), 0],
            );
        }
    }

    /// Verified `SET_ENTITY_NO_COLLISION_ENTITY` (`+0x3C14850`, 5 cells).
    pub fn set_entity_no_collision_entity(&self, e1: Entity, e2: Entity, this_frame_only: bool) {
        if e1.is_valid() && e2.is_valid() {
            self.call_void(
                native_id::SET_ENTITY_NO_COLLISION_ENTITY,
                &[e1.a, e1.b, e2.a, e2.b, u64::from(this_frame_only)],
            );
        }
    }

    pub fn set_ped_as_no_longer_needed(&self, mut ped: Entity) {
        if ped.is_valid() {
            let ptr = (&raw mut ped) as u64;
            self.call_void(native_id::SET_PED_AS_NO_LONGER_NEEDED, &[ptr]);
        }
    }

    pub fn delete_ped(&self, mut ped: Entity) {
        if ped.is_valid() {
            let ptr = (&raw mut ped) as u64;
            self.call_void(native_id::DELETE_PED, &[ptr]);
        }
    }

    /// Something stands against every way in to `seat` (`false` without the native).
    pub fn is_seat_entry_blocked(&self, ped: Entity, veh: Entity, seat: i32) -> bool {
        self.has_native(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR)
            && ![0, 1].iter().any(|&side| {
                self.call_bool(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR, &[ped.a, ped.b, veh.a, veh.b, seat as u32 as u64, 1, side])
            })
    }

    /// Something stands against the driver's own door (`false` without the native). The game's scripts ask with 1, 1 for a
    /// seat on the left and 1, 0 for one on the right.
    pub fn is_driver_door_blocked(&self, ped: Entity, veh: Entity) -> bool {
        self.has_native(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR)
            && !self.call_bool(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR, &[ped.a, ped.b, veh.a, veh.b, u64::from(-1i32 as u32), 1, 1])
    }

    /// The same for the front passenger's own door.
    pub fn is_passenger_door_blocked(&self, ped: Entity, veh: Entity) -> bool {
        self.has_native(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR)
            && !self.call_bool(native_id::IS_ENTRY_POINT_FOR_SEAT_CLEAR, &[ped.a, ped.b, veh.a, veh.b, 0, 1, 0])
    }

    pub fn is_vehicle_seat_free(&self, veh: Entity, seat: i32) -> bool {
        self.call_bool(
            native_id::IS_VEHICLE_SEAT_FREE,
            &[veh.a, veh.b, seat as u32 as u64],
        )
    }

    pub fn get_ped_in_vehicle_seat(&self, veh: Entity, seat: i32) -> Entity {
        self.call_entity(
            native_id::GET_PED_IN_VEHICLE_SEAT,
            &[veh.a, veh.b, seat as u32 as u64],
        )
    }

    pub fn get_vehicle_max_passengers(&self, veh: Entity) -> i32 {
        self.call_i32(native_id::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &[veh.a, veh.b])
    }

    pub fn is_vehicle_driveable(&self, veh: Entity) -> bool {
        self.call_bool(native_id::IS_VEHICLE_DRIVEABLE, &[veh.a, veh.b, 0, 0])
    }

    pub fn get_vehicle_body_health(&self, veh: Entity) -> f32 {
        self.call_f32(native_id::GET_VEHICLE_BODY_HEALTH, &[veh.a, veh.b])
    }

    pub fn get_vehicle_engine_health(&self, veh: Entity) -> f32 {
        self.call_f32(native_id::GET_VEHICLE_ENGINE_HEALTH, &[veh.a, veh.b])
    }

    pub fn set_vehicle_handbrake(&self, veh: Entity, on: bool) {
        self.call_void(native_id::SET_VEHICLE_HANDBRAKE, &[veh.a, veh.b, u64::from(on)]);
    }

    /// She turns on her own feet: 120 degrees in 1.5-1.7 s (measured in game). `false` when the native is missing.
    pub fn task_achieve_heading(&self, ped: Entity, heading: f32, timeout_ms: i32) -> bool {
        self.has_native(native_id::TASK_ACHIEVE_HEADING)
            && self.call_raw(native_id::TASK_ACHIEVE_HEADING, &[ped.a, ped.b, u64::from(heading.to_bits()), timeout_ms as u32 as u64]).is_some()
    }

    pub fn task_go_to_coord(&self, ped: Entity, dest: Vec3, speed: f32) {
        let d = dest.to_cells();
        self.call_void(
            native_id::TASK_GO_TO_COORD_ANY_MEANS,
            &[
                ped.a,
                ped.b,
                d[0],
                d[1],
                speed.to_bits() as u64,
                0,
                0,
                0,
                0,
                (-1.0f32).to_bits() as u64,
            ],
        );
    }

    /// Flags of the original game's own script (`pb_prostitute`). With 1 alone, the way in blocked, she walks round and pulls the driver out (seen in game).
    pub fn task_enter_vehicle(&self, ped: Entity, veh: Entity, timeout_ms: i32, seat: i32, speed: f32) {
        self.call_void(
            native_id::TASK_ENTER_VEHICLE,
            &[
                ped.a,
                ped.b,
                veh.a,
                veh.b,
                timeout_ms as u32 as u64,
                seat as u32 as u64,
                speed.to_bits() as u64,
                0x80_0001,
            ],
        );
    }

    pub fn task_leave_any_vehicle(&self, ped: Entity, flags: i32) {
        self.call_void(
            native_id::TASK_LEAVE_ANY_VEHICLE,
            &[ped.a, ped.b, 0, flags as u32 as u64],
        );
    }

    /// No flag, as the game's scripts call it. Style 5 runs (5 to 6 m/s measured in game), 0 walks away
    /// (2 m/s). 8 also takes a car.
    pub fn task_flee_ped(&self, ped: Entity, threat: Entity, run: bool) {
        let style = if run { 5 } else { 0 };
        self.call_void(native_id::TASK_FLEE_PED, &[ped.a, ped.b, threat.a, threat.b, style, 0]);
    }

    pub fn task_wander_standard(&self, ped: Entity) {
        self.call_void(
            native_id::TASK_WANDER_STANDARD,
            &[ped.a, ped.b, (10.0f32).to_bits() as u64, 10],
        );
    }

    pub fn task_turn_ped_to_face_entity(&self, ped: Entity, target: Entity, duration_ms: i32) {
        self.call_void(
            native_id::TASK_TURN_PED_TO_FACE_ENTITY,
            &[
                ped.a,
                ped.b,
                target.a,
                target.b,
                duration_ms as u32 as u64,
                0,
                0,
                0,
            ],
        );
    }

    /// Walks `ped` directly to `local_offset` relative to `entity` with full walk locomotion
    /// (verified RVA `0x44C5B20` -> `0x44E7600`, ignores vehicle navmesh padding).
    pub fn task_go_straight_to_coord_relative_to_entity(
        &self,
        ped: Entity,
        entity: Entity,
        local_offset: Vec3,
        speed: f32,
        timeout_ms: i32,
        flags: i32,
    ) {
        if !ped.is_valid() || !entity.is_valid() {
            return;
        }
        let off = local_offset.to_cells();
        self.call_void(
            native_id::TASK_GO_STRAIGHT_TO_COORD_RELATIVE_TO_ENTITY,
            &[
                ped.a,
                ped.b,
                entity.a,
                entity.b,
                off[0],
                off[1],
                speed.to_bits() as u64,
                timeout_ms as u32 as u64,
                flags as u32 as u64,
            ],
        );
    }

    pub fn task_start_scenario_in_place_hash(&self, ped: Entity, scenario_hash: u32, heading: f32) {
        self.call_void(
            native_id::TASK_START_SCENARIO_IN_PLACE_HASH,
            &[
                ped.a,
                ped.b,
                scenario_hash as u64,
                0xFFFF_FFFFu32 as u64,
                1,
                0,
                heading.to_bits() as u64,
                0,
            ],
        );
    }

    /// Runs the ped's tasks and pose now instead of on the next frame. No effect without the native.
    pub fn force_ped_ai_and_animation_update(&self, ped: Entity) {
        if ped.is_valid() && self.has_native(native_id::FORCE_PED_AI_AND_ANIMATION_UPDATE) {
            self.call_void(native_id::FORCE_PED_AI_AND_ANIMATION_UPDATE, &[ped.a, ped.b, 0, 0]);
        }
    }

    /// The next `clear_ped_tasks` leaves the ped's scenario at once (blended) instead of letting the
    /// current loop play out. No effect without the native.
    pub fn set_ped_should_play_immediate_scenario_exit(&self, ped: Entity) {
        if ped.is_valid() && self.has_native(native_id::SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT) {
            self.call_void(native_id::SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT, &[ped.a, ped.b]);
        }
    }

    /// A short exit clip instead (0.4-0.7 s), when the scenario has one: what the ped holds stays in its hand.
    pub fn set_ped_should_play_quick_scenario_exit(&self, ped: Entity, at: Vec3) {
        let c = at.to_cells();
        self.call_void(native_id::SET_PED_SHOULD_PLAY_QUICK_SCENARIO_EXIT, &[ped.a, ped.b, c[0], c[1], 0]);
    }

    /// Same, 1.5-2.3 s, for every scenario; a calm clip despite its name.
    pub fn set_ped_should_play_flee_scenario_exit(&self, ped: Entity, from: Vec3) {
        let c = from.to_cells();
        self.call_void(native_id::SET_PED_SHOULD_PLAY_FLEE_SCENARIO_EXIT, &[ped.a, ped.b, c[0], c[1], 1]);
    }

    pub fn start_ped_phone(&self, ped: Entity, mode: u64) {
        if ped.is_valid() && self.has_native(native_id::START_PED_PHONE) {
            let indefinite = u64::from((-1.0f32).to_bits());
            self.call_void(native_id::START_PED_PHONE, &[ped.a, ped.b, 0, mode, indefinite, 0, 0, 0]);
        }
    }

    pub fn put_ped_phone_away(&self, ped: Entity) {
        if self.has_native(native_id::STOP_PED_PHONE) {
            self.call_void(native_id::STOP_PED_PHONE, &[ped.a, ped.b, 0, 0]);
        }
    }

    /// What the game put in the ped's hands under that name; invalid when nothing.
    pub fn get_ped_register_prop(&self, ped: Entity, register: u32) -> Entity {
        self.call_entity(native_id::GET_PED_REGISTER_PROP, &[ped.a, ped.b, u64::from(register), 0])
    }

    /// `DELETE_ENTITY` ignores a prop the game owns (measured): it is claimed first.
    pub fn delete_prop(&self, mut prop: Entity) {
        self.call_void(native_id::SET_ENTITY_AS_MISSION_ENTITY, &[prop.a, prop.b, 1, 1]);
        let ptr = (&raw mut prop) as u64;
        self.call_void(native_id::DELETE_ENTITY, &[ptr]);
    }

    #[allow(dead_code)]
    pub fn clear_ped_tasks_immediately(&self, ped: Entity) {
        if ped.is_valid() {
            self.call_void(native_id::CLEAR_PED_TASKS_IMMEDIATELY, &[ped.a, ped.b, 0, 0]);
        }
    }

    /// Same native with its first flag set: once she is moved out, the game still keeps her seat for her, and
    /// the seat stays at its occupied height (measured in game: it sinks up to 4 cm without the flag).
    pub fn clear_ped_tasks_keep_seat(&self, ped: Entity) {
        if ped.is_valid() {
            self.call_void(native_id::CLEAR_PED_TASKS_IMMEDIATELY, &[ped.a, ped.b, 1, 0]);
        }
    }

    pub fn set_entity_heading(&self, entity: Entity, heading_rad: f32) {
        if entity.is_valid() && heading_rad.is_finite() {
            self.call_void(
                native_id::SET_ENTITY_HEADING,
                &[entity.a, entity.b, heading_rad.to_bits() as u64],
            );
        }
    }

    pub fn set_ped_can_head_ik(&self, ped: Entity, allow: bool) {
        if ped.is_valid() {
            self.call_void(native_id::SET_PED_CAN_HEAD_IK, &[ped.a, ped.b, u64::from(allow)]);
        }
    }

    /// Verified `SET_IK_TARGET` (`+0x4BD7220`, 11 cells): points `ped`'s head gaze
    /// smoothly toward `target_entity`'s head bone (`31086`).
    pub fn set_head_ik_target_entity(&self, ped: Entity, target_entity: Entity, bone_id: i32) {
        if !ped.is_valid() || !target_entity.is_valid() || !self.has_native(native_id::SET_IK_TARGET) {
            return;
        }
        let zero = Vec3::default().to_cells();
        self.call_void(
            native_id::SET_IK_TARGET,
            &[
                ped.a,
                ped.b,
                1, // IK_PART_HEAD
                target_entity.a,
                target_entity.b,
                bone_id as u32 as u64,
                zero[0],
                zero[1],
                0,   // flags
                450, // blendInMs
                450, // blendOutMs
            ],
        );
    }

    /// `SET_IK_TARGET` with `IK_PART_ARM_LEFT` / `IK_PART_ARM_RIGHT` (`3` / `4`, original numbering) and no entity:
    /// `ped`'s hand reaches toward the world point `target`. Verified in game 2026-12-26 on Jason's right arm:
    /// his hand bone lands ~10 to 17 cm off the point, by the pose. With an entity and a bone (id or
    /// index) his hand stayed at the same place whatever the bone. Held only while called every frame.
    pub fn set_arm_ik_target_world(&self, ped: Entity, right: bool, target: Vec3) {
        if !ped.is_valid() || !self.has_native(native_id::SET_IK_TARGET) {
            return;
        }
        let o = target.to_cells();
        let part = if right { 4 } else { 3 };
        self.call_void(native_id::SET_IK_TARGET, &[ped.a, ped.b, part, 0, 0, 0, o[0], o[1], 0, 450, 450]);
    }

    /// Verified `VEHICLE::ROLL_DOWN_WINDOW` (`+0x4A8DA70`, 3 cells: `0`=FL, `1`=FR).
    pub fn roll_down_window(&self, veh: Entity, window_idx: i32) -> bool {
        if !veh.is_valid() || !(0..=7).contains(&window_idx) || !self.has_native(native_id::ROLL_DOWN_WINDOW) {
            return false;
        }
        self.call_void(native_id::ROLL_DOWN_WINDOW, &[veh.a, veh.b, window_idx as u32 as u64]);
        true
    }

    /// Verified `VEHICLE::ROLL_UP_WINDOW` (`+0x4A8DB30`, 3 cells: `0`=FL, `1`=FR).
    pub fn roll_up_window(&self, veh: Entity, window_idx: i32) -> bool {
        if !veh.is_valid() || !(0..=7).contains(&window_idx) || !self.has_native(native_id::ROLL_UP_WINDOW) {
            return false;
        }
        self.call_void(native_id::ROLL_UP_WINDOW, &[veh.a, veh.b, window_idx as u32 as u64]);
        true
    }

    /// Verified `VEHICLE::IS_VEHICLE_WINDOW_INTACT` (`+0x4A8ABD0`, 3 cells).
    pub fn is_vehicle_window_intact(&self, veh: Entity, window_idx: i32) -> Option<bool> {
        if !veh.is_valid()
            || !(0..=7).contains(&window_idx)
            || !self.has_native(native_id::IS_VEHICLE_WINDOW_INTACT)
        {
            return None;
        }
        Some(self.call_bool(
            native_id::IS_VEHICLE_WINDOW_INTACT,
            &[veh.a, veh.b, window_idx as u32 as u64],
        ))
    }

    /// Verified `GET_CURRENT_LANGUAGE` (`+0x3E93220`): returns `joaat("<iso2>")`,
    /// e.g. `0xAA17_6149` for French (`fr`).
    pub fn get_current_language_hash(&self) -> u32 {
        if !self.has_native(native_id::GET_CURRENT_LANGUAGE) {
            return 0;
        }
        self.call_u32(native_id::GET_CURRENT_LANGUAGE, &[])
    }

    /// Verified voice hashes for the two protagonists (`joaat("jason")` / `joaat("lucia")`),
    /// both confirmed loaded (`valid: true` in `sub_1412B7C80` / `sub_1453E9EA0`).
    pub const PLAYER_VOICE_JASON: u32 = 0x257E_5BAC;
    pub const PLAYER_VOICE_LUCIA: u32 = 0x2FE5_AF54;

    /// Verified `PLAY_PED_AMBIENT_SPEECH_NATIVE` (`+0x4BF3050`, decoded via `sub_142AAA9E0`).
    /// Uses `joaat_partial(context_name)` (the engine applies the final JOAAT avalanche itself),
    /// explicit `voice_hash` (or `0` for the ped's default voice), optional 1-based `variation`
    /// (`req[3]` low, read at `sub_142AAA9E0 +0x96`), `PARAMS = 0xF85D_D899` so
    /// `IS_AMBIENT_SPEECH_PLAYING` reports `true` (confirmed in game on 16/16 contexts for Jason
    /// and Lucia), and `req[7] hi = 2` (`native.zscript f_1bb42` default).
    pub fn play_ped_ambient_speech_var_as(
        &self,
        ped: Entity,
        voice_hash: u32,
        context_name: &str,
        variation: Option<u32>,
    ) -> bool {
        if !ped.is_valid() || !self.has_native(native_id::PLAY_PED_AMBIENT_SPEECH_NATIVE) {
            return false;
        }
        const SPEECH_PARAMS_AMBIENT: u32 = 0xF85D_D899;
        let ctx_hash = joaat_partial(context_name);
        let var_cell = variation.unwrap_or(0xFFFF_FFFF);
        let mut req = [0u64; 12];
        req[2] = u64::from(ctx_hash) | (u64::from(voice_hash) << 32);
        req[3] = u64::from(var_cell) | (u64::from(SPEECH_PARAMS_AMBIENT) << 32);
        req[4] = 4u64 << 32;
        req[5] = 2u64;
        req[7] = 2u64 << 32;
        req[8] = 0x0001_0101_0000_0002u64;
        self.call_bool(
            native_id::PLAY_PED_AMBIENT_SPEECH_NATIVE,
            &[ped.a, ped.b, req.as_mut_ptr() as u64],
        )
    }

    /// Verified `AUDIO::IS_AMBIENT_SPEECH_PLAYING` (`+0x4BF5270`, 2 cells).
    pub fn is_ambient_speech_playing(&self, ped: Entity) -> bool {
        self.entity_flag(native_id::IS_AMBIENT_SPEECH_PLAYING, ped)
    }

    pub fn get_clock_hours(&self) -> u8 {
        (self.call_i32(native_id::GET_CLOCK_HOURS, &[]).rem_euclid(24)) as u8
    }

    pub fn get_rain_level(&self) -> f32 {
        let r = self.call_f32(native_id::GET_RAIN_LEVEL, &[]);
        if r.is_finite() { r.clamp(0.0, 1.0) } else { 0.0 }
    }

    pub fn get_prev_weather_hash(&self) -> u32 {
        self.call_u32(native_id::GET_PREV_WEATHER_TYPE_HASH_NAME, &[])
    }

    pub fn get_player_wanted_level(&self, player_ped: Entity) -> i32 {
        self.call_i32(native_id::GET_PLAYER_WANTED_LEVEL, &[player_ped.a, player_ped.b])
    }

    pub fn raise_player_wanted_level(&self, player_ped: Entity, stars: i32) {
        self.call_void(
            native_id::VI_RAISE_PLAYER_WANTED_LEVEL,
            &[player_ped.a, player_ped.b, stars.clamp(1, 5) as u64],
        );
    }

    pub fn restore_ped_stamina(&self, ped: Entity, amount: f32) {
        self.call_void(
            native_id::RESTORE_PED_STAMINA,
            &[ped.a, ped.b, amount.to_bits() as u64],
        );
    }

    pub fn charge_special_ability(&self, ped: Entity, delta: f32) {
        self.call_void(
            native_id::VI_CHARGE_SPECIAL_ABILITY,
            &[ped.a, ped.b, 0, delta.to_bits() as u64, 1, 0],
        );
    }

    pub fn set_health_recharge_multiplier(&self, ped: Entity, mult: f32) {
        self.call_void(
            native_id::SET_HEALTH_RECHARGE_MULTIPLIER,
            &[ped.a, ped.b, mult.to_bits() as u64],
        );
    }

    pub fn is_point_on_road(&self, pos: Vec3, veh: Entity) -> bool {
        let p = pos.to_cells();
        self.call_bool(native_id::IS_POINT_ON_ROAD, &[p[0], p[1], veh.a, veh.b])
    }

    pub fn get_closest_vehicle_node(&self, pos: Vec3) -> Option<(Vec3, f32)> {
        let p = pos.to_cells();
        let mut out_pos = Vec3::default();
        // Script cells are 8 bytes: room for a whole one, here as for the other outputs.
        let mut out_heading = [0.0f32; 2];
        let ok = self.call_bool(
            native_id::GET_CLOSEST_VEHICLE_NODE_WITH_HEADING,
            &[
                p[0],
                p[1],
                (&raw mut out_pos) as u64,
                (&raw mut out_heading) as u64,
                1,
                3.0f32.to_bits() as u64,
                0,
            ],
        );
        if ok && out_pos.is_finite_valid() {
            Some((out_pos, out_heading[0]))
        } else {
            None
        }
    }

    /// He did `kind` to `ped` within the last half second.
    pub fn has_interacted_with_player(&self, ped: Entity, kind: u32) -> bool {
        self.has_native(native_id::HAS_INTERACTED_WITH_PLAYER)
            && self.has_native(native_id::GET_PLAYER_INDEX)
            && self.call_bool(
                native_id::HAS_INTERACTED_WITH_PLAYER,
                &[ped.a, ped.b, u64::from(self.call_u32(native_id::GET_PLAYER_INDEX, &[])), u64::from(kind), 500],
            )
    }

    /// The game's own voice of that ped.
    pub fn is_any_speech_playing(&self, ped: Entity) -> bool {
        self.has_native(native_id::IS_ANY_SPEECH_PLAYING) && self.call_bool(native_id::IS_ANY_SPEECH_PLAYING, &[ped.a, ped.b])
    }

    /// What the ground is made of just under `pos`; `None`: unknown.
    pub fn ground_material(&self, pos: Vec3) -> Option<u32> {
        self.ground_material_and_z(pos).0
    }

    /// What the ground is made of and its height just under `pos` in one native call.
    pub fn ground_material_and_z(&self, pos: Vec3) -> (Option<u32>, Option<f32>) {
        let (mut z, mut material, mut other) = (0u64, 0u64, [0u64; 2]);
        let p = pos.to_cells();
        let ok = self.has_native(native_id::GROUND_MATERIAL)
            && self.call_bool(
                native_id::GROUND_MATERIAL,
                &[p[0], p[1], 1, 0, (&raw mut z) as u64, (&raw mut material) as u64, (&raw mut other) as u64],
            );
        if !ok {
            return (None, None);
        }
        let mat = (material as u32 != 0).then_some(material as u32);
        let zf = f32::from_bits(z as u32);
        let gz = (zf.is_finite() && zf.abs() < 4000.0).then_some(zf);
        (mat, gz)
    }

    /// `false` without the native.
    pub fn is_entity_a_vehicle(&self, e: Entity) -> bool {
        self.has_native(native_id::IS_ENTITY_A_VEHICLE) && self.call_bool(native_id::IS_ENTITY_A_VEHICLE, &[e.a, e.b])
    }

    /// How busy the game makes the road at `node`; `None`: unknown.
    pub fn road_traffic(&self, node: Vec3) -> Option<i32> {
        let (mut density, mut flags) = ([-1i32; 2], [0i32; 2]);
        let p = node.to_cells();
        let ok = self.has_native(native_id::GET_VEHICLE_NODE_PROPERTIES)
            && self.call_bool(native_id::GET_VEHICLE_NODE_PROPERTIES, &[p[0], p[1], (&raw mut density) as u64, (&raw mut flags) as u64]);
        (ok && density[0] >= 0).then_some(density[0])
    }

    pub fn get_safe_coord_for_ped(&self, pos: Vec3, on_pavement: bool) -> Option<Vec3> {
        let p = pos.to_cells();
        let mut out = Vec3::default();
        let ok = self.call_bool(
            native_id::GET_SAFE_COORD_FOR_PED,
            &[p[0], p[1], u64::from(on_pavement), (&raw mut out) as u64, 16],
        );
        if ok && out.is_finite_valid() {
            Some(out)
        } else {
            None
        }
    }

    pub fn get_ground_z(&self, pos: Vec3) -> Option<f32> {
        let p = pos.to_cells();
        let mut out_z = [0.0f32; 2];
        let mut normal = Vec3::default();
        let ok = self.call_bool(
            native_id::GET_GROUND_Z_AND_NORMAL,
            &[p[0], p[1], (&raw mut out_z) as u64, (&raw mut normal) as u64],
        );
        let z = out_z[0];
        if ok && z.is_finite() && z.abs() < 4000.0 {
            Some(z)
        } else {
            None
        }
    }

    /// Bullets of anyone (last flags at 0): at 1 the game only reports the player's own (measured in game).
    pub fn is_bullet_near(&self, pos: Vec3, radius: f32) -> bool {
        let p = pos.to_cells();
        let r = radius.to_bits() as u64;
        self.call_bool(native_id::IS_BULLET_IN_AREA, &[p[0], p[1], r, 0])
            || self.call_bool(native_id::HAS_BULLET_IMPACTED_IN_AREA, &[p[0], p[1], r, 0, 0])
    }

    /// Bullets or explosions of anyone within `radius`.
    pub fn is_gunfire_near(&self, pos: Vec3, radius: f32) -> bool {
        self.is_bullet_near(pos, radius) || self.is_explosion_near(pos, radius)
    }

    pub fn is_explosion_near(&self, pos: Vec3, radius: f32) -> bool {
        let p = pos.to_cells();
        // Sign-extended `-1i64` (`0xFFFF_FFFF_FFFF_FFFF`) matches any explosion type.
        self.call_bool(
            native_id::IS_EXPLOSION_IN_SPHERE,
            &[(-1i32 as i64) as u64, p[0], p[1], radius.to_bits() as u64],
        )
    }

    /// `EVENT::IS_SHOCKING_EVENT_IN_SPHERE` (4 cells: event_type, pos, radius). `false` when the
    /// native is missing. The types are unnamed: the defaults come from the game's scripts.
    pub fn is_shocking_event_in_sphere(&self, event_type: i32, pos: Vec3, radius: f32) -> bool {
        if !self.has_native(native_id::IS_SHOCKING_EVENT_IN_SPHERE) {
            return false;
        }
        let p = pos.to_cells();
        self.call_bool(
            native_id::IS_SHOCKING_EVENT_IN_SPHERE,
            &[event_type as u32 as u64, p[0], p[1], radius.to_bits() as u64],
        )
    }

    /// `Some(true)` if the ped is male, `Some(false)` if female, `None` if native unavailable.
    pub fn is_ped_male(&self, ped: Entity) -> Option<bool> {
        if !ped.is_valid() || !self.has_native(native_id::IS_PED_MALE) {
            return None;
        }
        Some(self.call_bool(native_id::IS_PED_MALE, &[ped.a, ped.b]))
    }

    #[allow(dead_code)]
    pub fn get_secondary_player_ped(&self) -> Entity {
        if !self.has_native(native_id::VI_GET_SECONDARY_PLAYER_PED) {
            return Entity::NONE;
        }
        self.call_entity(native_id::VI_GET_SECONDARY_PLAYER_PED, &[])
    }

    /// Game clock in ms (`None`: native absent).
    pub fn game_timer(&self) -> Option<i32> {
        self.call_raw(native_id::GET_GAME_TIMER, &[]).map(|r| r[0] as i32)
    }

    pub fn has_clear_los_to_coord(&self, e: Entity, to: Vec3, flag_a: bool, flag_b: bool) -> Option<bool> {
        if !e.is_valid() || !to.is_finite_valid() {
            return None;
        }
        let c = to.to_cells();
        self.call_raw(
            native_id::HAS_ENTITY_CLEAR_LOS_TO_COORD,
            &[e.a, e.b, c[0], c[1], u64::from(flag_a), u64::from(flag_b)],
        )
        .map(|r| (r[0] & 0xFF) != 0)
    }

    pub fn get_vehicle_door_lock_status(&self, veh: Entity) -> Option<i32> {
        if !veh.is_valid() {
            return None;
        }
        self.call_raw(native_id::GET_VEHICLE_DOOR_LOCK_STATUS, &[veh.a, veh.b]).map(|r| r[0] as i32)
    }

    pub fn set_vehicle_doors_locked(&self, veh: Entity, status: i32) {
        if veh.is_valid() {
            self.call_void(native_id::SET_VEHICLE_DOORS_LOCKED, &[veh.a, veh.b, status as u32 as u64]);
        }
    }

    /// To the other front seat, from inside. Never towards someone who sits there: it puts him out (seen in game).
    pub fn task_change_seat(&self, ped: Entity, veh: Entity) {
        self.call_void(native_id::TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT, &[ped.a, ped.b, veh.a, veh.b, 0]);
    }

    pub fn is_vehicle_a_convertible(&self, veh: Entity) -> bool {
        veh.is_valid() && self.call_bool(native_id::IS_VEHICLE_A_CONVERTIBLE, &[veh.a, veh.b, 0])
    }

    /// Warm dome light under the roof, for this frame only. Day and night alike: no verified native tells
    /// a tunnel or a covered car park, where an hour test would switch it off (night shots: 5 = dim, 20 = bright, 80 = blown out).
    /// Caches `roof_z` for the vehicle and tracks the last drawn frame so non-elected script threads can catch up
    /// on skipped frames without double-drawing.
    pub fn draw_cabin_light(&self, veh: Entity) {
        if !veh.is_valid() {
            self.clear_cabin_light();
            return;
        }
        let frame = self.frame_count();
        // Fast path: vehicle roof height already cached — update and draw under a single lock.
        let mut draw: Option<(Entity, f32)> = None;
        let mut miss = false;
        if let Ok(mut s) = CABIN_LIGHT.lock() {
            if s.veh == veh && s.roof_z.is_finite() {
                let z = s.roof_z;
                draw = s.set_and_take_draw(veh, z, frame);
            } else {
                miss = true;
            }
        }
        if miss {
            let Some(roof_z) = self
                .get_model_dimensions(self.get_entity_model_key(veh))
                .map(|(_, max)| max.z - 0.12)
            else {
                return;
            };
            draw = CABIN_LIGHT
                .lock()
                .ok()
                .and_then(|mut s| s.set_and_take_draw(veh, roof_z, frame));
        }
        if let Some((veh, z)) = draw {
            CABIN_LIGHT_ACTIVE.store(true, Ordering::Release);
            self.draw_cabin_light_at(veh, z);
        }
    }

    /// Re-draws the cached cabin light for `frame` if not drawn yet (skipped elected-thread frame or transient pause tick).
    pub fn draw_cabin_light_catchup(&self, frame: i64) {
        let draw = CABIN_LIGHT
            .lock()
            .ok()
            .and_then(|mut s| s.take_catchup_draw(frame));
        if let Some((veh, z)) = draw {
            self.draw_cabin_light_at(veh, z);
        }
    }

    /// Stops any cached cabin light catch-up draws immediately and logs one summary line for the session.
    pub fn clear_cabin_light(&self) {
        if CABIN_LIGHT_ACTIVE.swap(false, Ordering::AcqRel)
            && let Ok(mut s) = CABIN_LIGHT.lock()
        {
            if s.draws > 0 {
                log_line(format_args!(
                    "cabin_light: draws={} catchups={} gaps={} max_gap={} roof_z={:.2}",
                    s.draws, s.catchups, s.gaps, s.max_gap, s.roof_z
                ));
            }
            s.clear();
        }
    }

    fn draw_cabin_light_at(&self, veh: Entity, roof_z: f32) {
        if !veh.is_valid() || !self.does_entity_exist(veh) {
            return;
        }
        let at = self.get_offset_from_entity_in_world_coords(veh, Vec3::new(0.0, 0.25, roof_z));
        if at.is_finite_valid() {
            let (p, range, intensity) = (at.to_cells(), 2.0f32, 12.0f32);
            self.call_void(
                native_id::DRAW_LIGHT_WITH_RANGE,
                &[p[0], p[1], 255, 214, 170, u64::from(range.to_bits()), u64::from(intensity.to_bits())],
            );
        }
    }

    /// Runs to the driver's door and pulls him out. 1 as in the game's scripts, and 512, which they add for the seats on
    /// the left only (1024 for those on the right): by the left door.
    pub fn task_take_the_wheel(&self, ped: Entity, veh: Entity) {
        self.call_void(
            native_id::TASK_ENTER_VEHICLE,
            &[ped.a, ped.b, veh.a, veh.b, 20_000, u64::from(-1i32 as u32), u64::from(3.0f32.to_bits()), 0x201],
        );
    }

    /// The same for the front passenger's seat, by the right door: whoever sits there is pulled out.
    pub fn task_take_front_passenger_seat(&self, ped: Entity, veh: Entity) {
        self.call_void(
            native_id::TASK_ENTER_VEHICLE,
            &[ped.a, ped.b, veh.a, veh.b, 20_000, 0, u64::from(3.0f32.to_bits()), 0x401],
        );
    }

    /// Speed (m/s) and style of the game's scripts.
    pub fn task_drive_away(&self, ped: Entity, veh: Entity) {
        self.call_void(native_id::TASK_VEHICLE_DRIVE_WANDER, &[ped.a, ped.b, veh.a, veh.b, u64::from(20.0f32.to_bits()), 1_065_095, 0]);
    }

    /// `false` as long as he does not have it.
    pub fn draw_weapon(&self, ped: Entity, weapon: u32) -> bool {
        let has = self.call_bool(native_id::HAS_PED_GOT_WEAPON, &[ped.a, ped.b, u64::from(weapon), 0, 0]);
        if has {
            self.call_void(native_id::SET_CURRENT_PED_WEAPON, &[ped.a, ped.b, u64::from(weapon), 1, 0, 0, 0, 4]);
        }
        has
    }

    pub fn task_combat_ped(&self, ped: Entity, target: Entity) {
        if ped.is_valid() && target.is_valid() {
            self.call_void(native_id::TASK_COMBAT_PED, &[ped.a, ped.b, target.a, target.b, 0, 16, 0, 0]);
        }
    }

    /// `ped` joins the relationship group of `other`: no blows between them.
    pub fn take_side_of(&self, ped: Entity, other: Entity) {
        self.set_group(ped, native_id::GET_PED_RELATIONSHIP_GROUP_HASH, other);
    }

    /// Back to the group of her own kind.
    pub fn take_own_side(&self, ped: Entity) {
        self.set_group(ped, native_id::GET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH, ped);
    }

    fn set_group(&self, ped: Entity, getter: u64, of: Entity) {
        if self.has_native(getter)
            && let Some(group) = self.call_raw(getter, &[of.a, of.b]).map(|r| r[0] & 0xFFFF_FFFF).filter(|&g| g != 0)
        {
            self.call_void(native_id::SET_PED_RELATIONSHIP_GROUP_HASH, &[ped.a, ped.b, group]);
        }
    }

    pub fn has_entity_been_damaged_by_any_ped(&self, e: Entity) -> bool {
        self.entity_flag(native_id::HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED, e)
    }

    /// `by` himself, or the car he drives, has hurt her at some time (both flags set, like 541 of the 579 calls of the
    /// game's scripts). `false` without the native.
    pub fn was_hurt_by(&self, ped: Entity, by: Entity) -> bool {
        self.has_native(native_id::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY)
            && self.call_bool(native_id::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY, &[ped.a, ped.b, by.a, by.b, 1, 1])
    }

    /// The game names him, or the car he is in, as what killed her.
    pub fn was_killed_by(&self, ped: Entity, by: Entity) -> bool {
        if !self.has_native(native_id::GET_PED_SOURCE_OF_DEATH) {
            return false;
        }
        let source = self.call_entity(native_id::GET_PED_SOURCE_OF_DEATH, &[ped.a, ped.b]);
        source.is_valid() && (source == by || source == self.get_vehicle_ped_is_using(by))
    }

    pub fn has_entity_been_damaged_by_any_vehicle(&self, e: Entity) -> bool {
        self.entity_flag(native_id::HAS_ENTITY_BEEN_DAMAGED_BY_ANY_VEHICLE, e)
    }

    pub fn is_ped_fleeing(&self, ped: Entity) -> bool {
        self.entity_flag(native_id::IS_PED_FLEEING, ped)
    }

    /// Hands up, held at gunpoint.
    pub fn is_ped_intimidated(&self, ped: Entity) -> bool {
        self.entity_flag(native_id::IS_PED_INTIMIDATED, ped)
    }

    pub fn is_entity_on_screen(&self, e: Entity) -> bool {
        self.entity_flag(native_id::IS_ENTITY_ON_SCREEN, e)
    }

    /// Playing (or walking to) her waiting pose. `true` without the native: nothing to put right.
    pub fn is_ped_in_scenario(&self, ped: Entity) -> bool {
        !self.has_native(native_id::IS_PED_USING_ANY_SCENARIO)
            || self.call_bool(native_id::IS_PED_USING_ANY_SCENARIO, &[ped.a, ped.b, 0])
    }

    /// Silences the voice the game gives her, lines and cries, for good: the mod's own one speaks.
    pub fn silence_game_voice(&self, ped: Entity) {
        for id in [native_id::STOP_PED_SPEAKING, native_id::DISABLE_PED_PAIN_AUDIO] {
            if self.has_native(id) {
                self.call_void(id, &[ped.a, ped.b, 1]);
            }
        }
    }

    /// Attached to anything (a car on a tow truck / flatbed hook).
    pub fn is_entity_attached(&self, e: Entity) -> bool {
        self.entity_flag(native_id::IS_ENTITY_ATTACHED, e)
    }

    pub fn is_ped_ducking(&self, ped: Entity) -> bool {
        self.entity_flag(native_id::IS_PED_DUCKING, ped)
    }

    pub fn get_gameplay_cam_rot(&self, rot_order: i32) -> Option<Vec3> {
        if !self.has_native(native_id::GET_GAMEPLAY_CAM_ROT) {
            return None;
        }
        let r = self.call_vec3(native_id::GET_GAMEPLAY_CAM_ROT, &[rot_order as u32 as u64]);
        (r.x.is_finite() && r.y.is_finite() && r.z.is_finite()).then_some(r)
    }

    pub fn is_control_just_pressed(&self, action_hash: u32) -> bool {
        self.call_bool(native_id::IS_CONTROL_JUST_PRESSED, &[0, action_hash as u64])
    }

    /// Blocks `action_hash` on pad 0 for this frame (no-op when the native is missing).
    pub fn disable_control_action(&self, action_hash: u32) {
        if action_hash != 0 && self.has_native(native_id::DISABLE_CONTROL_ACTION) {
            self.call_void(native_id::DISABLE_CONTROL_ACTION, &[0, action_hash as u64, 1]);
        }
    }

    /// Re-enables `action_hash` on pad 0 for this frame (no-op when the native is missing).
    pub fn enable_control_action(&self, action_hash: u32) {
        if action_hash != 0 && self.has_native(native_id::ENABLE_CONTROL_ACTION) {
            self.call_void(native_id::ENABLE_CONTROL_ACTION, &[0, action_hash as u64, 1]);
        }
    }

    /// Grants pad 0 exclusive ownership of `action_hash` for this frame (no-op when the native is missing).
    pub fn set_input_exclusive(&self, action_hash: u32) {
        if action_hash != 0 && self.has_native(native_id::SET_INPUT_EXCLUSIVE) {
            self.call_void(native_id::SET_INPUT_EXCLUSIVE, &[0, action_hash as u64]);
        }
    }

    pub fn get_cam_rot(&self, cam: i32, rot_order: i32) -> Option<Vec3> {
        if cam == 0 || !self.has_native(native_id::GET_CAM_ROT) {
            return None;
        }
        let r = self.call_vec3(native_id::GET_CAM_ROT, &[cam as u32 as u64, rot_order as u32 as u64]);
        (r.x.is_finite() && r.y.is_finite() && r.z.is_finite()).then_some(r)
    }

    pub fn get_gameplay_cam_coord(&self) -> Option<Vec3> {
        if !self.has_native(native_id::GET_GAMEPLAY_CAM_COORD) {
            return None;
        }
        let c = self.call_vec3(native_id::GET_GAMEPLAY_CAM_COORD, &[]);
        c.is_finite_valid().then_some(c)
    }

    fn entity_flag(&self, id: u64, e: Entity) -> bool {
        e.is_valid() && self.has_native(id) && self.call_bool(id, &[e.a, e.b])
    }

    pub fn is_entity_on_fire(&self, e: Entity) -> bool {
        self.entity_flag(native_id::IS_ENTITY_ON_FIRE, e)
    }

    pub fn is_entity_in_water(&self, e: Entity) -> bool {
        self.entity_flag(native_id::IS_ENTITY_IN_WATER, e)
    }

    pub fn is_entity_upside_down(&self, e: Entity) -> bool {
        self.entity_flag(native_id::IS_ENTITY_UPSIDEDOWN, e)
    }

    /// What a ray meets first between two points (map, objects, plants, vehicles, people): `Some(Some(metres))`,
    /// `Some(None)` when nothing does, `None` without an answer.
    pub fn ray_hit(&self, from: Vec3, to: Vec3) -> Option<Option<f32>> {
        self.ray(from, to, RAY_EVERYTHING).map(|(hit, _)| hit)
    }

    /// The entity a ray meets first.
    pub fn ray_entity(&self, from: Vec3, to: Vec3) -> Option<Entity> {
        self.ray(from, to, RAY_EVERYTHING).map(|(_, e)| e).filter(|e| e.is_valid())
    }

    /// Does the map stand between two points: walls, floors, bridges, but neither people nor vehicles.
    pub fn ray_meets_map(&self, from: Vec3, to: Vec3) -> Option<bool> {
        self.ray(from, to, RAY_MAP).map(|(hit, _)| hit.is_some())
    }

    /// How far the way from one point to the other is free of walls and objects, a closed door among them.
    pub fn reach(&self, from: Vec3, to: Vec3) -> Option<f32> {
        self.ray(from, to, RAY_MAP | RAY_OBJECTS).map(|(hit, _)| hit.unwrap_or_else(|| from.dist(to)))
    }

    /// Room of its interior `e` is in.
    pub fn room_of(&self, e: Entity) -> Option<u32> {
        self.has_native(native_id::GET_ROOM_KEY_FROM_ENTITY)
            .then(|| self.call_u32(native_id::GET_ROOM_KEY_FROM_ENTITY, &[e.a, e.b]))
    }

    /// Interior `e` is in (0 = outside).
    pub fn interior_of(&self, e: Entity) -> Option<u32> {
        self.has_native(native_id::GET_INTERIOR_FROM_ENTITY)
            .then(|| self.call_u32(native_id::GET_INTERIOR_FROM_ENTITY, &[e.a, e.b]))
    }

    /// Interior of the camera on screen (0 = outside).
    pub fn interior_of_view(&self) -> Option<u32> {
        self.has_native(native_id::GET_INTERIOR_FROM_PRIMARY_VIEW)
            .then(|| self.call_u32(native_id::GET_INTERIOR_FROM_PRIMARY_VIEW, &[]))
    }

    fn ray(&self, from: Vec3, to: Vec3, flags: u64) -> Option<(Option<f32>, Entity)> {
        const DONE: u32 = 2;
        let (a, b) = (from.to_cells(), to.to_cells());
        let ray = self.call_raw(native_id::START_SHAPE_TEST_RAY, &[a[0], a[1], b[0], b[1], flags, 0, 0, 4])?[0] as u32;
        let (mut hit, mut at, mut normal, mut e) = (0u64, Vec3::default(), Vec3::default(), [0u64; 2]);
        let state = self.call_u32(
            native_id::GET_SHAPE_TEST_RESULT,
            &[u64::from(ray), &raw mut hit as u64, &raw mut at as u64, &raw mut normal as u64, &raw mut e as u64, 0],
        );
        (state == DONE).then(|| ((hit & 0xFF != 0).then(|| from.dist(at)), Entity { a: e[0], b: e[1] }))
    }

    /// `Some(visible)` when the native exists: is a sphere at `pos` inside the rendered view.
    pub fn is_sphere_visible(&self, pos: Vec3, radius: f32) -> Option<bool> {
        if !self.has_native(native_id::IS_SPHERE_VISIBLE) {
            return None;
        }
        let p = pos.to_cells();
        Some(self.call_bool(native_id::IS_SPHERE_VISIBLE, &[p[0], p[1], radius.to_bits() as u64]))
    }

    /// Gives the headlights back after mode 1. Mode 0 alone leaves them off (measured in game): forced on
    /// first, at night only.
    pub fn restore_vehicle_lights(&self, veh: Entity) {
        if !(7..19).contains(&self.get_clock_hours()) {
            let _ = self.set_vehicle_lights(veh, 2);
        }
        let _ = self.set_vehicle_lights(veh, 0);
    }

    /// `mode`: `0` = game-controlled, `1` = forced off (original convention; no getter exists,
    /// so the "restore" value is always `0`).
    pub fn set_vehicle_lights(&self, veh: Entity, mode: i32) -> bool {
        if !veh.is_valid() || !self.has_native(native_id::SET_VEHICLE_LIGHTS) {
            return false;
        }
        self.call_void(native_id::SET_VEHICLE_LIGHTS, &[veh.a, veh.b, mode as u32 as u64]);
        true
    }

    /// `APPLY_FORCE_TO_ENTITY` (13 cells, corroborated): small entity-relative impulse at a local
    /// offset (force type 1, direction & force relative to the entity, original argument order).
    pub fn apply_relative_impulse(&self, e: Entity, force: Vec3, offset: Vec3) {
        if !e.is_valid() || !self.has_native(native_id::APPLY_FORCE_TO_ENTITY) {
            return;
        }
        let f = force.to_cells();
        let o = offset.to_cells();
        self.call_void(
            native_id::APPLY_FORCE_TO_ENTITY,
            &[e.a, e.b, 1, f[0], f[1], o[0], o[1], 0, 1, 0, 1, 0, 1],
        );
    }

    // ---- Verified native bottom-right UI prompt literal UTF-8 setter ----

    /// Writes a literal UTF-8 label directly into a registered `CScriptHudPrompt` (`+0xB50`).
    /// Returns `false` if the prologue-verified helper is unavailable (caller keeps GXT2 hash fallback).
    pub fn prompt_set_literal_text(&self, handle: i32, text: &str) -> bool {
        match &self.prompt_literal {
            Some(f) if handle != 0 => f.set_text(handle, text),
            _ => false,
        }
    }

    /// Adds (`true`) or removes (`false`) a ped pool pointer in the player's awareness manager
    /// (`player_intel + 0x10E0`). Verifies the pointer is still an occupied ped slot before calling.
    pub fn set_ped_awareness(&self, ped_ptr: usize, active: bool) -> bool {
        match &self.awareness {
            Some(f) if is_active_ped_ptr(self.base, ped_ptr) => f.set(ped_ptr, active),
            _ => false,
        }
    }
}

struct AwarenessFns {
    native_lock: usize,
    lock: unsafe extern "C" fn(usize),
    unlock: unsafe extern "C" fn(usize),
    add: unsafe extern "C" fn(u8, usize) -> bool,
    rem: unsafe extern "C" fn(u8, usize) -> bool,
}

impl AwarenessFns {
    fn resolve(base: usize) -> Option<Self> {
        let lock_addr = base.checked_add(RVA_OBJ_LOCK_FN)?;
        let unlock_addr = base.checked_add(RVA_OBJ_UNLOCK_FN)?;
        let add_addr = base.checked_add(RVA_AWARENESS_ADD_FN)?;
        let rem_addr = base.checked_add(RVA_AWARENESS_REM_FN)?;
        let native_lock = base.checked_add(RVA_OBJ_NATIVE_LOCK)?;

        if !is_callable_fn(lock_addr, &OBJ_LOCK_PROLOGUE)
            || !is_callable_fn(unlock_addr, &OBJ_UNLOCK_PROLOGUE)
            || !is_callable_fn(add_addr, &AWARENESS_ADD_PROLOGUE)
            || !is_callable_fn(rem_addr, &AWARENESS_REM_PROLOGUE)
            || !is_readable(native_lock, 32)
        {
            return None;
        }
        Some(Self {
            native_lock,
            lock: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(lock_addr) },
            unlock: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(unlock_addr) },
            add: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u8, usize) -> bool>(add_addr) },
            rem: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u8, usize) -> bool>(rem_addr) },
        })
    }

    fn set(&self, ped_ptr: usize, active: bool) -> bool {
        unsafe { (self.lock)(self.native_lock) };
        let ok = unsafe {
            if active { (self.add)(0, ped_ptr) } else { (self.rem)(0, ped_ptr) }
        };
        unsafe { (self.unlock)(self.native_lock) };
        ok
    }
}

/// Checks that `ped_ptr` still points to an occupied `ENTITY_TYPE_PED` slot inside `RVA_PED_POOL`.
fn is_active_ped_ptr(base: usize, ped_ptr: usize) -> bool {
    if ped_ptr < MIN_USER_ADDR {
        return false;
    }
    let Some(pool_ptr_addr) = base.checked_add(RVA_PED_POOL) else { return false };
    let Some(pool_addr) = read_mem::<usize>(pool_ptr_addr) else { return false };
    let Some(hdr) = read_mem::<PoolHeader>(pool_addr) else { return false };
    let storage = hdr.storage as usize;
    let slots = hdr.slots as usize;
    let stride = hdr.stride as usize;
    let cap = hdr.capacity as usize;
    if storage < MIN_USER_ADDR
        || slots < MIN_USER_ADDR
        || !(0x80..=0x4000).contains(&stride)
        || cap == 0
        || cap > 65_536
        || hdr.mask == 0
    {
        return false;
    }
    if ped_ptr < storage {
        return false;
    }
    let off = ped_ptr - storage;
    if !off.is_multiple_of(stride) {
        return false;
    }
    let idx = off / stride;
    if idx >= cap {
        return false;
    }
    let Some(slot) = read_mem::<u32>(slots + idx * 4) else { return false };
    if slot & hdr.mask != hdr.mask {
        return false;
    }
    read_mem::<u8>(ped_ptr + ENT_TYPE_OFF) == Some(ENTITY_TYPE_PED)
}

// ============================================================================
// Verified Native Prompt Literal UTF-8 Bridge (`+0x29E8D30` + `+0x56C66E0`)
// ============================================================================

struct PromptLiteralFns {
    native_lock: usize,
    lock: unsafe extern "C" fn(usize),
    unlock: unsafe extern "C" fn(usize),
    lookup: unsafe extern "C" fn(i32) -> usize,
    set_literal: unsafe extern "C" fn(usize, *const u8),
}

impl PromptLiteralFns {
    fn resolve(base: usize) -> Option<Self> {
        let lock_addr = base.checked_add(RVA_OBJ_LOCK_FN)?;
        let unlock_addr = base.checked_add(RVA_OBJ_UNLOCK_FN)?;
        let lookup_addr = base.checked_add(RVA_PROMPT_LOOKUP_FN)?;
        let set_addr = base.checked_add(RVA_PROMPT_SET_LITERAL_FN)?;
        let native_lock = base.checked_add(RVA_OBJ_NATIVE_LOCK)?;

        if !is_callable_fn(lock_addr, &OBJ_LOCK_PROLOGUE)
            || !is_callable_fn(unlock_addr, &OBJ_UNLOCK_PROLOGUE)
            || !is_callable_fn(lookup_addr, &PROMPT_LOOKUP_PROLOGUE)
            || !is_callable_fn(set_addr, &PROMPT_SET_LITERAL_PROLOGUE)
            || !is_readable(native_lock, 32)
        {
            return None;
        }
        Some(Self {
            native_lock,
            lock: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(lock_addr) },
            unlock: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(unlock_addr) },
            lookup: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(i32) -> usize>(lookup_addr) },
            set_literal: unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize, *const u8)>(set_addr) },
        })
    }

    fn set_text(&self, handle: i32, text: &str) -> bool {
        let clean = sanitize_hud_text(text, 96);
        if clean.is_empty() {
            return false;
        }
        let mut cstr = clean.into_bytes();
        cstr.push(0);
        unsafe { (self.lock)(self.native_lock) };
        let prompt = unsafe { (self.lookup)(handle) };
        let ok = prompt >= MIN_USER_ADDR && is_readable(prompt, 0xC00);
        if ok {
            unsafe { (self.set_literal)(prompt, cstr.as_ptr()) };
        }
        unsafe { (self.unlock)(self.native_lock) };
        ok
    }
}

// ============================================================================
// Verified read-only entity pool scanner (zero script handle allocation!)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct PoolHeader {
    storage: u64,
    stride: u32,
    capacity: u32,
    used: u32,
    _reserved: u32,
    _pages: u64,
    _free_head: u64,
    slots: u64,
    mask: u32,
    _pad: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PoolEntitySnapshot {
    pub pos: Vec3,
    pub forward: Vec3,
    /// Pool storage address: stable identity of the entity between two scans.
    pub addr: usize,
}

pub fn unpack_world_pos(raw: [u32; 4]) -> Vec3 {
    let lx = f32::from_bits(raw[0]);
    let ly = f32::from_bits(raw[1]);
    let z = f32::from_bits(raw[2]);
    let sx = (raw[3] & 0xFFFF) as i16 as f32;
    let sy = (raw[3] >> 16) as i16 as f32;
    Vec3::new(lx + sx * SECTOR_SIZE, ly + sy * SECTOR_SIZE, z)
}

thread_local! {
    static POOL_SLOTS_SCRATCH: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

fn scan_pool_near_inner(
    base: usize,
    pool_global_rva: usize,
    require_type: Option<u8>,
    origin: Vec3,
    radius: f32,
    keep: Option<&dyn Fn(u64) -> bool>,
    need_model: bool,
) -> Vec<(PoolEntitySnapshot, u64)> {
    let mut out = Vec::new();
    // Guard NaN/Inf/non-positive radii: comparing with NaN would treat every entity as "near".
    if !origin.is_finite_valid() || !radius.is_finite() || radius <= 0.0 {
        return out;
    }
    let Some(pool_ptr_addr) = base.checked_add(pool_global_rva) else {
        return out;
    };
    let Some(pool_addr) = read_mem::<usize>(pool_ptr_addr) else {
        return out;
    };
    let Some(hdr) = read_mem::<PoolHeader>(pool_addr) else {
        return out;
    };
    if hdr.used == 0
        || (hdr.storage as usize) < MIN_USER_ADDR
        || (hdr.slots as usize) < MIN_USER_ADDR
        || hdr.stride < 0x80
        || hdr.stride > 0x4000
        || hdr.capacity == 0
        || hdr.capacity > 65_536
        || hdr.mask == 0
    {
        return out;
    }
    let slots_addr = hdr.slots as usize;
    let storage_addr = hdr.storage as usize;
    let stride = hdr.stride as usize;
    let cap = hdr.capacity as usize;
    let read_model = need_model || keep.is_some();

    POOL_SLOTS_SCRATCH.with(|cell| {
        let mut slots = cell.borrow_mut();
        slots.resize(cap, 0);
        // SAFETY: `slots` holds `cap` flags of 4 bytes.
        if !unsafe { copy_mem(slots_addr, slots.as_mut_ptr().cast(), cap * 4) } {
            return;
        }

        let r2 = radius * radius;
        for i in (0..cap).filter(|&i| slots[i] & hdr.mask == hdr.mask) {
            let ent = storage_addr.saturating_add(i * stride);
            // Its first bytes, up to the position.
            let Some(head) = read_mem::<[u8; ENT_POS_OFF + 16]>(ent) else { continue };
            if require_type.is_some_and(|t| head[ENT_TYPE_OFF] != t) {
                continue;
            }
            let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
            let pos = unpack_world_pos([0, 4, 8, 12].map(|k| word(ENT_POS_OFF + k)));
            if !pos.is_finite_valid() || pos.dist_sq(origin) > r2 {
                continue;
            }
            let model_key = if read_model {
                let mi = word(ENT_MODEL_INFO_OFF) as usize | (word(ENT_MODEL_INFO_OFF + 4) as usize) << 32;
                mi.checked_add(MI_KEY64_OFF).and_then(read_mem::<u64>).unwrap_or(0)
            } else {
                0
            };
            // The predicate runs before the cap so a long list of non-matching entities (e.g. 16
            // civilian cars) can never hide a matching one further down the pool.
            if let Some(pred) = keep
                && !pred(model_key)
            {
                continue;
            }
            let forward = Vec3::new(
                f32::from_bits(word(ENT_FORWARD_OFF)),
                f32::from_bits(word(ENT_FORWARD_OFF + 4)),
                f32::from_bits(word(ENT_FORWARD_OFF + 8)),
            );
            out.push((PoolEntitySnapshot { pos, forward, addr: ent }, model_key));
        }
    });
    out
}

fn scan_pool_near(
    base: usize,
    pool_global_rva: usize,
    require_type: Option<u8>,
    origin: Vec3,
    radius: f32,
    max_results: usize,
    keep: Option<&dyn Fn(u64) -> bool>,
) -> Vec<PoolEntitySnapshot> {
    let out: Vec<PoolEntitySnapshot> =
        scan_pool_near_inner(base, pool_global_rva, require_type, origin, radius, keep, false)
            .into_iter()
            .map(|(snap, _)| snap)
            .collect();
    nearest_first(out, origin, max_results)
}

/// The `max` closest entities, closest first: the cap never hides a near one behind the pool order.
fn nearest_first(mut found: Vec<PoolEntitySnapshot>, origin: Vec3, max: usize) -> Vec<PoolEntitySnapshot> {
    found.sort_by(|a, b| a.pos.dist_sq(origin).total_cmp(&b.pos.dist_sq(origin)));
    found.truncate(max);
    found
}

/// Counts ambient peds within `radius` meters of `origin` (excluding player & active escort
/// via proximity exclusion radius `exclude_pos`). Read-only, zero handle allocation.
pub fn scan_nearby_peds(
    base: usize,
    origin: Vec3,
    radius: f32,
    max_results: usize,
) -> Vec<PoolEntitySnapshot> {
    scan_pool_near(base, RVA_PED_POOL, Some(ENTITY_TYPE_PED), origin, radius, max_results, None)
}

/// Same, only the models `keep` accepts: a crowd never hides them behind `max_results`.
pub fn scan_nearby_peds_matching(
    base: usize,
    origin: Vec3,
    radius: f32,
    max_results: usize,
    keep: &dyn Fn(u64) -> bool,
) -> Vec<PoolEntitySnapshot> {
    scan_pool_near(base, RVA_PED_POOL, Some(ENTITY_TYPE_PED), origin, radius, max_results, Some(keep))
}

/// Single-pass ped pool scan returning `(snapshot, model_key)` sorted nearest-first.
pub fn scan_nearby_peds_with_models(
    base: usize,
    origin: Vec3,
    radius: f32,
) -> Vec<(PoolEntitySnapshot, u64)> {
    let mut out = scan_pool_near_inner(base, RVA_PED_POOL, Some(ENTITY_TYPE_PED), origin, radius, None, true);
    out.sort_by(|a, b| a.0.pos.dist_sq(origin).total_cmp(&b.0.pos.dist_sq(origin)));
    out
}

/// Scans vehicles within `radius` meters of `origin` (for police patrol detection).
pub fn scan_nearby_vehicles(
    base: usize,
    origin: Vec3,
    radius: f32,
    max_results: usize,
) -> Vec<PoolEntitySnapshot> {
    scan_pool_near(base, RVA_VEHICLE_POOL, None, origin, radius, max_results, None)
}

/// Vehicles within `radius` whose model key matches `keep` (filter applied before the cap).
pub fn scan_nearby_vehicles_matching(
    base: usize,
    origin: Vec3,
    radius: f32,
    max_results: usize,
    keep: &dyn Fn(u64) -> bool,
) -> Vec<PoolEntitySnapshot> {
    scan_pool_near(base, RVA_VEHICLE_POOL, None, origin, radius, max_results, Some(keep))
}

/// Single-pass vehicle pool scan returning `(snapshot, model_key)` sorted nearest-first.
pub fn scan_nearby_vehicles_with_models(
    base: usize,
    origin: Vec3,
    radius: f32,
) -> Vec<(PoolEntitySnapshot, u64)> {
    let mut out = scan_pool_near_inner(base, RVA_VEHICLE_POOL, None, origin, radius, None, true);
    out.sort_by(|a, b| a.0.pos.dist_sq(origin).total_cmp(&b.0.pos.dist_sq(origin)));
    out
}

// ============================================================================
// Keyboard helper (foreground-gated, zero XInput / SDL hooks)
// ============================================================================

pub struct LocalInputTracker {
    prev_keys: [bool; 256],
    /// Edge already computed for this frame (a VK read twice in one frame keeps its edge).
    sampled: [bool; 256],
    edge: [bool; 256],
    /// Cached `game_has_focus()` for the current frame (reset in `begin_frame`).
    focused: Option<bool>,
}

impl Default for LocalInputTracker {
    fn default() -> Self {
        Self {
            prev_keys: [false; 256],
            sampled: [false; 256],
            edge: [false; 256],
            focused: None,
        }
    }
}

impl LocalInputTracker {
    pub fn game_has_focus() -> bool {
        static SELF_PID: OnceLock<u32> = OnceLock::new();
        let fg: HWND = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return false;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        pid == *SELF_PID.get_or_init(|| unsafe { GetCurrentProcessId() })
    }

    /// Starts a new frame: every VK is sampled at most once until the next call.
    pub fn begin_frame(&mut self) {
        self.sampled = [false; 256];
        self.focused = None;
    }

    pub fn key_just_pressed(&mut self, vk: u8) -> bool {
        if vk == 0 {
            return false;
        }
        let idx = vk as usize;
        if self.sampled[idx] {
            return self.edge[idx];
        }
        let focused = *self.focused.get_or_insert_with(Self::game_has_focus);
        let down = (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0;
        self.record(idx, down, focused)
    }

    /// The state is followed without focus too: a key still held when the game gets it back is no press.
    pub fn record(&mut self, idx: usize, down: bool, focused: bool) -> bool {
        let edge = focused && down && !self.prev_keys[idx];
        self.prev_keys[idx] = down;
        self.sampled[idx] = true;
        self.edge[idx] = edge;
        edge
    }

    /// Refreshes the stored state of `keys` without reporting presses (keeps `prev_keys`
    /// current while no NPC is engaged or while the game is paused).
    pub fn sync_keys(&mut self, keys: &[u8]) {
        for &vk in keys {
            let _ = self.key_just_pressed(vk);
        }
    }

}

// ============================================================================
// Script-thread election & per-frame tick hook (`PLAYER_PED_ID` +0x0450_4480)
// ============================================================================

const ELECT_FRAMES: i64 = 60;
const LOST_FRAMES: i64 = 90;

struct ThreadElection {
    chosen: i64,
    chosen_seen: i64,
    elect_start: i64,
    seen: Vec<(i64, i64, i64)>, // (thread_id, frame_hits, last_frame)
}

impl ThreadElection {
    const fn new() -> Self {
        Self {
            chosen: -1,
            chosen_seen: -1,
            elect_start: -1,
            seen: Vec::new(),
        }
    }

    fn should_tick(&mut self, frame: i64, thread_id: i64) -> bool {
        if self.chosen >= 0 {
            if thread_id == self.chosen {
                self.chosen_seen = frame;
                return true;
            }
            // A counter that went back (reloaded session) counts as lost, not as "seen in the future".
            if (0..LOST_FRAMES).contains(&(frame - self.chosen_seen)) {
                return false;
            }
            log_line(format_args!(
                "script thread {} stopped; re-electing",
                self.chosen
            ));
            self.chosen = -1;
            self.elect_start = -1;
        }
        if self.elect_start < 0 || frame < self.elect_start {
            self.elect_start = frame;
            self.seen.clear();
        }
        if let Some(entry) = self.seen.iter_mut().find(|e| e.0 == thread_id) {
            if entry.2 != frame {
                entry.1 += 1;
                entry.2 = frame;
            }
        } else {
            self.seen.push((thread_id, 1, frame));
        }
        if frame - self.elect_start < ELECT_FRAMES || self.seen.is_empty() {
            return false;
        }
        if let Some(&(best_id, hits, _)) = self
            .seen
            .iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        {
            self.chosen = best_id;
            self.chosen_seen = frame;
            log_line(format_args!(
                "elected script thread {best_id} ({hits} frames / {})",
                frame - self.elect_start
            ));
            return best_id == thread_id;
        }
        false
    }
}

/// Frames a cached cabin light stays lit without a fresh update from the elected script thread
/// (bridges skipped ticks without leaving a light stuck on if the mod stops ticking).
const CABIN_LIGHT_STALE_FRAMES: i64 = 15;

#[derive(Clone, Copy, Debug, PartialEq)]
struct CabinLightState {
    veh: Entity,
    roof_z: f32,
    last_set_frame: i64,
    last_drawn_frame: i64,
    draws: u64,
    catchups: u64,
    gaps: u64,
    max_gap: i64,
}

impl CabinLightState {
    const fn new() -> Self {
        Self {
            veh: Entity::NONE,
            roof_z: 0.0,
            last_set_frame: -1,
            last_drawn_frame: -1,
            draws: 0,
            catchups: 0,
            gaps: 0,
            max_gap: 0,
        }
    }

    fn record_draw(&mut self, frame: i64, catchup: bool) {
        if frame > 0 && self.last_drawn_frame > 0 && frame > self.last_drawn_frame {
            let delta = frame - self.last_drawn_frame;
            if delta > 1 {
                self.gaps += 1;
                self.max_gap = self.max_gap.max(delta);
            }
        }
        self.draws += 1;
        if catchup {
            self.catchups += 1;
        }
        if frame > 0 {
            self.last_drawn_frame = frame;
        }
    }

    /// Updates the active target for `frame` and returns `(veh, roof_z)` if it should be drawn now
    /// (at most once per frame).
    fn set_and_take_draw(&mut self, veh: Entity, roof_z: f32, frame: i64) -> Option<(Entity, f32)> {
        if frame > 0 && frame < self.last_drawn_frame {
            self.last_drawn_frame = -1;
        }
        self.veh = veh;
        self.roof_z = roof_z;
        self.last_set_frame = frame;
        if frame > 0 && frame == self.last_drawn_frame {
            return None;
        }
        self.record_draw(frame, false);
        Some((veh, roof_z))
    }

    /// Returns `(veh, roof_z)` when a non-elected script thread runs on a frame not drawn yet
    /// and the cached target is still fresh.
    fn take_catchup_draw(&mut self, frame: i64) -> Option<(Entity, f32)> {
        if !self.veh.is_valid() || frame <= 0 || frame == self.last_drawn_frame {
            return None;
        }
        let age = frame - self.last_set_frame;
        if !(0..=CABIN_LIGHT_STALE_FRAMES).contains(&age) {
            return None;
        }
        self.record_draw(frame, true);
        Some((self.veh, self.roof_z))
    }

    fn clear(&mut self) {
        *self = Self::new();
    }
}

static LAST_TICK_FRAME: AtomicI64 = AtomicI64::new(-1);
static ELECTED_TID: AtomicI64 = AtomicI64::new(-1);
static ELECTED_SEEN: AtomicI64 = AtomicI64::new(-1);
static ELECTION: Mutex<ThreadElection> = Mutex::new(ThreadElection::new());
static CABIN_LIGHT_ACTIVE: AtomicBool = AtomicBool::new(false);
static CABIN_LIGHT: Mutex<CabinLightState> = Mutex::new(CabinLightState::new());

unsafe extern "C" fn hook_player_ped_id(ctx: *mut NativeContext) {
    let orig_addr = ORIG_PLAYER_PED_ID.load(Ordering::Acquire);
    let orig: NativeHandler = unsafe { std::mem::transmute(orig_addr) };

    if !ctx.is_null() {
        let argc = unsafe { (*ctx).argc };
        if argc >= 0
            && TICKING
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            if let Some(rt) = RUNTIME.get() {
                let frame = NativeRuntime::call_i32_noargs(rt.fn_get_frame_count) as i64;
                if frame > 0 && frame != LAST_TICK_FRAME.load(Ordering::Relaxed) {
                    let tid = NativeRuntime::call_i32_noargs(rt.fn_get_thread_id) as i64;
                    let elected = ELECTED_TID.load(Ordering::Acquire);
                    let run = if tid <= 0 {
                        false
                    } else if elected >= 0 && tid == elected {
                        ELECTED_SEEN.store(frame, Ordering::Release);
                        true
                    } else if elected >= 0 && (0..LOST_FRAMES).contains(&(frame - ELECTED_SEEN.load(Ordering::Acquire))) {
                        false
                    } else if let Ok(mut e) = ELECTION.lock() {
                        if elected >= 0 && e.chosen == elected {
                            e.chosen_seen = e.chosen_seen.max(ELECTED_SEEN.load(Ordering::Acquire));
                        }
                        let ok = e.should_tick(frame, tid);
                        ELECTED_TID.store(e.chosen, Ordering::Release);
                        ELECTED_SEEN.store(e.chosen_seen, Ordering::Release);
                        ok
                    } else {
                        false
                    };
                    if run {
                        LAST_TICK_FRAME.store(frame, Ordering::Relaxed);
                        crate::on_script_frame(rt);
                    } else if CABIN_LIGHT_ACTIVE.load(Ordering::Acquire) {
                        rt.draw_cabin_light_catchup(frame);
                    }
                }
            }
            TICKING.store(false, Ordering::Release);
        }
    }

    unsafe { orig(ctx) };
}

/// Initializes the native table, HUD objective bridge, and per-frame script-thread hook.
pub fn install_runtime(base: usize) -> bool {
    let handlers = scan_native_handlers(base);
    let count = handlers.len();
    log_line(format_args!(
        "scanned .pdata/.text native table: {count} unique handlers resolved"
    ));

    let player_ped_target = handlers
        .get(&native_id::PLAYER_PED_ID)
        .copied()
        .unwrap_or(base + RVA_PLAYER_PED_ID_NATIVE);

    if player_ped_target != base + RVA_PLAYER_PED_ID_NATIVE {
        log_line(format_args!(
            "PLAYER_PED_ID resolved at +{:#x} (expected +{RVA_PLAYER_PED_ID_NATIVE:#x})",
            player_ped_target.saturating_sub(base)
        ));
    }

    if let Err(e) = unsafe {
        install_detour(
            player_ped_target,
            &PLAYER_PED_ID_PROLOGUE,
            &[],
            hook_player_ped_id as *const () as usize,
            &ORIG_PLAYER_PED_ID,
        )
    } {
        log_line(format_args!(
            "PLAYER_PED_ID tick hook skipped ({e}); mod staying idle safely"
        ));
        return false;
    }

    let prompt_literal = PromptLiteralFns::resolve(base);
    log_line(format_args!(
        "native UI prompt literal text bridge: {}",
        if prompt_literal.is_some() {
            "verified & active"
        } else {
            "prologue mismatch (using GXT2 hash fallback)"
        }
    ));

    let awareness = AwarenessFns::resolve(base);
    log_line(format_args!(
        "native player awareness bridge: {}",
        if awareness.is_some() {
            "verified & active"
        } else {
            "prologue mismatch (disabled)"
        }
    ));

    let fn_get_frame_count = handlers.get(&native_id::GET_FRAME_COUNT).copied().unwrap_or(0);
    let fn_get_thread_id = handlers.get(&native_id::GET_ID_OF_THIS_THREAD).copied().unwrap_or(0);
    let rt = NativeRuntime {
        base,
        handlers,
        orig_player_ped_id: ORIG_PLAYER_PED_ID.load(Ordering::Acquire),
        fn_get_frame_count,
        fn_get_thread_id,
        prompt_literal,
        awareness,
    };
    let _ = RUNTIME.set(rt);
    log_line(format_args!(
        "script tick hook armed on PLAYER_PED_ID (+{:#x})",
        player_ped_target.saturating_sub(base)
    ));
    true
}

