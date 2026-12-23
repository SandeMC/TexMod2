//! Verifies the built `d3d9.dll` actually exports the undecorated entry points a
//! game imports. Parses the PE export directory of each built artifact that
//! exists; skips quietly when a target has not been built.

use std::path::Path;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn rva_to_off(sections: &[(u32, u32, u32)], rva: u32) -> Option<usize> {
    for &(va, size, raw) in sections {
        if rva >= va && rva < va + size.max(1) {
            return Some((rva - va + raw) as usize);
        }
    }
    None
}

fn export_names(b: &[u8]) -> Vec<String> {
    let e_lfanew = u32_at(b, 0x3C) as usize;
    if &b[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return Vec::new();
    }
    let coff = e_lfanew + 4;
    let nsec = u16_at(b, coff + 2) as usize;
    let opt_size = u16_at(b, coff + 16) as usize;
    let opt = coff + 20;
    let magic = u16_at(b, opt);
    let dd = if magic == 0x10b { opt + 96 } else { opt + 112 };

    let mut sections = Vec::new();
    let sec0 = opt + opt_size;
    for i in 0..nsec {
        let s = sec0 + i * 40;
        sections.push((u32_at(b, s + 12), u32_at(b, s + 16), u32_at(b, s + 20)));
    }

    let exp_rva = u32_at(b, dd);
    if exp_rva == 0 {
        return Vec::new();
    }
    let Some(exp) = rva_to_off(&sections, exp_rva) else {
        return Vec::new();
    };
    let num_names = u32_at(b, exp + 24) as usize;
    let names_rva = u32_at(b, exp + 32);
    let Some(names_off) = rva_to_off(&sections, names_rva) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for i in 0..num_names {
        let name_rva = u32_at(b, names_off + i * 4);
        let Some(no) = rva_to_off(&sections, name_rva) else {
            continue;
        };
        let end = b[no..].iter().position(|&c| c == 0).unwrap_or(0) + no;
        out.push(String::from_utf8_lossy(&b[no..end]).into_owned());
    }
    out
}

#[test]
fn exports_are_undecorated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let candidates = [
        root.join("i686-pc-windows-msvc/release/texmod_dx9.dll"),
        root.join("i686-pc-windows-msvc/debug/texmod_dx9.dll"),
        root.join("x86_64-pc-windows-msvc/release/texmod_dx9.dll"),
        root.join("x86_64-pc-windows-msvc/debug/texmod_dx9.dll"),
        root.join("release/texmod_dx9.dll"),
        root.join("debug/texmod_dx9.dll"),
    ];
    let mut checked = 0;
    for path in candidates.iter().filter(|p| p.exists()) {
        let bytes = std::fs::read(path).unwrap();
        let names = export_names(&bytes);
        eprintln!("{}: exports={names:?}", path.display());
        assert!(
            names.iter().any(|n| n == "Direct3DCreate9"),
            "{} does not export Direct3DCreate9: {names:?}",
            path.display()
        );
        assert!(
            names.iter().any(|n| n == "Direct3DCreate9Ex"),
            "{} does not export Direct3DCreate9Ex: {names:?}",
            path.display()
        );
        checked += 1;
    }
    if checked == 0 {
        eprintln!("no built d3d9.dll artifacts found; skipping");
    }
}
