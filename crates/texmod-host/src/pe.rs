//! Minimal, dependency-free PE reader used for delivery prerequisites.
//!
//! Only what TexMod2 needs: the machine/bitness, imported module names, and
//! exported symbol names. Every read is bounds-checked; a malformed or truncated
//! file simply yields fewer fields rather than panicking.

use std::path::Path;

/// PE architecture, derived from the COFF machine field.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Bitness {
    X86,
    X64,
    /// A valid PE for some other machine (ARM, IA64, ...).
    Other,
    /// Not a readable PE image.
    #[default]
    Unknown,
}

impl Bitness {
    pub fn label(self) -> &'static str {
        match self {
            Bitness::X86 => "32-bit (x86)",
            Bitness::X64 => "64-bit (x64)",
            Bitness::Other => "unsupported architecture",
            Bitness::Unknown => "unknown",
        }
    }

    pub fn is_x86(self) -> bool {
        self == Bitness::X86
    }
}

/// The parts of a PE image TexMod2 inspects.
#[derive(Clone, Debug, Default)]
pub struct PeInfo {
    pub bitness: Bitness,
    pub machine: u16,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
}

/// Read and parse `path`.
pub fn read(path: &Path) -> Option<PeInfo> {
    let bytes = std::fs::read(path).ok()?;
    parse(&bytes)
}

/// Bitness of the PE at `path`.
pub fn bitness(path: &Path) -> Bitness {
    read(path).map(|p| p.bitness).unwrap_or(Bitness::Unknown)
}

/// Bitness from the PE headers only.
///
/// A game executable can be tens of megabytes; scoring executable candidates
/// must not read every one of them whole, so this reads just the header block.
pub fn bitness_of(path: &Path) -> Bitness {
    use std::io::Read;

    let Ok(mut file) = std::fs::File::open(path) else {
        return Bitness::Unknown;
    };
    let mut head = vec![0u8; 16 * 1024];
    let n = file.read(&mut head).unwrap_or(0);
    head.truncate(n);
    // `parse` needs the section table for imports; the machine field it reports
    // for bitness lives right after `PE\0\0`, but a header larger than the first
    // read (rare, packed) is read once more.
    if let Some(e) = u32_at(&head, 0x3C) {
        let e = e as usize;
        if e + 24 > head.len() && e < 1024 * 1024 {
            let mut more = vec![0u8; e + 24 - head.len()];
            let n = file.read(&mut more).unwrap_or(0);
            head.extend_from_slice(&more[..n]);
        }
    }
    parse(&head).map(|p| p.bitness).unwrap_or(Bitness::Unknown)
}

/// True when the PE at `path` exports `name`.
pub fn has_export(path: &Path, name: &str) -> bool {
    export_names_of(path).iter().any(|n| n == name)
}

/// Export names of the PE at `path`, read with seeks instead of loading the
/// whole image.
///
/// ASI-loader detection runs this over every DLL in a game folder; a 100 MB
/// module must only cost its headers plus the export name table.
pub fn export_names_of(path: &Path) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};

    fn read_at(file: &mut std::fs::File, offset: u64, buf: &mut [u8]) -> Option<()> {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(buf).ok()?;
        Some(())
    }

    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut head = vec![0u8; 16 * 1024];
    let n = file.read(&mut head).unwrap_or(0);
    head.truncate(n);
    let Some((sections, export_rva)) = export_layout(&head) else {
        return Vec::new();
    };
    if export_rva == 0 {
        return Vec::new();
    }
    let Some(dir_off) = rva_to_off(&sections, export_rva) else {
        return Vec::new();
    };
    let mut dir = [0u8; 40];
    if read_at(&mut file, dir_off as u64, &mut dir).is_none() {
        return Vec::new();
    }
    let count = u32_at(&dir, 24).unwrap_or(0).min(4096) as usize;
    let names_rva = u32_at(&dir, 32).unwrap_or(0);
    if count == 0 || names_rva == 0 {
        return Vec::new();
    }
    let Some(names_off) = rva_to_off(&sections, names_rva) else {
        return Vec::new();
    };
    let mut pointers = vec![0u8; count * 4];
    if read_at(&mut file, names_off as u64, &mut pointers).is_none() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let Some(name_rva) = u32_at(&pointers, i * 4) else {
            continue;
        };
        let Some(name_off) = rva_to_off(&sections, name_rva) else {
            continue;
        };
        let mut buf = [0u8; 256];
        if read_at(&mut file, name_off as u64, &mut buf).is_none() {
            continue;
        }
        if let Some(end) = buf.iter().position(|&c| c == 0) {
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// PE header pieces needed to follow RVAs into the file.
fn export_layout(b: &[u8]) -> Option<(Vec<Section>, u32)> {
    if b.len() < 0x40 || &b[0..2] != b"MZ" {
        return None;
    }
    let e = u32_at(b, 0x3C)? as usize;
    if e + 24 > b.len() || &b[e..e + 4] != b"PE\0\0" {
        return None;
    }
    let coff = e + 4;
    let nsec = u16_at(b, coff + 2)? as usize;
    let opt_size = u16_at(b, coff + 16)? as usize;
    let opt = coff + 20;
    let magic = u16_at(b, opt)?;
    let dd = match magic {
        0x20B => opt + 112,
        _ => opt + 96,
    };
    let export_rva = if dd + 8 <= b.len() {
        u32_at(b, dd).unwrap_or(0)
    } else {
        0
    };
    let sec0 = opt + opt_size;
    let mut sections = Vec::with_capacity(nsec);
    for i in 0..nsec {
        let s = sec0 + i * 40;
        if s + 40 > b.len() {
            break;
        }
        sections.push(Section {
            va: u32_at(b, s + 12).unwrap_or(0),
            vsize: u32_at(b, s + 8).unwrap_or(0),
            raw: u32_at(b, s + 20).unwrap_or(0),
            raw_size: u32_at(b, s + 16).unwrap_or(0),
        });
    }
    Some((sections, export_rva))
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(o)?, *b.get(o + 1)?]))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(o)?,
        *b.get(o + 1)?,
        *b.get(o + 2)?,
        *b.get(o + 3)?,
    ]))
}

struct Section {
    va: u32,
    vsize: u32,
    raw: u32,
    raw_size: u32,
}

fn rva_to_off(sections: &[Section], rva: u32) -> Option<usize> {
    for s in sections {
        let span = s.vsize.max(s.raw_size);
        if rva >= s.va && rva < s.va.saturating_add(span) {
            let delta = rva - s.va;
            if delta >= s.raw_size {
                return None;
            }
            return Some(s.raw.saturating_add(delta) as usize);
        }
    }
    None
}

fn c_string(b: &[u8], off: usize) -> Option<String> {
    if off >= b.len() {
        return None;
    }
    let end = b[off..].iter().position(|&c| c == 0)? + off;
    Some(String::from_utf8_lossy(&b[off..end]).into_owned())
}

fn imports(b: &[u8], sections: &[Section], dir_rva: u32) -> Vec<String> {
    let mut out = Vec::new();
    let Some(mut off) = rva_to_off(sections, dir_rva) else {
        return out;
    };
    for _ in 0..512 {
        let Some(name_rva) = u32_at(b, off + 12) else {
            break;
        };
        let Some(first_thunk) = u32_at(b, off + 16) else {
            break;
        };
        if name_rva == 0 && first_thunk == 0 {
            break;
        }
        if let Some(name_off) = rva_to_off(sections, name_rva) {
            if let Some(name) = c_string(b, name_off) {
                out.push(name);
            }
        }
        off += 20;
        if off + 20 > b.len() {
            break;
        }
    }
    out
}

fn exports(b: &[u8], sections: &[Section], dir_rva: u32) -> Vec<String> {
    let mut out = Vec::new();
    let Some(exp) = rva_to_off(sections, dir_rva) else {
        return out;
    };
    let Some(num_names) = u32_at(b, exp + 24) else {
        return out;
    };
    let Some(names_rva) = u32_at(b, exp + 32) else {
        return out;
    };
    let Some(names_off) = rva_to_off(sections, names_rva) else {
        return out;
    };
    for i in 0..num_names.min(65536) {
        let Some(name_rva) = u32_at(b, names_off + i as usize * 4) else {
            break;
        };
        let Some(name_off) = rva_to_off(sections, name_rva) else {
            continue;
        };
        if let Some(name) = c_string(b, name_off) {
            out.push(name);
        }
    }
    out
}

/// Parse an in-memory PE image.
pub fn parse(b: &[u8]) -> Option<PeInfo> {
    if b.len() < 0x40 || &b[0..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32_at(b, 0x3C)? as usize;
    if e_lfanew + 24 > b.len() || &b[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return None;
    }
    let coff = e_lfanew + 4;
    let machine = u16_at(b, coff)?;
    let bitness = match machine {
        0x014C => Bitness::X86,
        0x8664 => Bitness::X64,
        _ => Bitness::Other,
    };
    let nsec = u16_at(b, coff + 2)? as usize;
    let opt_size = u16_at(b, coff + 16)? as usize;
    let opt = coff + 20;
    if opt + 2 > b.len() {
        return Some(PeInfo {
            bitness,
            machine,
            imports: Vec::new(),
            exports: Vec::new(),
        });
    }
    let magic = u16_at(b, opt)?;
    let dd = if magic == 0x10B {
        opt + 96
    } else if magic == 0x20B {
        opt + 112
    } else {
        opt + 96
    };
    let mut sections = Vec::with_capacity(nsec);
    let sec0 = opt + opt_size;
    for i in 0..nsec {
        let s = sec0 + i * 40;
        if s + 40 > b.len() {
            break;
        }
        let Some(raw_size) = u32_at(b, s + 16) else {
            break;
        };
        let Some(raw) = u32_at(b, s + 20) else {
            break;
        };
        sections.push(Section {
            va: u32_at(b, s + 12).unwrap_or(0),
            vsize: u32_at(b, s + 8).unwrap_or(0),
            raw,
            raw_size,
        });
    }
    let mut info = PeInfo {
        bitness,
        machine,
        imports: Vec::new(),
        exports: Vec::new(),
    };
    // Data directory 0 = exports, 1 = imports (both 8 bytes each).
    if dd + 16 <= b.len() {
        if let Some(exp_rva) = u32_at(b, dd) {
            if exp_rva != 0 {
                info.exports = exports(b, &sections, exp_rva);
            }
        }
        if let Some(imp_rva) = u32_at(b, dd + 8) {
            if imp_rva != 0 {
                info.imports = imports(b, &sections, imp_rva);
            }
        }
    }
    Some(info)
}

/// Minimal PE32 image exporting one name (tests only).
#[cfg(test)]
pub(crate) fn test_pe_with_export(name: &str) -> Vec<u8> {
    let mut b = vec![0u8; 0x400];
    b[0..2].copy_from_slice(b"MZ");
    let pe = 0x80usize;
    b[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
    b[pe..pe + 4].copy_from_slice(b"PE\0\0");
    let coff = pe + 4;
    b[coff..coff + 2].copy_from_slice(&0x014Cu16.to_le_bytes());
    b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
    b[coff + 16..coff + 18].copy_from_slice(&0x00E0u16.to_le_bytes());
    let opt = coff + 20;
    b[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
    b[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
    b[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
    b[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
    let dd = opt + 96;
    b[dd..dd + 4].copy_from_slice(&0x1000u32.to_le_bytes());
    b[dd + 4..dd + 8].copy_from_slice(&0x100u32.to_le_bytes());
    let sec = opt + 0xE0;
    b[sec..sec + 8].copy_from_slice(b".rdata\0\0");
    b[sec + 8..sec + 12].copy_from_slice(&0x1000u32.to_le_bytes());
    b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    b[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
    b[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
    b[sec + 36..sec + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes());
    let exp = 0x200usize;
    b[exp + 12..exp + 16].copy_from_slice(&0x1040u32.to_le_bytes());
    b[exp + 16..exp + 20].copy_from_slice(&1u32.to_le_bytes());
    b[exp + 20..exp + 24].copy_from_slice(&1u32.to_le_bytes());
    b[exp + 24..exp + 28].copy_from_slice(&1u32.to_le_bytes());
    b[exp + 28..exp + 32].copy_from_slice(&0x1060u32.to_le_bytes());
    b[exp + 32..exp + 36].copy_from_slice(&0x1064u32.to_le_bytes());
    b[exp + 36..exp + 40].copy_from_slice(&0x1068u32.to_le_bytes());
    b[0x240..0x240 + 15].copy_from_slice(b"fakeloader.dll\0");
    b[0x260..0x264].copy_from_slice(&0x1070u32.to_le_bytes());
    b[0x264..0x268].copy_from_slice(&0x1080u32.to_le_bytes());
    b[0x268..0x26A].copy_from_slice(&0u16.to_le_bytes());
    b[0x270] = 0xC3;
    let bytes = name.as_bytes();
    assert!(bytes.len() < 32, "export name too long for the fixture");
    b[0x280..0x280 + bytes.len()].copy_from_slice(bytes);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_pe() {
        assert!(parse(b"not a pe").is_none());
        assert_eq!(bitness(Path::new("does-not-exist")), Bitness::Unknown);
    }

    #[test]
    fn reads_exports_with_seeks() {
        let dir = std::env::temp_dir().join(format!("texmod2-pe-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fake.dll");
        std::fs::write(&file, test_pe_with_export("InitializeASI")).unwrap();
        assert!(has_export(&file, "InitializeASI"));
        assert!(!has_export(&file, "SomethingElse"));
        let names = export_names_of(&file);
        assert_eq!(names, ["InitializeASI"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn reads_the_test_executables_bitness_and_imports() {
        let info = read(&std::env::current_exe().unwrap()).expect("test exe is a PE");
        assert!(matches!(info.bitness, Bitness::X86 | Bitness::X64));
        assert_ne!(info.bitness, Bitness::Unknown);
        assert!(
            info.imports
                .iter()
                .any(|n| n.eq_ignore_ascii_case("kernel32.dll")),
            "imports: {:?}",
            info.imports
        );
    }
}
