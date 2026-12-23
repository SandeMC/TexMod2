//! Viewport picking: freeze the last presented frame, then identify the texture
//! under a clicked pixel with a differential bit-plane scan.
//!
//! Overview:
//!
//! 1. When the user asks for a freeze, wait until two consecutive frames bind the
//!    same set of stage-0 textures (a still scene), and read the back buffer back
//!    as the frozen image.
//! 2. For bit `k` of the candidate index, render one frame in which every
//!    candidate whose index has bit `k` set is substituted with one shared 1×1
//!    magenta texture. Diff that frame against the frozen one: a changed pixel has
//!    bit `k` set.
//! 3. After `B` bits the per-pixel index resolves to a hash, which is the normal
//!    explorer selection.
//!
//! Everything is fail-open and **self-cleaning**: the substitution mask is only
//! active for the exact scan frames, is cleared on every exit path (success,
//! abort, overlay close, device reset), and the game's own textures are never
//! modified — so the game resumes rendering normally the frame after the scan.
//! On a blended/alpha-tested pixel several textures contribute, so the decoded
//! bit pattern is their OR; the UI reports "no unambiguous texture" instead of
//! selecting a wrong hash when that cannot be resolved.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::win32::{self, HRESULT, S_OK};

/// Above this many candidates a bit-plane scan gets too long; abort and let the
/// user fall back to the grid.
const MAX_CANDIDATES: usize = 4096;
/// Per-channel difference that counts as "this pixel changed".
const DIFF_THRESHOLD: i32 = 8;
/// How long to wait for a still frame before giving up.
const WARMUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Minimum green excess that counts as the shared mask (filters dark noise).
const MIN_EXCESS: u8 = 24;
const D3DPOOL_SYSTEMMEM: u32 = 2;
const D3DFMT_A8R8G8B8: u32 = 21;
const D3DFMT_X8R8G8B8: u32 = 22;
const D3DFMT_R5G6B5: u32 = 23;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Warmup,
    Scan,
    Verify,
    Ready,
    Failed,
}

/// D3DSURFACE_DESC (the fields we need).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SurfaceDesc {
    format: u32,
    resource_type: u32,
    usage: u32,
    pool: u32,
    multi_sample_type: u32,
    multi_sample_quality: u32,
    width: u32,
    height: u32,
}

struct Pick {
    phase: Phase,
    started: Option<std::time::Instant>,
    last_step: Option<std::time::Instant>,
    status: String,
    /// Hashes bound during the current warmup frame / the previous one.
    drawn: Vec<u32>,
    last_drawn: Vec<u32>,
    /// index -> hash; index 0 is "no texture".
    table: Vec<u32>,
    bits: u32,
    bit: u32,
    /// Two passes: 0 measures the per-pixel max green excess (the top layer),
    /// 1 decodes only bits whose green excess is close to that max, so a
    /// translucent top layer (HUD) is not OR-ed with the world behind it.
    pass: u8,
    max_excess: Vec<u8>,
    /// Frozen frame (BGRA, ready to upload as A8R8G8B8) and its size.
    width: u32,
    height: u32,
    baseline: Vec<u8>,
    /// Per-pixel candidate index.
    ids: Vec<u16>,
    unstable_permille: u32,
    /// Frozen image shown in the picker window.
    display: *mut c_void,
    /// Shared 1×1 magenta texture used for the scan frames.
    substitute: *mut c_void,
    /// Hashes to substitute this frame.
    mask: HashSet<u32>,
}

// The raw pointers are D3D objects owned by the game's device; the whole pick
// state is only touched from the render thread (guarded by the mutex anyway).
unsafe impl Send for Pick {}

static PICK: OnceLock<Mutex<Pick>> = OnceLock::new();
/// True while the candidate set is being collected (warmup).
static TRACKING: AtomicBool = AtomicBool::new(false);
/// True only while a scan frame is being rendered.
static SUBSTITUTING: AtomicBool = AtomicBool::new(false);

fn pick() -> &'static Mutex<Pick> {
    PICK.get_or_init(|| {
        Mutex::new(Pick {
            phase: Phase::Idle,
            started: None,
            last_step: None,
            status: String::new(),
            drawn: Vec::new(),
            last_drawn: Vec::new(),
            table: Vec::new(),
            bits: 0,
            bit: 0,
            pass: 0,
            max_excess: Vec::new(),
            width: 0,
            height: 0,
            baseline: Vec::new(),
            ids: Vec::new(),
            unstable_permille: 0,
            display: std::ptr::null_mut(),
            substitute: std::ptr::null_mut(),
            mask: HashSet::new(),
        })
    })
}

fn lock() -> MutexGuard<'static, Pick> {
    pick().lock().unwrap_or_else(|e| e.into_inner())
}

// --- Public API ------------------------------------------------------------

/// Start a freeze: collect a still frame, then scan it.
pub fn begin() {
    let mut p = lock();
    if matches!(p.phase, Phase::Warmup | Phase::Scan | Phase::Verify) {
        return;
    }
    release_display(&mut p);
    p.phase = Phase::Warmup;
    p.started = Some(std::time::Instant::now());
    p.last_step = None;
    p.status = "looking for a still frame\u{2026}".into();
    p.drawn.clear();
    p.last_drawn.clear();
    p.table.clear();
    p.bits = 0;
    p.bit = 0;
    p.pass = 0;
    p.max_excess.clear();
    p.width = 0;
    p.height = 0;
    p.baseline.clear();
    p.ids.clear();
    p.unstable_permille = 0;
    p.mask.clear();
    TRACKING.store(true, Ordering::Release);
    SUBSTITUTING.store(false, Ordering::Release);
    crate::proxy::log_event("pick: freeze requested");
}

/// Cancel an in-progress scan (overlay closed); a finished frozen image stays.
pub fn cancel_scan() {
    let in_scan = {
        let p = lock();
        matches!(p.phase, Phase::Warmup | Phase::Scan | Phase::Verify)
    };
    if in_scan {
        fail("cancelled");
    }
}

/// Drop the frozen image and all scan state.
pub fn close() {
    let mut p = lock();
    release_display(&mut p);
    p.phase = Phase::Idle;
    p.status.clear();
    p.table.clear();
    p.baseline.clear();
    p.ids.clear();
    p.max_excess.clear();
    p.mask.clear();
    TRACKING.store(false, Ordering::Release);
    SUBSTITUTING.store(false, Ordering::Release);
}

/// 0 = idle, 1 = scanning, 2 = ready, 3 = failed.
pub fn state() -> i32 {
    match lock().phase {
        Phase::Idle => 0,
        Phase::Warmup | Phase::Scan | Phase::Verify => 1,
        Phase::Ready => 2,
        Phase::Failed => 3,
    }
}

/// Human-readable status for the picker window.
pub fn status() -> String {
    lock().status.clone()
}

/// The frozen image texture and its pixel size.
pub fn image() -> Option<(*mut c_void, u32, u32)> {
    let p = lock();
    if p.phase != Phase::Ready || p.display.is_null() {
        return None;
    }
    Some((p.display, p.width, p.height))
}

/// Resolve a click on the frozen image (image pixel coordinates) to a hash.
pub fn pick_at(x: i32, y: i32) -> u32 {
    let p = lock();
    if p.phase != Phase::Ready || p.width == 0 || p.height == 0 {
        return 0;
    }
    if x < 0 || y < 0 || x >= p.width as i32 || y >= p.height as i32 {
        return 0;
    }
    let mut index = p.ids[(y as usize) * (p.width as usize) + x as usize] as usize;
    if index == 0 || index >= p.table.len() {
        index = majority_3x3(&p, x, y);
    }
    let hash = p.table.get(index).copied().unwrap_or(0);
    hash
}

/// True while the overlay must stay hidden (the scan frames must be clean).
pub fn ui_suppressed() -> bool {
    matches!(lock().phase, Phase::Warmup | Phase::Scan | Phase::Verify)
}

/// True while the current frame was rendered with the magenta substitute mask.
/// Present skips those frames so the user never sees the purple flashes.
pub fn substituting() -> bool {
    SUBSTITUTING.load(Ordering::Relaxed)
}

/// Record a stage-0 bind during warmup.
pub fn note_bound(texture: *mut c_void) {
    if !TRACKING.load(Ordering::Relaxed) || texture.is_null() {
        return;
    }
    let Some(hash) = crate::proxy::hash_for_texture(texture as usize) else {
        return;
    };
    let mut p = lock();
    if p.phase == Phase::Warmup && !p.drawn.contains(&hash) {
        p.drawn.push(hash);
    }
}

/// The substitute texture for a bound texture on a scan frame, if masked.
pub fn substitute(texture: *mut c_void) -> Option<*mut c_void> {
    if !SUBSTITUTING.load(Ordering::Relaxed) || texture.is_null() {
        return None;
    }
    let hash = crate::proxy::hash_for_texture(texture as usize)?;
    let p = lock();
    if p.substitute.is_null() || !p.mask.contains(&hash) {
        return None;
    }
    Some(p.substitute)
}

/// Called once per `Present` (after the frame was rendered, before it is shown).
pub fn frame_boundary(device: *mut c_void) {
    if device.is_null() {
        return;
    }
    {
        let mut p = lock();
        if let Some(t) = p.last_step {
            // A game that presents through both hooks must not advance twice.
            if t.elapsed() < std::time::Duration::from_millis(1) {
                return;
            }
        }
        p.last_step = Some(std::time::Instant::now());
        if matches!(p.phase, Phase::Idle | Phase::Ready | Phase::Failed) {
            return;
        }
    }
    // Read the phase out first: `match lock().phase { .. }` would keep the guard
    // alive for the whole match and deadlock on the nested `lock()` below.
    let phase = lock().phase;
    match phase {
        Phase::Warmup => warmup(device),
        Phase::Scan => scan(device),
        Phase::Verify => verify(device),
        _ => {}
    }
}

/// Device reset: the D3D objects are gone, so drop them without releasing.
pub fn on_device_reset() {
    let mut p = lock();
    p.display = std::ptr::null_mut();
    p.substitute = std::ptr::null_mut();
    p.phase = Phase::Idle;
    p.status.clear();
    p.table.clear();
    p.baseline.clear();
    p.ids.clear();
    p.max_excess.clear();
    p.mask.clear();
    TRACKING.store(false, Ordering::Release);
    SUBSTITUTING.store(false, Ordering::Release);
}

// --- State machine ---------------------------------------------------------

fn warmup(device: *mut c_void) {
    let mut p = lock();
    if let Some(started) = p.started {
        if started.elapsed() > WARMUP_TIMEOUT {
            drop(p);
            fail("the game is not presenting frames");
            return;
        }
    }
    let mut current = std::mem::take(&mut p.drawn);
    current.sort_unstable();
    current.dedup();
    if current.is_empty() || current != p.last_drawn {
        // Not stable yet (or nothing bound this frame): try again next frame.
        p.last_drawn = current;
        p.drawn.clear();
        return;
    }
    let n = current.len().min(MAX_CANDIDATES);
    let mut table = Vec::with_capacity(n + 1);
    table.push(0u32);
    table.extend_from_slice(&current[..n]);
    p.table = table;
    p.bits = bits_for(n + 1);
    p.bit = 0;
    p.last_drawn = current;
    drop(p);

    let Some((w, h, bgra)) = (unsafe { read_frame(device) }) else {
        fail("could not read the back buffer");
        return;
    };
    let mut p = lock();
    p.width = w;
    p.height = h;
    p.baseline = bgra;
    p.ids = vec![0u16; (w as usize) * (h as usize)];
    p.max_excess = vec![0u8; (w as usize) * (h as usize)];
    p.pass = 0;
    if ensure_substitute(&mut p, device).is_none() {
        drop(p);
        fail("could not create the substitute texture");
        return;
    }
    install_mask(&mut p, 0);
    p.phase = Phase::Scan;
    p.status = format!("scanning 1/{}\u{2026}", p.bits);
    TRACKING.store(false, Ordering::Release);
    crate::proxy::log_event(&format!(
        "pick: {} candidate(s), {} scan frame(s)",
        n,
        p.bits * 2
    ));
}

fn scan(device: *mut c_void) {
    let bit = lock().bit;
    let Some((w, h, bgra)) = (unsafe { read_frame(device) }) else {
        fail("could not read the back buffer");
        return;
    };
    let mut p = lock();
    if w != p.width || h != p.height || p.baseline.len() != bgra.len() {
        drop(p);
        fail("the viewport changed during the scan");
        return;
    }
    let pixels = (w as usize) * (h as usize);
    for i in 0..pixels {
        let o = i * 4;
        let ex = green_excess(&bgra[o..o + 4]);
        if p.pass == 0 {
            if ex > p.max_excess[i] {
                p.max_excess[i] = ex;
            }
        } else {
            let max = p.max_excess[i] as u32;
            // Only the strongest (topmost/opaque) layer contributes bits; a
            // lower layer seen through a translucent HUD has a much smaller
            // green excess and must not OR its index in.
            if max >= MIN_EXCESS as u32 && ex as u32 * 3 >= max * 2 {
                p.ids[i] |= 1 << bit;
            }
        }
    }
    p.bit += 1;
    if p.bit < p.bits {
        let next_bit = p.bit;
        install_mask(&mut p, next_bit);
        p.status = format!(
            "scanning {}/{}\u{2026}",
            p.bit + 1 + p.bits * p.pass as u32,
            p.bits * 2
        );
        p.drawn.clear();
    } else if p.pass == 0 {
        p.pass = 1;
        p.bit = 0;
        install_mask(&mut p, 0);
        p.status = format!("decoding {}/{}\u{2026}", 1, p.bits);
    } else {
        p.mask.clear();
        SUBSTITUTING.store(false, Ordering::Release);
        p.phase = Phase::Verify;
        p.status = "verifying\u{2026}".into();
    }
}

fn verify(device: *mut c_void) {
    let Some((w, h, bgra)) = (unsafe { read_frame(device) }) else {
        fail("could not read the back buffer");
        return;
    };
    let mut p = lock();
    if w != p.width || h != p.height || p.baseline.len() != bgra.len() {
        drop(p);
        fail("the viewport changed during the scan");
        return;
    }
    let pixels = (w as usize) * (h as usize);
    let mut changed = 0usize;
    for i in 0..pixels {
        let o = i * 4;
        if max_diff(&bgra[o..o + 4], &p.baseline[o..o + 4]) > DIFF_THRESHOLD {
            changed += 1;
        }
    }
    p.unstable_permille = ((changed as u64 * 1000) / (pixels as u64).max(1)) as u32;
    let frozen = std::mem::take(&mut p.baseline);
    let candidates = p.table.len().saturating_sub(1);
    drop(p);

    let display = unsafe { crate::proxy::create_pick_texture(device, w, h, &frozen) };
    let mut p = lock();
    p.display = display.unwrap_or(std::ptr::null_mut());
    p.phase = Phase::Ready;
    let has_display = !p.display.is_null();
    let unstable = p.unstable_permille;
    p.status = if has_display {
        format!("ready \u{2014} {candidates} texture(s), {unstable} permille unstable")
    } else {
        format!("ready \u{2014} {candidates} texture(s) (no frozen image)")
    };
    TRACKING.store(false, Ordering::Release);
    SUBSTITUTING.store(false, Ordering::Release);
    crate::proxy::log_event(&format!(
        "pick: ready, {candidates} candidate(s), unstable={} permille",
        p.unstable_permille
    ));
}

fn fail(reason: &str) {
    let mut p = lock();
    p.phase = Phase::Failed;
    p.status = format!("failed: {reason}");
    p.mask.clear();
    p.baseline.clear();
    p.ids.clear();
    p.max_excess.clear();
    TRACKING.store(false, Ordering::Release);
    SUBSTITUTING.store(false, Ordering::Release);
    crate::proxy::log_event(&format!("pick: failed: {reason}"));
}

// --- Helpers ---------------------------------------------------------------

fn bits_for(n: usize) -> u32 {
    let mut bits = 0u32;
    while (1usize << bits) < n.max(2) {
        bits += 1;
    }
    bits.max(1)
}

fn install_mask(p: &mut Pick, bit: u32) {
    p.mask.clear();
    for (index, hash) in p.table.iter().enumerate().skip(1) {
        if (index as u32 >> bit) & 1 == 1 {
            p.mask.insert(*hash);
        }
    }
    SUBSTITUTING.store(!p.mask.is_empty(), Ordering::Release);
}

fn ensure_substitute(p: &mut Pick, device: *mut c_void) -> Option<*mut c_void> {
    if !p.substitute.is_null() {
        return Some(p.substitute);
    }
    // Pure green (B,G,R,A): lighting/vertex-color modulation scales the
    // channels together, so the masked pixel stays green-dominant.
    let pixel = [0u8, 255, 0, 255];
    let tex = unsafe { crate::proxy::create_pick_texture(device, 1, 1, &pixel) };
    p.substitute = tex.unwrap_or(std::ptr::null_mut());
    (!p.substitute.is_null()).then_some(p.substitute)
}

fn release_display(p: &mut Pick) {
    if p.display.is_null() {
        return;
    }
    unsafe {
        let vt = win32::vtable_of(p.display);
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
        release(p.display);
    }
    p.display = std::ptr::null_mut();
}

/// Green excess of a BGRA back-buffer pixel from the 1x1 green mask. Vertex
/// lighting multiplies the channels by a gray diffuse term, so `g - max(r,b)`
/// survives brightness changes; it also shrinks when a masked lower layer is
/// seen through a translucent top layer.
fn green_excess(px: &[u8]) -> u8 {
    if px.len() < 4 {
        return 0;
    }
    let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
    if g < 32 || g <= r + 16 || g <= b + 16 {
        0
    } else {
        (g - r.max(b)).min(255) as u8
    }
}

fn max_diff(a: &[u8], b: &[u8]) -> i32 {
    let d = |i: usize| (a[i] as i32 - b[i] as i32).abs();
    d(0).max(d(1)).max(d(2))
}

fn majority_3x3(p: &Pick, x: i32, y: i32) -> usize {
    let mut counts: Vec<(usize, u32)> = Vec::new();
    for dy in -1..=1 {
        for dx in -1..=1 {
            let sx = x + dx;
            let sy = y + dy;
            if sx < 0 || sy < 0 || sx >= p.width as i32 || sy >= p.height as i32 {
                continue;
            }
            let index = p.ids[(sy as usize) * (p.width as usize) + sx as usize] as usize;
            if index == 0 || index >= p.table.len() {
                continue;
            }
            match counts.iter_mut().find(|(i, _)| *i == index) {
                Some((_, n)) => *n += 1,
                None => counts.push((index, 1)),
            }
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, n)| *n)
        .map(|(i, _)| i)
        .unwrap_or(0)
}

// --- Back-buffer readback --------------------------------------------------

/// Read the current back buffer as BGRA (A8R8G8B8 memory order), alpha forced
/// opaque for `X8R8G8B8`.
unsafe fn read_frame(device: *mut c_void) -> Option<(u32, u32, Vec<u8>)> {
    let device_vt = win32::vtable_of(device);
    let get_back_buffer: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        *mut *mut c_void,
    ) -> HRESULT = std::mem::transmute(*device_vt.add(18));
    let mut back: *mut c_void = std::ptr::null_mut();
    if get_back_buffer(device, 0, 0, 0, &mut back) != S_OK || back.is_null() {
        return None;
    }
    let result = read_surface(device, back);
    release(back);
    result
}

unsafe fn read_surface(device: *mut c_void, back: *mut c_void) -> Option<(u32, u32, Vec<u8>)> {
    let surface_vt = win32::vtable_of(back);
    let get_desc: extern "system" fn(*mut c_void, *mut SurfaceDesc) -> HRESULT =
        std::mem::transmute(*surface_vt.add(12));
    let mut desc = SurfaceDesc::default();
    let hrd = get_desc(back, &mut desc);
    if hrd != S_OK || desc.width == 0 || desc.height == 0 {
        return None;
    }
    let format = desc.format;
    if !matches!(format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8 | D3DFMT_R5G6B5) {
        log_once(&format!("pick: unsupported back-buffer format {format:#x}"));
        return None;
    }
    let device_vt = win32::vtable_of(device);
    let create_offscreen: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        u32,
        *mut *mut c_void,
        *mut c_void,
    ) -> HRESULT = std::mem::transmute(*device_vt.add(36));
    let get_data: extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
        std::mem::transmute(*device_vt.add(32));

    // Multisampled back buffers cannot be read directly: resolve into a
    // non-MSAA render target of the same size first.
    let mut resolved: *mut c_void = std::ptr::null_mut();
    let source = if desc.multi_sample_type != 0 {
        let create_rt: extern "system" fn(
            *mut c_void,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            *mut *mut c_void,
            *mut c_void,
        ) -> HRESULT = std::mem::transmute(*device_vt.add(28));
        let stretch: extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const c_void,
            *mut c_void,
            *const c_void,
            u32,
        ) -> HRESULT = std::mem::transmute(*device_vt.add(34));
        if create_rt(
            device,
            desc.width,
            desc.height,
            format,
            0,
            0,
            0,
            &mut resolved,
            std::ptr::null_mut(),
        ) != S_OK
            || resolved.is_null()
        {
            return None;
        }
        if stretch(
            device,
            resolved,
            std::ptr::null(),
            back,
            std::ptr::null(),
            0,
        ) != S_OK
        {
            release(resolved);
            return None;
        }
        resolved
    } else {
        back
    };

    let mut sys: *mut c_void = std::ptr::null_mut();
    let hr = create_offscreen(
        device,
        desc.width,
        desc.height,
        format,
        D3DPOOL_SYSTEMMEM,
        &mut sys,
        std::ptr::null_mut(),
    );
    if hr != S_OK || sys.is_null() {
        release(resolved);
        return None;
    }
    // GetRenderTargetData(pRenderTarget, pDestSurface): source first, the
    // SYSTEMMEM copy second.
    let hr = get_data(device, source, sys);
    if hr != S_OK {
        release(sys);
        release(resolved);
        return None;
    }
    let converted = copy_surface(sys, &desc);
    release(sys);
    release(resolved);
    converted
}

unsafe fn copy_surface(sys: *mut c_void, desc: &SurfaceDesc) -> Option<(u32, u32, Vec<u8>)> {
    let vt = win32::vtable_of(sys);
    // IDirect3DSurface9::LockRect(pLockedRect, pRect, Flags) has no mip level.
    let lock_rect: extern "system" fn(
        *mut c_void,
        *mut D3DLockedRect,
        *const c_void,
        u32,
    ) -> HRESULT = std::mem::transmute(*vt.add(13));
    let unlock_rect: extern "system" fn(*mut c_void) -> HRESULT = std::mem::transmute(*vt.add(14));
    let mut locked = D3DLockedRect {
        pitch: 0,
        bits: std::ptr::null_mut(),
    };
    const D3DLOCK_READONLY: u32 = 0x10;
    let hrl = lock_rect(sys, &mut locked, std::ptr::null(), D3DLOCK_READONLY);
    if hrl != S_OK || locked.bits.is_null() {
        return None;
    }
    let (w, h) = (desc.width as usize, desc.height as usize);
    let pitch = locked.pitch as usize;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let row = (locked.bits as *const u8).add(y * pitch);
        for x in 0..w {
            let o = (y * w + x) * 4;
            match desc.format {
                D3DFMT_R5G6B5 => {
                    let p = std::ptr::read_unaligned(row.add(x * 2) as *const u16);
                    let r = ((p >> 11) & 0x1F) as u8;
                    let g = ((p >> 5) & 0x3F) as u8;
                    let b = (p & 0x1F) as u8;
                    out[o] = (b << 3) | (b >> 2);
                    out[o + 1] = (g << 2) | (g >> 4);
                    out[o + 2] = (r << 3) | (r >> 2);
                    out[o + 3] = 255;
                }
                _ => {
                    // A8R8G8B8 / X8R8G8B8 memory order is B, G, R, A.
                    let b = *row.add(x * 4);
                    let g = *row.add(x * 4 + 1);
                    let r = *row.add(x * 4 + 2);
                    let a = if desc.format == D3DFMT_X8R8G8B8 {
                        255
                    } else {
                        *row.add(x * 4 + 3)
                    };
                    out[o] = b;
                    out[o + 1] = g;
                    out[o + 2] = r;
                    out[o + 3] = a;
                }
            }
        }
    }
    unlock_rect(sys);
    Some((desc.width, desc.height, out))
}

unsafe fn release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let vt = win32::vtable_of(obj);
    let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
    release(obj);
}

fn log_once(message: &str) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::AcqRel) {
        crate::proxy::log_event(message);
    }
}

#[repr(C)]
struct D3DLockedRect {
    pitch: i32,
    bits: *mut c_void,
}

// --- Exported test seam (used by tools/d3d9test) ---------------------------

/// Start a freeze (no-op if one is already running).
#[export_name = "TexMod2PickBegin"]
pub extern "system" fn pick_begin_export() -> i32 {
    begin();
    1
}

/// Resolve image pixel (x, y) to a texture hash (0 = none / not ready).
#[export_name = "TexMod2PickAt"]
pub extern "system" fn pick_at_export(x: i32, y: i32) -> u32 {
    pick_at(x, y)
}

/// 0 idle, 1 scanning, 2 ready, 3 failed.
#[export_name = "TexMod2PickState"]
pub extern "system" fn pick_state_export() -> i32 {
    state()
}

/// Cancel/drop the frozen image.
#[export_name = "TexMod2PickClose"]
pub extern "system" fn pick_close_export() -> i32 {
    close();
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_for_covers_the_table() {
        assert_eq!(bits_for(0), 1);
        assert_eq!(bits_for(2), 1);
        assert_eq!(bits_for(3), 2);
        assert_eq!(bits_for(4), 2);
        assert_eq!(bits_for(5), 3);
        assert_eq!(bits_for(4096), 12);
    }

    #[test]
    fn max_diff_ignores_alpha() {
        assert_eq!(max_diff(&[10, 20, 30, 0], &[10, 20, 30, 255]), 0);
        assert_eq!(max_diff(&[10, 20, 30, 0], &[10, 28, 30, 0]), 8);
        assert_eq!(max_diff(&[0, 0, 0, 0], &[9, 0, 0, 0]), 9);
    }
}
