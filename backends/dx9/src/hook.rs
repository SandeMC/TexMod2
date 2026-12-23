//! Reusable x86 inline-detour helper.
//!
//! Original TexMod/uMod reached the game through **inline detours**: overwrite the
//! first whole instructions of a real system function with a 5-byte relative
//! `jmp` to our wrapper, and put the stolen instructions (plus a `jmp` back) in a
//! trampoline so the wrapper can still call the original. We use the same
//! technique for two delivery-agnostic entry points:
//!
//! * `dinput8.dll!DirectInput8Create` (mouse interception), and
//! * the `d3d9.dll!Direct3DCreate9(_Ex)` the game actually imports (when we are
//!   *injected* or loaded as an `.asi`, rather than being the game's
//!   `d3d9.dll`).
//!
//! Real exported functions rarely begin with the tidy `mov edi,edi` prologue:
//! they can start with a forwarder (`jmp rel32`, `jmp [IAT]`), a CET `endbr32`, a
//! `0F`-prefixed SSE/nop instruction, an `FF /r` push, or a segment-prefixed
//! stack-cookie read. The decoder therefore covers the common one- and two-byte
//! opcodes and only gives up on *control flow* it cannot relocate verbatim.
//!
//! Everything is **fail-open**: if the target's prologue is not made of whole
//! instructions we can safely relocate, we do nothing and the caller falls back
//! (the game simply runs unhooked).

use std::ffi::c_void;

use crate::win32;

/// A decoded instruction: its length, whether it transfers control, and whether
/// it addresses memory relative to RIP (x64 only, cannot be copied verbatim).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Insn {
    len: usize,
    control_flow: bool,
    rip_relative: bool,
}

/// A decoded ModRM operand: its length and whether it uses RIP-relative
/// addressing (x64 `mod=00, r/m=101`).
#[derive(Clone, Copy, Debug)]
struct ModRm {
    len: usize,
    rip_relative: bool,
}

/// Length in bytes of one x86 instruction at `p`, or `None` for anything we
/// cannot decode/relocate. Only *whole, position independent* instructions are
/// accepted, so a stolen block can be copied verbatim to a trampoline.
///
/// # Safety
/// `p` must point at readable process memory.
#[allow(dead_code)] // Public decoder entry point, exercised by the unit tests.
pub unsafe fn insn_len(p: *const u8) -> Option<usize> {
    decode(p).map(|i| i.len)
}

unsafe fn decode(p: *const u8) -> Option<Insn> {
    let mut i = 0usize;
    let mut opsize = false;
    let mut rex_w = false;
    // Prefixes: segment, operand-size, lock/rep, and (on x64) REX. Address-size
    // (0x67) switches to 16-bit (x86) / 32-bit (x64) ModRM decoding, which no
    // compiler emits in a function prologue; refusing it keeps the length exact.
    loop {
        let b = *p.add(i);
        // On x64 0x40..=0x4F is a REX prefix, not inc/dec. REX.W changes the
        // width of `mov r64, imm64` and the moffs forms.
        if cfg!(target_pointer_width = "64") && (0x40..=0x4F).contains(&b) {
            rex_w = b & 0x08 != 0;
            i += 1;
            if i > 15 {
                return None;
            }
            continue;
        }
        match b {
            0x66 => opsize = true,
            0x67 => return None,
            0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 | 0xF0 | 0xF2 | 0xF3 => {}
            _ => break,
        }
        i += 1;
        if i > 15 {
            return None;
        }
    }
    let op = *p.add(i);
    i += 1;
    // A 0x66 prefix makes immediate operands 16-bit on both architectures.
    let imm = if opsize { 2 } else { 4 };
    // In 64-bit mode `mov al/eax, moffs` uses a 64-bit absolute offset (0x67,
    // which would make it 32-bit, is refused above).
    let moffs = if cfg!(target_pointer_width = "64") {
        8
    } else {
        4
    };

    let plain = |len: usize| {
        Some(Insn {
            len,
            control_flow: false,
            rip_relative: false,
        })
    };
    let flow = || {
        Some(Insn {
            len: 0,
            control_flow: true,
            rip_relative: false,
        })
    };

    // Instructions with a ModRM byte (+ optional immediate).
    macro_rules! modrm {
        () => {{
            let m = modrm_len(p, i)?;
            i += m.len;
            Some(Insn {
                len: i,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }};
        ($extra:expr) => {{
            let m = modrm_len(p, i)?;
            i += m.len + $extra;
            Some(Insn {
                len: i,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }};
    }

    match op {
        // add/or/adc/sbb/and/sub/xor/cmp r/m, r and r, r/m
        0x00..=0x03
        | 0x08..=0x0B
        | 0x10..=0x13
        | 0x18..=0x1B
        | 0x20..=0x23
        | 0x28..=0x2B
        | 0x30..=0x33
        | 0x38..=0x3B => modrm!(),
        // AL, imm8
        0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => plain(i + 1),
        // eAX, imm32
        0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => plain(i + imm),
        // push/pop segment, daa/das/aaa/aas, prefix bytes seen as opcodes.
        0x06 | 0x07 | 0x0E | 0x16 | 0x17 | 0x1E | 0x1F | 0x27 | 0x2F | 0x37 | 0x3F => plain(i),
        // Two-byte opcode escape.
        0x0F => decode_two_byte(p, i, opsize),
        // inc/dec r32, push/pop r32.
        0x40..=0x5F => plain(i),
        // pushad/popad.
        0x60 | 0x61 => plain(i),
        // bound / arpl.
        0x62 | 0x63 => modrm!(),
        // push imm32.
        0x68 => plain(i + imm),
        // imul r, r/m, imm.
        0x69 => modrm!(imm),
        0x6A => plain(i + 1),
        0x6B => modrm!(1),
        // ins/outs.
        0x6C..=0x6F => plain(i),
        // Short conditional jumps cannot be relocated verbatim.
        0x70..=0x7F => flow(),
        0x80 | 0x82 | 0x83 => modrm!(1),
        0x81 => modrm!(imm),
        0x84..=0x8F => modrm!(),
        // xchg/nop/cbw/cwd/pushfd/popfd/sahf/lahf (0x9A is a far call).
        0x90..=0x99 | 0x9B..=0x9F => plain(i),
        0x9A => flow(),
        // mov al/eax, moffs and moffs, al/eax.
        0xA0..=0xA3 => plain(i + moffs),
        // movs/cmps/stos/lods/scas.
        0xA4..=0xA7 | 0xAA..=0xAF => plain(i),
        0xA8 => plain(i + 1),
        0xA9 => plain(i + imm),
        // mov r8/r32, imm (REX.W makes 0xB8..=0xBF a 64-bit immediate).
        0xB0..=0xB7 => plain(i + 1),
        0xB8..=0xBF => plain(
            i + if cfg!(target_pointer_width = "64") && rex_w {
                8
            } else {
                imm
            },
        ),
        // shift/rotate r/m, imm8.
        0xC0 | 0xC1 => modrm!(1),
        // ret/int/iret/far call/jmp: control flow.
        0xC2 | 0xC3 | 0xC8 | 0xC9 | 0xCA | 0xCB | 0xCC | 0xCD | 0xCE | 0xCF => flow(),
        // On x64 0xC4/0xC5 start a VEX-encoded instruction, not LES/LDS; VEX
        // prologues are rare and decoding them as ModRM would mis-size them.
        0xC4 | 0xC5 => {
            if cfg!(target_pointer_width = "64") {
                None
            } else {
                modrm!()
            }
        }
        0xC6 => modrm!(1),
        0xC7 => modrm!(imm),
        0xD0..=0xD3 => modrm!(),
        0xD4 | 0xD5 => plain(i + 1),
        0xD6 | 0xD7 => plain(i),
        0xD8..=0xDF => modrm!(),
        // loop/jcxz.
        0xE0..=0xE3 => flow(),
        0xE4..=0xE7 => plain(i + 1),
        // call/jmp rel + far jumps.
        0xE8..=0xEB => flow(),
        0xEC..=0xEF => plain(i),
        0xF1 | 0xF4 => flow(),
        0xF5 => plain(i),
        0xF6 => {
            let m = *p.add(i);
            let reg = (m >> 3) & 7;
            let operand = modrm_len(p, i)?;
            i += operand.len;
            if reg < 2 {
                i += 1; // test r/m8, imm8
            }
            Some(Insn {
                len: i,
                control_flow: false,
                rip_relative: operand.rip_relative,
            })
        }
        0xF7 => {
            let m = *p.add(i);
            let reg = (m >> 3) & 7;
            let operand = modrm_len(p, i)?;
            i += operand.len;
            if reg < 2 {
                i += imm; // test r/m32, imm32
            }
            Some(Insn {
                len: i,
                control_flow: false,
                rip_relative: operand.rip_relative,
            })
        }
        0xF8..=0xFD => plain(i),
        0xFE => modrm!(),
        0xFF => {
            let m = *p.add(i);
            let reg = (m >> 3) & 7;
            let operand = modrm_len(p, i)?;
            i += operand.len;
            // /2 call, /3 call far, /4 jmp, /5 jmp far transfer control.
            if (2..=5).contains(&reg) {
                flow()
            } else {
                Some(Insn {
                    len: i,
                    control_flow: false,
                    rip_relative: operand.rip_relative,
                })
            }
        }
        _ => None,
    }
}

/// Length of a ModRM operand (including SIB and displacement) at `at`.
///
/// On x64 `mod=00, r/m=101` is RIP-relative (`[rip+disp32]`) rather than the
/// absolute `[disp32]` it means in 32-bit code. Its length is identical, but a
/// copied instruction would point somewhere else, so the flag is reported.
unsafe fn modrm_len(p: *const u8, at: usize) -> Option<ModRm> {
    let m = *p.add(at);
    let modv = m >> 6;
    let rm = m & 7;
    let mut len = 1usize;
    let mut rip_relative = false;
    if modv == 3 {
        return Some(ModRm { len, rip_relative });
    }
    if rm == 4 {
        let sib = *p.add(at + len);
        len += 1;
        if modv == 0 && (sib & 7) == 5 {
            len += 4;
        }
    }
    match modv {
        0 => {
            if rm == 5 {
                len += 4;
                // Only the plain r/m=101 form is RIP-relative; with a SIB byte
                // (r/m=100, base=101) the disp32 is an absolute address.
                rip_relative = cfg!(target_pointer_width = "64");
            }
        }
        1 => len += 1,
        2 => len += 4,
        _ => return None,
    }
    Some(ModRm { len, rip_relative })
}

/// Decode a `0F xx` instruction; `at` points at `xx`.
unsafe fn decode_two_byte(p: *const u8, at: usize, _opsize: bool) -> Option<Insn> {
    let op = *p.add(at);
    let i = at + 1;
    let plain = |len: usize| {
        Some(Insn {
            len,
            control_flow: false,
            rip_relative: false,
        })
    };
    let flow = || {
        Some(Insn {
            len: 0,
            control_flow: true,
            rip_relative: false,
        })
    };
    macro_rules! modrm {
        () => {{
            let m = modrm_len(p, i)?;
            Some(Insn {
                len: i + m.len,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }};
        ($extra:expr) => {{
            let m = modrm_len(p, i)?;
            Some(Insn {
                len: i + m.len + $extra,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }};
    }
    match op {
        // 3DNow! (ModRM + imm8), not used by prologues but well-defined.
        0x0F => modrm!(1),
        // syscall/sysret, invd/wbinvd, ud2, prefetchw.
        0x05..=0x0B => plain(i),
        // Group 6/7 and SSE moves.
        0x00..=0x04 | 0x0C..=0x0E | 0x10..=0x2F => modrm!(),
        0x30..=0x37 => plain(i),
        // Three-byte escapes: 0F 38 xx takes a ModRM, 0F 3A xx a ModRM plus
        // an imm8 (SSE4/CRC32 prologues are rare but legal).
        0x38 => {
            let m = modrm_len(p, i + 1)?;
            Some(Insn {
                len: i + 1 + m.len,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }
        0x3A => {
            let m = modrm_len(p, i + 1)?;
            Some(Insn {
                len: i + 1 + m.len + 1,
                control_flow: false,
                rip_relative: m.rip_relative,
            })
        }
        // cmovcc.
        0x40..=0x4F => modrm!(),
        // SSE/MMX.
        0x50..=0x6F => modrm!(),
        0x70..=0x73 => modrm!(1),
        0x74..=0x76 => modrm!(),
        0x77 => plain(i),
        0x78..=0x7F => modrm!(),
        // Near conditional jumps rel32.
        0x80..=0x8F => flow(),
        // setcc.
        0x90..=0x9F => modrm!(),
        0xA0 | 0xA1 | 0xA2 | 0xAA => plain(i),
        0xA3 | 0xAB | 0xB3 | 0xBB => modrm!(),
        0xA4 | 0xAC => modrm!(1),
        0xA5 | 0xAD => modrm!(),
        0xA6 | 0xA7 | 0xAE => modrm!(),
        0xAF => modrm!(),
        0xB0 | 0xB1 | 0xB2 | 0xB4 | 0xB5 | 0xB6 | 0xB7 | 0xB8 | 0xBC | 0xBD | 0xBE | 0xBF => {
            modrm!()
        }
        0xBA => modrm!(1),
        0xC0 | 0xC1 | 0xC3 | 0xC7 => modrm!(),
        0xC2 | 0xC4 | 0xC5 | 0xC6 => modrm!(1),
        0xC8..=0xCF => plain(i),
        0xD0..=0xFF => modrm!(),
        _ => None,
    }
}

/// Total length of whole instructions needed to cover at least `min` bytes.
/// `None` when the prologue contains control flow (which cannot be copied
/// verbatim) or an opcode we do not decode.
pub unsafe fn prologue_len(target: *const u8, min: usize) -> Option<usize> {
    let mut total = 0usize;
    while total < min {
        if !win32::is_readable(target.add(total) as *const c_void, 1) {
            return None;
        }
        let insn = decode(target.add(total))?;
        if insn.control_flow || insn.rip_relative || insn.len == 0 || insn.len > 16 {
            return None;
        }
        total += insn.len;
    }
    if total > 32 {
        None
    } else {
        Some(total)
    }
}

/// Follow an exported function's leading unconditional forwarder(s) to the real
/// body: `jmp rel32`, `jmp rel8`, and `jmp [absolute]` (the `FF 25` import
/// thunk). Returns the final address and the number of hops.
///
/// Detouring the real body (instead of the thunk) means the trampoline is made
/// of ordinary instructions, and every caller -- direct or through the forwarder
/// -- still reaches our hook.
///
/// # Safety
/// `target` must point at readable memory.
pub unsafe fn resolve_forwarders(mut target: *const u8) -> (*const u8, usize) {
    let mut hops = 0usize;
    for _ in 0..8 {
        if !win32::is_readable(target as *const c_void, 2) {
            break;
        }
        let next = match *target {
            0xE9 => {
                if !win32::is_readable(target as *const c_void, 5) {
                    break;
                }
                let rel = std::ptr::read_unaligned(target.add(1) as *const i32) as isize;
                ((target as isize)
                    .checked_add(5)
                    .and_then(|v| v.checked_add(rel)))
                .map(|v| v as *const u8)
            }
            0xEB => {
                let rel = *target.add(1) as i8 as isize;
                ((target as isize)
                    .checked_add(2)
                    .and_then(|v| v.checked_add(rel)))
                .map(|v| v as *const u8)
            }
            0xFF if *target.add(1) == 0x25 => {
                // On x64 `FF 25 disp32` is RIP-relative: the slot is at
                // next-instruction + disp32. On x86 disp32 is the absolute slot.
                indirect_slot(target).map(|dest| dest as *const u8)
            }
            _ => None,
        };
        let Some(next) = next else { break };
        if (next as usize) < 0x1_0000
            || next == target
            || !win32::is_readable(next as *const c_void, 1)
        {
            break;
        }
        target = next;
        hops += 1;
    }
    (target, hops)
}

/// First 16 bytes of `target` for failure diagnostics.
///
/// # Safety
/// `target` may be any pointer; unreadable bytes are rendered as `??`.
pub unsafe fn hex16(target: *const u8) -> String {
    let mut out = String::with_capacity(48);
    for i in 0..16 {
        if win32::is_readable(target.add(i) as *const c_void, 1) {
            out.push_str(&format!("{:02X} ", *target.add(i)));
        } else {
            out.push_str("?? ");
        }
    }
    out.trim_end().to_string()
}

fn rel_fits(at: usize, dest: usize) -> bool {
    let rel = dest as isize - (at as isize + 5);
    rel >= i32::MIN as isize && rel <= i32::MAX as isize
}

/// Write a 5-byte relative `jmp` from `at` to `dest`. Returns `false` (and
/// writes nothing) when `dest` is out of rel32 range.
pub unsafe fn write_jmp(at: usize, dest: usize) -> bool {
    if !rel_fits(at, dest) {
        return false;
    }
    let rel = (dest as isize) - (at as isize + 5);
    let p = at as *mut u8;
    *p = 0xE9;
    // The displacement is only 2-byte aligned inside the instruction, so write
    // it unaligned (a plain `*mut i32` store is UB and panics in debug builds).
    std::ptr::write_unaligned(p.add(1) as *mut i32, rel as i32);
    true
}

/// Resolve the destination of a `FF 25 disp32` import thunk.
///
/// In 32-bit code the displacement is the absolute address of the pointer slot;
/// in 64-bit code it is RIP-relative. The pointer itself is pointer-sized.
unsafe fn indirect_slot(target: *const u8) -> Option<usize> {
    if !win32::is_readable(target as *const c_void, 6) {
        return None;
    }
    let slot = if cfg!(target_pointer_width = "64") {
        let disp = std::ptr::read_unaligned(target.add(2) as *const i32) as isize;
        (target as isize).checked_add(6)?.checked_add(disp)? as usize
    } else {
        std::ptr::read_unaligned(target.add(2) as *const u32) as usize
    };
    let width = std::mem::size_of::<usize>();
    if !win32::is_readable(slot as *const c_void, width) {
        return None;
    }
    let dest = if cfg!(target_pointer_width = "64") {
        std::ptr::read_unaligned(slot as *const u64)
    } else {
        std::ptr::read_unaligned(slot as *const u32) as u64
    };
    Some(dest as usize)
}

/// Write a 14-byte absolute `jmp` (`FF 25 00000000` + address) at `at`.
///
/// A 5-byte rel32 jump only reaches +/-2 GiB, which is not guaranteed between a
/// game's injected module and a system DLL on x64, so a near relay page holds
/// this form and the target gets a rel32 jump to the relay.
unsafe fn write_abs_jmp(at: usize, dest: usize) {
    let p = at as *mut u8;
    *p = 0xFF;
    *p.add(1) = 0x25;
    std::ptr::write_unaligned(p.add(2) as *mut i32, 0);
    std::ptr::write_unaligned(p.add(6) as *mut u64, dest as u64);
}

/// Allocate `size` executable bytes within +/-2 GiB of `target`, scanning upwards
/// then downwards in allocation-granularity steps. Returns null when no page in
/// range is free.
unsafe fn alloc_near(target: usize, size: usize) -> *mut u8 {
    const GRANULARITY: usize = 0x1_0000;
    const REACH: usize = 0x7FFF_0000;
    let base = target & !(GRANULARITY - 1);
    let mut addr = base;
    for _ in 0..(REACH / GRANULARITY) {
        addr = match addr.checked_add(GRANULARITY) {
            Some(a) if a <= target.saturating_add(REACH) => a,
            _ => break,
        };
        let p = win32::VirtualAlloc(addr as *mut c_void, size, 0x3000, 0x40);
        if !p.is_null() {
            return p as *mut u8;
        }
    }
    addr = base;
    for _ in 0..(REACH / GRANULARITY) {
        addr = match addr.checked_sub(GRANULARITY) {
            Some(a) if a >= target.saturating_sub(REACH) => a,
            _ => break,
        };
        let p = win32::VirtualAlloc(addr as *mut c_void, size, 0x3000, 0x40);
        if !p.is_null() {
            return p as *mut u8;
        }
    }
    std::ptr::null_mut()
}

/// Destination for the 5-byte jump written at `target`: `hook` itself when it is
/// within rel32 range, otherwise an x64 relay page containing an absolute jump.
/// Allocates everything before the caller starts overwriting code, so a failure
/// can never leave the target half-patched.
unsafe fn jump_destination(target: usize, hook: usize) -> Option<usize> {
    if rel_fits(target, hook) {
        return Some(hook);
    }
    if !cfg!(target_pointer_width = "64") {
        return None;
    }
    let relay = alloc_near(target, 16);
    if relay.is_null() {
        return None;
    }
    write_abs_jmp(relay as usize, hook);
    Some(relay as usize)
}

/// If `target` is a plain forwarder we can patch in place, return `(destination,
/// instruction length)`: `jmp rel32` (5) or `jmp [absolute]` (6). A short
/// `jmp rel8` is too small to hold the 5-byte detour and is not offered.
unsafe fn forwarder_jump(target: *const u8) -> Option<(usize, usize)> {
    if !win32::is_readable(target as *const c_void, 2) {
        return None;
    }
    match *target {
        0xE9 => {
            if !win32::is_readable(target as *const c_void, 5) {
                return None;
            }
            let rel = std::ptr::read_unaligned(target.add(1) as *const i32) as isize;
            let dest = (target as isize).checked_add(5)?.checked_add(rel)?;
            Some((dest as usize, 5))
        }
        0xFF if *target.add(1) == 0x25 => {
            let dest = indirect_slot(target)?;
            if !win32::is_readable(dest as *const c_void, 1) {
                return None;
            }
            Some((dest, 6))
        }
        _ => None,
    }
}

/// Detour a forwarder thunk itself when its destination body cannot be decoded.
/// On x86 the trampoline is `mov eax, dest; jmp eax` (eax is caller-clobbered by
/// the stdcall functions we hook); on x64 it is an absolute `jmp`, which clobbers
/// nothing and has no register/stack assumption.
unsafe fn install_thunk(target: *const u8, dest: usize, hook: usize) -> Option<usize> {
    let jump_to = jump_destination(target as usize, hook)?;
    let tramp = if cfg!(target_pointer_width = "64") {
        win32::VirtualAlloc(std::ptr::null_mut(), 16, 0x3000, 0x40) as *mut u8
    } else {
        win32::VirtualAlloc(std::ptr::null_mut(), 8, 0x3000, 0x40) as *mut u8
    };
    if tramp.is_null() {
        return None;
    }
    if cfg!(target_pointer_width = "64") {
        write_abs_jmp(tramp as usize, dest);
    } else {
        *tramp = 0xB8;
        std::ptr::write_unaligned(tramp.add(1) as *mut u32, dest as u32);
        *tramp.add(5) = 0xFF;
        *tramp.add(6) = 0xE0;
    }
    let mut old = 0u32;
    if win32::VirtualProtect(target as *mut c_void, 5, 0x40, &mut old) == 0 {
        win32::VirtualFree(tramp as *mut c_void, 0, 0x8000);
        return None;
    }
    std::ptr::write_bytes(target as *mut u8, 0x90, 5);
    let ok = write_jmp(target as usize, jump_to);
    let mut tmp = 0u32;
    win32::VirtualProtect(target as *mut c_void, 5, old, &mut tmp);
    if !ok {
        win32::VirtualFree(tramp as *mut c_void, 0, 0x8000);
        return None;
    }
    Some(tramp as usize)
}

/// Install a 5-byte inline jump at `target` to `hook`, returning the address of
/// the trampoline (stolen bytes + a jump back to `target + stolen`).
///
/// Leading forwarders are followed first, so a `CloseHandle`-style export thunk
/// (`jmp [IAT]`) is patched at its real body. If that body cannot be decoded,
/// the thunk itself is detoured instead, so a weird prologue never makes the
/// entry point silently unhookable. `None` (fail-open) when neither path is
/// safe or the trampoline cannot be allocated. The trampoline is a stand-in for
/// the original function, so the wrapper calls it to reach the real
/// implementation.
pub unsafe fn install_inline(target: *mut c_void, hook: usize) -> Option<usize> {
    if target.is_null() || hook == 0 {
        return None;
    }
    let original = target as *const u8;
    let (body, hops) = resolve_forwarders(original);
    let Some(stolen) = prologue_len(body, 5) else {
        return if hops > 0 {
            forwarder_jump(original).and_then(|(dest, _)| install_thunk(original, dest, hook))
        } else {
            None
        };
    };
    let body_addr = body as usize;
    // A 5-byte rel32 jump can only reach within +/-2 GiB; on x64 allocate a near
    // relay page when needed *before* touching the target.
    let jump_to = jump_destination(body_addr, hook)?;
    // The trampoline copies the stolen bytes verbatim (RIP-relative instructions
    // are refused by `prologue_len`), then returns to the next instruction. On
    // x64 the way back is absolute so the trampoline can live anywhere.
    let tramp_size = if cfg!(target_pointer_width = "64") {
        stolen + 16
    } else {
        stolen + 8
    };
    let tramp = win32::VirtualAlloc(std::ptr::null_mut(), tramp_size, 0x3000, 0x40);
    if tramp.is_null() {
        return None;
    }
    // Copy the stolen whole instructions, then jump back to the next instruction.
    std::ptr::copy_nonoverlapping(body, tramp as *mut u8, stolen);
    if cfg!(target_pointer_width = "64") {
        write_abs_jmp(tramp as usize + stolen, body_addr + stolen);
    } else if !write_jmp(tramp as usize + stolen, body_addr + stolen) {
        win32::VirtualFree(tramp, 0, 0x8000);
        return None;
    }
    // Overwrite the target: NOP-fill the displaced bytes, then the jmp.
    let mut old = 0u32;
    if win32::VirtualProtect(body as *mut c_void, stolen, 0x40, &mut old) == 0 {
        win32::VirtualFree(tramp, 0, 0x8000);
        return None;
    }
    std::ptr::write_bytes(body as *mut u8, 0x90, stolen);
    let ok = write_jmp(body_addr, jump_to);
    let mut tmp = 0u32;
    win32::VirtualProtect(body as *mut c_void, stolen, old, &mut tmp);
    if !ok {
        // Should be unreachable (checked above); keep the code bytes sane.
        win32::VirtualFree(tramp, 0, 0x8000);
        return None;
    }
    Some(tramp as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prologue(bytes: &[u8], min: usize) -> Option<usize> {
        unsafe { prologue_len(bytes.as_ptr(), min) }
    }

    #[test]
    fn decodes_typical_msvc_prologue() {
        // mov edi,edi ; push ebp ; mov ebp,esp ; sub esp,imm8
        let code = [0x8B, 0xFF, 0x55, 0x8B, 0xEC, 0x83, 0xEC, 0x10];
        // 8B FF (2) + 55 (1) + 8B EC (2) covers the 5-byte patch.
        assert_eq!(prologue(&code, 5), Some(5));
        // A 7-byte request must take the whole `sub esp, imm8` (3) too.
        assert_eq!(prologue(&code, 7), Some(8));
    }

    #[test]
    fn decodes_cet_endbr_and_sse_prologues() {
        // endbr32 ; push ebp ; mov ebp,esp
        let endbr = [0xF3, 0x0F, 0x1E, 0xFB, 0x55, 0x8B, 0xEC];
        assert_eq!(prologue(&endbr, 5), Some(5));
        // 5-byte nop (nop dword ptr [eax+eax]) ; mov eax, imm32
        let nop = [0x0F, 0x1F, 0x44, 0x00, 0x00, 0xB8, 0x2A, 0x00, 0x00, 0x00];
        assert_eq!(prologue(&nop, 5), Some(5));
        // movss xmm0, dword ptr [abs] / [rip+disp32]: relocatable on x86,
        // refused on x64 (a verbatim copy would read the wrong address).
        let sse = [0xF3, 0x0F, 0x10, 0x05, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(
            prologue(&sse, 5),
            if cfg!(target_pointer_width = "64") {
                None
            } else {
                Some(8)
            }
        );
        // xorps xmm0, xmm0 ; ret (only the first instruction is stolen)
        let xorps = [0x0F, 0x57, 0xC0, 0xC3];
        assert_eq!(prologue(&xorps, 3), Some(3));
        // movdqa xmm0, [abs] (66 0F 6F /r), RIP-relative on x64.
        let movdqa = [0x66, 0x0F, 0x6F, 0x05, 1, 2, 3, 4];
        assert_eq!(
            prologue(&movdqa, 5),
            if cfg!(target_pointer_width = "64") {
                None
            } else {
                Some(8)
            }
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn decodes_x64_rex_and_refuses_rip_relative_operands() {
        // sub rsp,0x38 ; and qword ptr [rsp+0x48],0 (the real d3d9 entry point).
        let real = [0x48, 0x83, 0xEC, 0x38, 0x48, 0x83, 0x64, 0x24, 0x48, 0x00];
        assert_eq!(prologue(&real, 5), Some(10));
        // push r13 (41 55) - 0x41 is a REX prefix, not `inc ecx`.
        assert_eq!(prologue(&[0x41, 0x55, 0x48, 0x83, 0xEC, 0x20], 2), Some(2));
        // mov rax, imm64 (REX.W + B8 + 8 bytes).
        let movabs = [0x48, 0xB8, 1, 2, 3, 4, 5, 6, 7, 8, 0xC3];
        assert_eq!(prologue(&movabs, 5), Some(10));
        // mov rax, fs:[0x30] uses an absolute SIB disp32, not RIP-relative.
        let fs = [0x64, 0x48, 0x8B, 0x04, 0x25, 0x30, 0, 0, 0, 0xC3];
        assert_eq!(prologue(&fs, 5), Some(9));
        // A RIP-relative first instruction must fail open, never be copied.
        let rip = [0x48, 0x8B, 0x05, 0x10, 0, 0, 0, 0, 0xC3];
        assert_eq!(prologue(&rip, 5), None);
        // VEX-encoded instructions are refused (0xC4/0xC5 are not LES/LDS on x64).
        assert_eq!(prologue(&[0xC5, 0xF8, 0x10, 0xC0], 3), None);
    }

    #[test]
    fn decodes_ff_and_segment_prefixed_prologues() {
        // push dword ptr [esi+8] ; mov eax, imm32
        let ff = [0xFF, 0x76, 0x08, 0xB8, 0x01, 0x00, 0x00, 0x00];
        assert_eq!(prologue(&ff, 5), Some(8));
        // mov eax, fs:[0] - moffs32 on x86, moffs64 on x64.
        let seg = [0x64, 0xA1, 0x00, 0x00, 0x00, 0x00, 0x55];
        assert_eq!(
            prologue(&seg, 5),
            if cfg!(target_pointer_width = "64") {
                Some(10)
            } else {
                Some(6)
            }
        );
        // mov ecx, fs:[disp32] - RIP-relative on x64.
        let seg2 = [0x64, 0x8B, 0x0D, 0x00, 0x00, 0x00, 0x00, 0xC3];
        assert_eq!(
            prologue(&seg2, 5),
            if cfg!(target_pointer_width = "64") {
                None
            } else {
                Some(7)
            }
        );
    }

    #[test]
    fn decodes_common_arithmetic_and_memory_forms() {
        // (bytes, minimum to cover, expected stolen length); moffs is 8 bytes on x64.
        let moffs = if cfg!(target_pointer_width = "64") {
            9
        } else {
            5
        };
        let cases: &[(&[u8], usize, usize)] = &[
            (&[0x33, 0xC0, 0x55], 2, 2),             // xor eax,eax
            (&[0x2B, 0x45, 0x08], 3, 3),             // sub eax,[ebp+8]
            (&[0x03, 0x45, 0x08, 0x55], 3, 3),       // add eax,[ebp+8]
            (&[0xA1, 1, 2, 3, 4, 0xC3], 5, moffs),   // mov eax,moffs
            (&[0xA3, 1, 2, 3, 4, 0xC3], 5, moffs),   // mov moffs,eax
            (&[0x0F, 0xB6, 0xC0, 0xC3], 3, 3),       // movzx eax,al
            (&[0x8D, 0x45, 0xF0, 0xC3], 3, 3),       // lea eax,[ebp-16]
            (&[0x89, 0x45, 0xFC, 0xC3], 3, 3),       // mov [ebp-4],eax
            (&[0xC7, 0x45, 0xFC, 1, 2, 3, 4], 5, 7), // mov dword [ebp-4],imm32
            (&[0xF7, 0xD8, 0x55], 2, 2),             // neg eax
            (&[0xF7, 0xC0, 1, 2, 3, 4], 5, 6),       // test eax,imm32
            (&[0x83, 0xEC, 0x10, 0x55], 3, 3),       // sub esp,10
            (&[0x81, 0xEC, 1, 2, 3, 4], 5, 6),       // sub esp,imm32
            (&[0x6A, 0xFF, 0x55], 2, 2),             // push -1
            (&[0x68, 1, 2, 3, 4], 5, 5),             // push imm32
            (&[0x66, 0xB8, 1, 2, 0xC3], 4, 4),       // mov ax,imm16
            (&[0x0F, 0x71, 0xD0, 0x08, 0xC3], 4, 4), // psrlw mm0,8
        ];
        for &(code, min, want) in cases {
            assert_eq!(prologue(code, min), Some(want), "{code:02X?}");
        }
    }

    #[test]
    fn bails_on_control_flow() {
        // Relative call/jump must never be relocated without fixups.
        assert_eq!(prologue(&[0xE8, 0, 0, 0, 0, 0x90], 5), None);
        assert_eq!(prologue(&[0xE9, 0, 0, 0, 0, 0x90], 5), None);
        assert_eq!(prologue(&[0xEB, 0x10, 0x90], 2), None);
        assert_eq!(prologue(&[0xFF, 0xD0, 0x90], 2), None); // call eax
        assert_eq!(prologue(&[0xFF, 0xE0, 0x90], 2), None); // jmp eax
        assert_eq!(prologue(&[0x0F, 0x84, 0, 0, 0, 0], 5), None); // jz rel32
        assert_eq!(prologue(&[0xC3], 1), None); // ret
        assert_eq!(prologue(&[0x9A, 0, 0, 0, 0, 0, 0], 1), None); // call far
    }

    #[test]
    fn decodes_three_byte_escapes_and_bails_on_unknown_two_byte_opcodes() {
        // 0F 38 F0 (movbe) with a register ModRM.
        assert_eq!(prologue(&[0x0F, 0x38, 0xF0, 0xC0], 4), Some(4));
        // F2 0F 38 F0 /r (crc32) with an absolute memory operand (RIP-relative
        // on x64, where it is refused).
        assert_eq!(
            prologue(&[0xF2, 0x0F, 0x38, 0xF0, 0x05, 1, 2, 3, 4], 5),
            if cfg!(target_pointer_width = "64") {
                None
            } else {
                Some(9)
            }
        );
        // 0F 39 is not a defined two-byte opcode we accept.
        assert_eq!(prologue(&[0x0F, 0x39, 0xC3], 2), None);
    }

    #[cfg(target_arch = "x86")]
    #[test]
    fn follows_relative_and_indirect_forwarders() {
        unsafe {
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 128, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            // mem+0: jmp rel32 -> mem+32
            let body = mem.add(32);
            let at = mem as usize;
            *mem = 0xE9;
            std::ptr::write_unaligned(
                mem.add(1) as *mut i32,
                (body as isize - (at as isize + 5)) as i32,
            );
            // mem+16: jmp rel8 -> mem+32 (rel8 is from the end of the 2-byte jmp)
            let short = mem.add(16);
            *short = 0xEB;
            *short.add(1) = 14;
            // mem+64: FF 25 [mem+80] -> mem+96
            let indirect = mem.add(64);
            *indirect = 0xFF;
            *indirect.add(1) = 0x25;
            let slot = mem.add(80);
            std::ptr::write_unaligned(indirect.add(2) as *mut u32, slot as u32);
            std::ptr::write_unaligned(slot as *mut u32, mem.add(96) as u32);

            assert_eq!(resolve_forwarders(mem).0, body);
            assert_eq!(resolve_forwarders(short).0, mem.add(32));
            assert_eq!(resolve_forwarders(indirect).0, mem.add(96));
            // A normal prologue is not a forwarder.
            *body = 0x55;
            assert_eq!(resolve_forwarders(body).0, body);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn follows_relative_and_rip_relative_forwarders_on_x64() {
        unsafe {
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 128, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            // mem+0: jmp rel32 -> mem+32
            let body = mem.add(32);
            *mem = 0xE9;
            std::ptr::write_unaligned(
                mem.add(1) as *mut i32,
                (body as isize - (mem as isize + 5)) as i32,
            );
            // mem+16: jmp rel8 -> mem+32
            let short = mem.add(16);
            *short = 0xEB;
            *short.add(1) = 14;
            // mem+64: FF 25 [rip+10] -> mem+80, holding a 64-bit pointer to mem+96
            let indirect = mem.add(64);
            *indirect = 0xFF;
            *indirect.add(1) = 0x25;
            std::ptr::write_unaligned(indirect.add(2) as *mut i32, 10);
            let slot = mem.add(80);
            std::ptr::write_unaligned(slot as *mut u64, mem.add(96) as u64);

            assert_eq!(resolve_forwarders(mem).0, body);
            assert_eq!(resolve_forwarders(short).0, mem.add(32));
            assert_eq!(resolve_forwarders(indirect).0, mem.add(96));
            *body = 0x55;
            assert_eq!(resolve_forwarders(body).0, body);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn install_inline_works_on_x64_and_uses_a_near_relay_for_far_hooks() {
        unsafe {
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 64, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            // sub rsp,0x28 ; mov eax,42 ; add rsp,0x28 ; ret
            mem.copy_from_nonoverlapping(
                [
                    0x48u8, 0x83, 0xEC, 0x28, 0xB8, 42, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0xC3,
                ]
                .as_ptr(),
                14,
            );
            let f: extern "system" fn() -> u32 = std::mem::transmute(mem);
            assert_eq!(f(), 42);
            extern "system" fn hook() -> u32 {
                0x600D
            }
            let tramp = install_inline(mem as *mut c_void, hook as *const () as usize)
                .expect("x64 detour installs");
            assert_eq!(f(), 0x600D);
            let orig: extern "system" fn() -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);

            // A destination >2 GiB away must go through an absolute-jump relay.
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 64, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            let far = mem as usize + 0x9000_0000; // > i32::MAX away
            assert!(!rel_fits(mem as usize, far));
            let relay = jump_destination(mem as usize, far).expect("near relay allocated");
            assert_ne!(relay, far, "a far destination must go through a relay");
            assert!(rel_fits(mem as usize, relay), "relay is not reachable");
            assert_eq!(*(relay as *const u8), 0xFF);
            assert_eq!(*(relay as *const u8).add(1), 0x25);
            let target = std::ptr::read_unaligned((relay as *const u8).add(6) as *const u64);
            assert_eq!(target as usize, far);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
        }
    }

    #[test]
    fn hex_dump_is_available_for_diagnostics() {
        let code = [0x55u8, 0x8B, 0xEC, 0xC3];
        let text = unsafe { hex16(code.as_ptr()) };
        assert!(text.starts_with("55 8B EC C3"));
    }

    /// Executing these buffers only works in a 32-bit process; on x64 they are
    /// decoded and relocated but not called.
    #[cfg(target_arch = "x86")]
    #[test]
    fn install_inline_executes_sse_ff_and_segment_prologues() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static HITS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn hook() -> u32 {
            HITS.fetch_add(1, Ordering::SeqCst);
            0x600D
        }
        extern "system" fn hook_arg(_arg: u32) -> u32 {
            HITS.fetch_add(1, Ordering::SeqCst);
            0x600D
        }
        unsafe {
            // 0F-prefixed: xorps xmm0,xmm0 ; mov eax,42 ; ret
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 64, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            mem.copy_from_nonoverlapping([0x0Fu8, 0x57, 0xC0, 0xB8, 42, 0, 0, 0, 0xC3].as_ptr(), 9);
            let f: extern "system" fn() -> u32 = std::mem::transmute(mem);
            assert_eq!(f(), 42);
            let tramp = install_inline(mem as *mut c_void, hook as *const () as usize).unwrap();
            assert_eq!(f(), 0x600D);
            let orig: extern "system" fn() -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);

            // FF /r: push ebp ; mov ebp,esp ; push [ebp+8] ; mov eax,42 ; pop ebp ; ret 4
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 64, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            // ... ; mov esp,ebp ; pop ebp ; ret 4
            mem.copy_from_nonoverlapping(
                [
                    0x55u8, 0x8B, 0xEC, 0xFF, 0x75, 0x08, 0xB8, 42, 0, 0, 0, 0x8B, 0xE5, 0x5D,
                    0xC2, 4, 0,
                ]
                .as_ptr(),
                17,
            );
            let f: extern "system" fn(u32) -> u32 = std::mem::transmute(mem);
            assert_eq!(f(7), 42);
            let tramp = install_inline(mem as *mut c_void, hook_arg as *const () as usize).unwrap();
            assert_eq!(f(7), 0x600D);
            let orig: extern "system" fn(u32) -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(7), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);

            // Segment prefix: mov eax, fs:[0] ; mov eax,42 ; ret
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 64, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            mem.copy_from_nonoverlapping(
                [0x64u8, 0xA1, 0, 0, 0, 0, 0xB8, 42, 0, 0, 0, 0xC3].as_ptr(),
                12,
            );
            let f: extern "system" fn() -> u32 = std::mem::transmute(mem);
            assert_eq!(f(), 42);
            let tramp = install_inline(mem as *mut c_void, hook as *const () as usize).unwrap();
            assert_eq!(f(), 0x600D);
            let orig: extern "system" fn() -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
            assert!(HITS.load(Ordering::SeqCst) >= 3);
        }
    }

    #[cfg(target_arch = "x86")]
    #[test]
    fn install_inline_hooks_normal_and_forwarded_prologues() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static HITS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn hook() -> u32 {
            HITS.fetch_add(1, Ordering::SeqCst);
            0x600D
        }
        unsafe {
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 256, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            // mem+0: forwarder jmp rel32 -> mem+32
            let body = mem.add(32);
            *mem = 0xE9;
            std::ptr::write_unaligned(
                mem.add(1) as *mut i32,
                (body as isize - (mem as isize + 5)) as i32,
            );
            // body: push ebp ; mov ebp,esp ; mov eax, 42 ; pop ebp ; ret
            body.copy_from_nonoverlapping([0x55u8, 0x8B, 0xEC].as_ptr(), 3);
            *body.add(3) = 0xB8;
            std::ptr::write_unaligned(body.add(4) as *mut u32, 42);
            *body.add(8) = 0x5D;
            *body.add(9) = 0xC3;

            let f: extern "system" fn() -> u32 = std::mem::transmute(mem);
            assert_eq!(f(), 42);
            let tramp = install_inline(mem as *mut c_void, hook as *const () as usize)
                .expect("hook installs through the forwarder");
            assert_eq!(f(), 0x600D);
            assert_eq!(HITS.load(Ordering::SeqCst), 1);
            let orig: extern "system" fn() -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
        }

        unsafe {
            // A body the decoder genuinely refuses (address-size prefix), reached
            // through a 5-byte forwarder: the thunk itself must still be hooked.
            let mem = win32::VirtualAlloc(std::ptr::null_mut(), 128, 0x3000, 0x40) as *mut u8;
            assert!(!mem.is_null());
            let body = mem.add(32);
            *mem = 0xE9;
            std::ptr::write_unaligned(
                mem.add(1) as *mut i32,
                (body as isize - (mem as isize + 5)) as i32,
            );
            body.copy_from_nonoverlapping([0x67u8, 0x90].as_ptr(), 2); // nop with 67 prefix
            *body.add(2) = 0xB8;
            std::ptr::write_unaligned(body.add(3) as *mut u32, 42);
            *body.add(7) = 0xC3;
            let f: extern "system" fn() -> u32 = std::mem::transmute(mem);
            assert_eq!(f(), 42);
            assert!(prologue_len(body, 5).is_none());
            let tramp = install_inline(mem as *mut c_void, hook as *const () as usize)
                .expect("thunk fallback installs");
            assert_eq!(f(), 0x600D);
            let orig: extern "system" fn() -> u32 = std::mem::transmute(tramp);
            assert_eq!(orig(), 42);
            win32::VirtualFree(mem as *mut c_void, 0, 0x8000);
        }
    }
}
