//! Integration tests against the locally collected fixtures.
//!
//! `fixtures/` is gitignored and not shipped; these tests are no-ops when the
//! fixtures are absent (e.g. CI without the assets).
//!
//! Reading is done through the *listing* API so validation stays cheap even for
//! multi-hundred-megabyte packs; only small entries are inflated.

use std::path::{Path, PathBuf};

use texmod_core::def::DefEntry;
use texmod_core::package::{Package, PackageEntry};
use texmod_core::tpf;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn tpf_files() -> Option<Vec<PathBuf>> {
    let dir = fixtures_dir().join("tpf");
    let rd = std::fs::read_dir(&dir).ok()?;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("tpf")) == Some(true))
        .collect();
    files.sort();
    if files.is_empty() {
        None
    } else {
        Some(files)
    }
}

#[test]
fn reads_real_tpf_fixtures() {
    let Some(files) = tpf_files() else {
        eprintln!("fixtures/tpf not present; skipping");
        return;
    };

    for path in files {
        let bytes = std::fs::read(&path).unwrap();

        let metas = tpf::list_entries(&bytes)
            .unwrap_or_else(|e| panic!("failed to list {}: {e}", path.display()));
        assert!(!metas.is_empty(), "{} listed zero entries", path.display());

        // The embedded definition validates ZipCrypto + def parsing on real data.
        match tpf::read_def_text(&bytes).unwrap() {
            Some(text) => {
                let defs = texmod_core::def::parse(&text)
                    .unwrap_or_else(|e| panic!("bad texmod.def in {}: {e}", path.display()));
                assert!(!defs.is_empty());
                eprintln!(
                    "{}: {} entries, {} def mappings",
                    path.display(),
                    metas.len(),
                    defs.len()
                );
            }
            None => eprintln!(
                "{}: {} entries (no texmod.def)",
                path.display(),
                metas.len()
            ),
        }

        // A single texture entry validates inflate + CRC end-to-end.
        if let Some(m) = metas
            .iter()
            .find(|m| m.name.to_ascii_lowercase().ends_with(".dds"))
        {
            let entry = tpf::read_entry(&bytes, &m.name)
                .unwrap_or_else(|e| {
                    panic!("failed to read '{}' in {}: {e}", m.name, path.display())
                })
                .expect("entry should exist");
            assert!(!entry.data.is_empty());
        }
    }
}

#[test]
fn real_tpf_entries_rebuild_into_a_loadable_package() {
    let Some(files) = tpf_files() else {
        eprintln!("fixtures/tpf not present; skipping");
        return;
    };

    for path in files {
        let bytes = std::fs::read(&path).unwrap();
        let metas = tpf::list_entries(&bytes).unwrap();

        // Bounded sample: first few texture entries with a hash in the name.
        let mut pkg = Package::default();
        for m in metas
            .iter()
            .filter(|m| m.name.to_ascii_lowercase().ends_with(".dds"))
            .take(3)
        {
            let Some(hash) = DefEntry::hash_from_filename(&m.name) else {
                continue;
            };
            let entry = tpf::read_entry(&bytes, &m.name).unwrap().unwrap();
            pkg.entries.push(PackageEntry {
                hash,
                name: m.name.clone(),
                data: entry.data,
            });
        }
        if pkg.entries.is_empty() {
            continue;
        }

        let rebuilt = pkg.to_tpf().unwrap();
        let back = Package::from_tpf_bytes(&rebuilt)
            .unwrap_or_else(|e| panic!("reparse of rebuilt {}: {e}", path.display()));

        assert_eq!(pkg.entries.len(), back.entries.len());
        for (a, b) in pkg.entries.iter().zip(back.entries.iter()) {
            assert_eq!(a.hash, b.hash);
            assert_eq!(a.data, b.data);
        }
        eprintln!(
            "{}: rebuilt {} sampled entries and re-parsed",
            path.display(),
            back.entries.len()
        );
    }
}
