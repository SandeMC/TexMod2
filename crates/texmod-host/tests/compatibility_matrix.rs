//! Compatibility matrix: API imports, bitness, module layout, loader presence.
//!
//! These are static checks on PE images/folders, so they run without a game.

#![cfg(windows)]

use std::path::PathBuf;

use texmod_host::compat::{classify_imports, Compatibility};
use texmod_host::delivery;
use texmod_host::pe::{self, Bitness};
use texmod_host::{Delivery, Method};

/// Minimal PE32 image exporting `InitializeASI` (a fake ASI loader).
fn fake_asi_loader() -> Vec<u8> {
    let mut b = vec![0u8; 0x400];
    b[0..2].copy_from_slice(b"MZ");
    let pe = 0x80usize;
    b[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
    b[pe..pe + 4].copy_from_slice(b"PE\0\0");
    let coff = pe + 4;
    b[coff..coff + 2].copy_from_slice(&0x014Cu16.to_le_bytes()); // i386
    b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes()); // one section
    b[coff + 16..coff + 18].copy_from_slice(&0x00E0u16.to_le_bytes()); // optional size

    let opt = coff + 20;
    b[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes()); // PE32
    b[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes()); // SizeOfImage
    b[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfHeaders
    b[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
    let dd = opt + 96;
    b[dd..dd + 4].copy_from_slice(&0x1000u32.to_le_bytes()); // export RVA
    b[dd + 4..dd + 8].copy_from_slice(&0x100u32.to_le_bytes()); // export size

    let sec = opt + 0xE0;
    b[sec..sec + 8].copy_from_slice(b".rdata\0\0");
    b[sec + 8..sec + 12].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualSize
    b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
    b[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData
    b[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
    b[sec + 36..sec + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes()); // initialized data, read

    let exp = 0x200usize; // RVA 0x1000
    b[exp + 12..exp + 16].copy_from_slice(&0x1040u32.to_le_bytes()); // DLL name RVA
    b[exp + 16..exp + 20].copy_from_slice(&1u32.to_le_bytes()); // Base
    b[exp + 20..exp + 24].copy_from_slice(&1u32.to_le_bytes()); // NumberOfFunctions
    b[exp + 24..exp + 28].copy_from_slice(&1u32.to_le_bytes()); // NumberOfNames
    b[exp + 28..exp + 32].copy_from_slice(&0x1060u32.to_le_bytes()); // AddressOfFunctions
    b[exp + 32..exp + 36].copy_from_slice(&0x1064u32.to_le_bytes()); // AddressOfNames
    b[exp + 36..exp + 40].copy_from_slice(&0x1068u32.to_le_bytes()); // AddressOfNameOrdinals

    b[0x240..0x240 + 15].copy_from_slice(b"fakeloader.dll\0");
    b[0x260..0x264].copy_from_slice(&0x1070u32.to_le_bytes()); // function RVA
    b[0x264..0x268].copy_from_slice(&0x1080u32.to_le_bytes()); // name RVA
    b[0x268..0x26A].copy_from_slice(&0u16.to_le_bytes()); // ordinal
    b[0x270] = 0xC3; // ret
    b[0x280..0x280 + 14].copy_from_slice(b"InitializeASI\0");
    b
}

fn staging(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("texmod2-matrix-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn fake_loader_pe_exports_initialize_asi() {
    let dir = staging("loaderpe");
    let file = dir.join("loader.dll");
    std::fs::write(&file, fake_asi_loader()).unwrap();
    assert!(
        pe::has_export(&file, "InitializeASI"),
        "fake PE is malformed"
    );
    assert_eq!(pe::bitness(&file), Bitness::X86);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matrix_covers_api_bitness_layout_and_loader() {
    // (label, bitness, imports, local d3d9, loader, expect_dx9_ok, expect_auto)
    //
    // `Auto` is injection-first for every game; the loader / local-wrapper layout
    // only decides what the fallback chain may use after a failed injection.
    struct Case {
        label: &'static str,
        bitness: Bitness,
        imports: &'static [&'static str],
        local: bool,
        loader: bool,
        expect_dx9_ok: bool,
        expect_auto: Method,
    }
    let cases = [
        Case {
            label: "32-bit D3D9, system d3d9, no loader",
            bitness: Bitness::X86,
            imports: &["d3d9.dll"],
            local: false,
            loader: false,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
        Case {
            label: "32-bit D3D9, local wrapper, no loader",
            bitness: Bitness::X86,
            imports: &["d3d9.dll"],
            local: true,
            loader: false,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
        Case {
            label: "32-bit D3D9, loader present",
            bitness: Bitness::X86,
            imports: &["d3d9.dll"],
            local: false,
            loader: true,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
        Case {
            label: "64-bit D3D9",
            bitness: Bitness::X64,
            imports: &["d3d9.dll"],
            local: false,
            loader: false,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
        Case {
            label: "32-bit D3D11/DXGI only",
            bitness: Bitness::X86,
            imports: &["d3d11.dll", "dxgi.dll"],
            local: false,
            loader: false,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
        Case {
            label: "32-bit D3D8 via wrapper",
            bitness: Bitness::X86,
            imports: &["d3d8.dll"],
            local: false,
            loader: false,
            expect_dx9_ok: true,
            expect_auto: Method::Inject,
        },
    ];

    for case in cases {
        let dir = staging("case");
        // Layout/loader as seen by the probe.
        if case.local {
            std::fs::write(dir.join(delivery::PROXY_FILE), b"foreign wrapper").unwrap();
        }
        if case.loader {
            std::fs::write(dir.join("dinput8.dll"), fake_asi_loader()).unwrap();
        }
        let compat = Compatibility {
            bitness: case.bitness,
            apis: classify_imports(case.imports),
            local_d3d9: case.local.then(|| dir.join(delivery::PROXY_FILE)),
            local_d3d9_is_ours: false,
            asi_loader: delivery::detect_asi_loader(&dir),
            asi_artifacts: delivery::has_asi_artifacts(&dir),
            ..Default::default()
        };
        assert_eq!(
            compat.supports_dx9_backend(),
            case.expect_dx9_ok,
            "{}",
            case.label
        );
        let plan = delivery::plan(&dir, Delivery::Auto, false);
        assert_eq!(plan.method, case.expect_auto, "{}", case.label);
        let notes = compat.notes().join("\n");
        if case.local {
            assert!(notes.contains("local d3d9.dll"), "{}: {notes}", case.label);
        }
        if case.loader {
            assert!(notes.contains("ASI loader detected"), "{}", case.label);
        }
        if case.bitness == Bitness::X64 {
            assert!(notes.contains("64-bit"), "{}: {notes}", case.label);
            assert!(
                notes.contains("x86_64-pc-windows-msvc"),
                "{}: {notes}",
                case.label
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn probe_reads_bitness_layout_and_loader_from_a_real_pe() {
    let src = std::env::current_exe().unwrap();
    let dir = staging("probe");
    let exe = dir.join("game.exe");
    std::fs::copy(&src, &exe).unwrap();
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(dir.join(delivery::PROXY_FILE), b"foreign wrapper").unwrap();

    let before = Compatibility::probe(&exe);
    assert_eq!(before.bitness, pe::bitness(&src));
    assert!(before.local_d3d9.is_some());
    assert!(!before.local_d3d9_is_ours);
    assert!(before.asi_artifacts);
    assert!(before.asi_loader.is_none());

    std::fs::write(dir.join("dinput8.dll"), fake_asi_loader()).unwrap();
    let after = Compatibility::probe(&exe);
    assert!(after.asi_loader.is_some());
    assert!(after.notes().join("\n").contains("ASI loader detected"));
    let _ = std::fs::remove_dir_all(&dir);
}
