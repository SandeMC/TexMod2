//! End-to-end build tests that need only the repo source: a synthetic
//! `texmod.def` plus texture files are written to a unique temp directory,
//! packed with `tpf::build_from_def`, and read back.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use texmod_core::def::{self, DefEntry};
use texmod_core::tpf;
use texmod_core::zip::ZipEntry;

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "texmod2-tpf-build-{}-{}-{seq}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn pattern(len: usize, step: u32, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|i| ((i.wrapping_mul(step).wrapping_add(seed)) % 251) as u8)
        .collect()
}

#[test]
fn build_from_def_round_trips_entries_hashes_and_comment() {
    let tmp = TempDir::new();
    let dir = &tmp.path;

    let data_a = pattern(2048, 7, 3);
    let data_b = pattern(512, 13, 11);
    std::fs::create_dir_all(dir.join("tex")).unwrap();
    std::fs::write(dir.join("tex/a.dds"), &data_a).unwrap();
    std::fs::write(dir.join("b.dds"), &data_b).unwrap();

    let defs = vec![
        DefEntry {
            hash: 0x4872_89A3,
            path: "tex/a.dds".to_string(),
        },
        DefEntry {
            hash: 0x00AB_CDEF,
            path: "b.dds".to_string(),
        },
    ];

    let bytes = tpf::build_from_def(&defs, dir, Some("integration")).unwrap();

    let entries = tpf::read_entries(&bytes).unwrap();
    assert_eq!(entries.len(), defs.len() + 1);

    let parsed = tpf::def_from_entries(&entries)
        .expect("texmod.def should be embedded")
        .unwrap();
    assert_eq!(parsed, defs);

    let text = tpf::read_def_text(&bytes).unwrap().unwrap();
    assert_eq!(def::parse(&text).unwrap(), defs);

    let a = entries.iter().find(|e| e.name == "tex/a.dds").unwrap();
    assert_eq!(a.data, data_a);
    let b = entries.iter().find(|e| e.name == "b.dds").unwrap();
    assert_eq!(b.data, data_b);

    assert_eq!(tpf::read_comment(&bytes).as_deref(), Some("integration"));
}

#[test]
fn def_lines_round_trip_through_entries_and_parse() {
    let defs = vec![
        DefEntry {
            hash: 0x0000_0001,
            path: "a.dds".to_string(),
        },
        DefEntry {
            hash: 0xDEAD_BEEF,
            path: "sub/dir/tex2.dds".to_string(),
        },
    ];
    let text = def::serialize(&defs);
    assert_eq!(text, "0x00000001|a.dds\n0xDEADBEEF|sub/dir/tex2.dds\n");

    let entries = vec![
        ZipEntry::new("texmod.def", text.clone().into_bytes()),
        ZipEntry::new("a.dds", vec![1u8; 16]),
    ];
    let parsed = tpf::def_from_entries(&entries).unwrap().unwrap();
    assert_eq!(parsed, defs);
    assert_eq!(def::serialize(&parsed), text);

    let none = vec![ZipEntry::new("a.dds", vec![0u8; 4])];
    assert!(tpf::def_from_entries(&none).is_none());
}
