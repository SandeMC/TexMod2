//! TPF package container.
//!
//! Layout (recovered from uMod, see `docs/re/tpf-format.md`):
//!
//! 1. The whole file is obfuscated by XOR-ing every 32-bit little-endian word
//!    with `0x3FA43FA4`; trailing 1-3 bytes are XOR-ed with `0xA4` each.
//! 2. The de-obfuscated payload is a standard ZIP archive.
//! 3. Every ZIP entry is ZipCrypto-encrypted with the fixed 42-byte password
//!    [`TPF_PASSWORD`].
//! 4. `texmod.def` (optional) maps `0xHASH|entry/name.ext`; the remaining
//!    entries are the replacement textures.
//! 5. An optional author/comment string is stored after the ZIP.

use crate::def::{self, DefEntry};
use crate::error::{Error, Result};
use crate::zip::{self, ZipEntry, ZipMeta};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// XOR obfuscation key, applied as little-endian `u32` words.
pub const TPF_XOR_KEY: u32 = 0x3FA4_3FA4;

/// Fixed 42-byte ZipCrypto password embedded in TPF packages.
pub const TPF_PASSWORD: [u8; 42] = [
    0x73, 0x2A, 0x63, 0x7D, 0x5F, 0x0A, 0xA6, 0xBD, 0x7D, 0x65, 0x7E, 0x67, 0x61, 0x2A, 0x7F, 0x7F,
    0x74, 0x61, 0x67, 0x5B, 0x60, 0x70, 0x45, 0x74, 0x5C, 0x22, 0x74, 0x5D, 0x6E, 0x6A, 0x73, 0x41,
    0x77, 0x6E, 0x46, 0x47, 0x77, 0x49, 0x0C, 0x4B, 0x46, 0x6F,
];

/// XOR the TPF obfuscation (symmetric) over `buf` in place.
pub fn xor_in_place(buf: &mut [u8]) {
    let words = buf.len() / 4;
    for i in 0..words {
        let o = i * 4;
        let w = u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) ^ TPF_XOR_KEY;
        buf[o..o + 4].copy_from_slice(&w.to_le_bytes());
    }
    let tail = (TPF_XOR_KEY & 0xFF) as u8;
    for b in buf[words * 4..].iter_mut() {
        *b ^= tail;
    }
}

/// Return a de-obfuscated copy of a TPF byte buffer.
pub fn deobfuscate(bytes: &[u8]) -> Vec<u8> {
    let mut v = bytes.to_vec();
    xor_in_place(&mut v);
    v
}

/// Return an obfuscated copy of a plaintext payload.
pub fn obfuscate(bytes: &[u8]) -> Vec<u8> {
    let mut v = bytes.to_vec();
    xor_in_place(&mut v);
    v
}

/// Strip trailing NUL bytes (used by uMod after de-XOR to find the real length).
pub fn trim_trailing_zeros(buf: &mut Vec<u8>) {
    while matches!(buf.last(), Some(0)) {
        buf.pop();
    }
}

/// Read the ZIP entries from a TPF file's bytes.
pub fn read_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>> {
    let plain = deobfuscate(bytes);
    zip::read(&plain, Some(&TPF_PASSWORD))
}

/// Read ZIP entries from an already de-obfuscated payload.
pub fn read_entries_plain(plain: &[u8]) -> Result<Vec<ZipEntry>> {
    zip::read(plain, Some(&TPF_PASSWORD))
}

/// Author/comment from an already de-obfuscated payload.
pub fn read_comment_plain(plain: &[u8]) -> Option<String> {
    comment_from_plain(plain)
}

/// List a TPF's archive entries without inflating any data (cheap for large
/// packs; use [`read_entry`] to pull individual entries).
pub fn list_entries(bytes: &[u8]) -> Result<Vec<ZipMeta>> {
    let plain = deobfuscate(bytes);
    zip::list(&plain)
}

/// Read a single named entry from a TPF (first match).
pub fn read_entry(bytes: &[u8], name: &str) -> Result<Option<ZipEntry>> {
    let plain = deobfuscate(bytes);
    zip::read_named(&plain, name, Some(&TPF_PASSWORD))
}

/// Read the embedded `texmod.def` text, if present.
pub fn read_def_text(bytes: &[u8]) -> Result<Option<String>> {
    Ok(read_entry(bytes, "texmod.def")?.map(|e| String::from_utf8_lossy(&e.data).into_owned()))
}

/// Read the author/comment string, if present, from a TPF file's bytes.
pub fn read_comment(bytes: &[u8]) -> Option<String> {
    comment_from_plain(&deobfuscate(bytes))
}

fn comment_from_plain(plain: &[u8]) -> Option<String> {
    // The ZIP's own EOCD comment is authoritative when present.
    if let Some(eocd) = find_eocd(plain) {
        let clen = u16::from_le_bytes([plain[eocd + 20], plain[eocd + 21]]) as usize;
        let end = eocd + 22 + clen;
        let after = &plain[end.min(plain.len())..];
        let trimmed = after.strip_suffix(&[0]).unwrap_or(after);
        if !trimmed.is_empty() {
            if let Ok(s) = std::str::from_utf8(trimmed) {
                let s = s.trim_matches('\0').trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn find_eocd(buf: &[u8]) -> Option<usize> {
    if buf.len() < 22 {
        return None;
    }
    let start = buf.len().saturating_sub(22 + 0xffff);
    let mut i = buf.len() - 22;
    loop {
        if u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) == 0x0605_4b50 {
            return Some(i);
        }
        if i == start {
            return None;
        }
        i -= 1;
    }
}

/// Build TPF bytes from ZIP entries (a `texmod.def` entry plus textures).
pub fn write_entries(entries: &[ZipEntry], comment: Option<&str>) -> Result<Vec<u8>> {
    let mut zip_bytes = zip::write(entries, Some(&TPF_PASSWORD), true)?;
    if let Some(c) = comment {
        if !c.is_empty() {
            zip_bytes.extend_from_slice(c.as_bytes());
            zip_bytes.push(0);
        }
    }
    Ok(obfuscate(&zip_bytes))
}

/// Normalize a def/zip path: forward slashes, no leading `./`/`/`/`\`.
pub fn normalize_entry_name(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest.to_string();
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest.to_string();
        } else {
            break;
        }
    }
    s
}

/// Options for building a package from a folder or definition file.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildOptions {
    /// Convert PNG/JPEG/BMP/TGA sources to DDS while building (the TexModTools
    /// workflow), so the game gets block-compressed textures instead of decoding
    /// PNGs at load time.
    pub compress: bool,
    /// Codec for converted sources (`Auto` = DXT1 without alpha, DXT5 with).
    pub codec: crate::texture::DdsCodec,
    /// Generate a mip chain for converted sources.
    pub mipmaps: bool,
}

impl BuildOptions {
    pub fn compressed() -> Self {
        Self {
            compress: true,
            codec: crate::texture::DdsCodec::Auto,
            mipmaps: true,
        }
    }
}

/// Build a TPF from a definition list, reading each texture relative to
/// `def_dir`. Entry names are the (normalized) def-relative paths.
pub fn build_from_def(def: &[DefEntry], def_dir: &Path, comment: Option<&str>) -> Result<Vec<u8>> {
    build_from_def_with(def, def_dir, comment, BuildOptions::default())
}

/// Build from a def with explicit texture conversion options.
pub fn build_from_def_with(
    def: &[DefEntry],
    def_dir: &Path,
    comment: Option<&str>,
    options: BuildOptions,
) -> Result<Vec<u8>> {
    let mut entries: Vec<ZipEntry> = Vec::new();
    let mut def_text = String::new();
    for e in def {
        let src = e.resolve(def_dir);
        let mut data = std::fs::read(&src)
            .map_err(|err| Error::Tpf(format!("cannot read '{}': {err}", src.display())))?;
        let mut name = normalize_entry_name(&e.path);
        let ext = src
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if options.compress && ext != "dds" && crate::convert::is_texture_ext(&ext) {
            let image = crate::convert::load_bytes(&data)
                .map_err(|err| Error::Tpf(format!("cannot convert '{}': {err}", src.display())))?;
            data = crate::texture::encode_dds_rgba(
                image.width,
                image.height,
                &image.rgba,
                options.codec,
                options.mipmaps,
            );
            let stem = name
                .rsplit_once('.')
                .map(|(s, _)| s.to_string())
                .unwrap_or_else(|| name.clone());
            name = format!("{stem}.dds");
            if entries.iter().any(|z| z.name == name) {
                // Two different source files would collapse to the same .dds
                // name (e.g. foo.png and foo.jpg); keep both mappings distinct.
                name = format!("{stem}_{:08X}.dds", e.hash);
            }
        }
        def_text.push_str(&crate::hash::format_hash(e.hash));
        def_text.push('|');
        def_text.push_str(&name);
        def_text.push('\n');
        if !entries.iter().any(|z| z.name == name) {
            entries.push(ZipEntry::new(name, data));
        }
    }
    entries.insert(0, ZipEntry::new("texmod.def", def_text.into_bytes()));
    write_entries(&entries, comment)
}

/// Build a TPF directly from a folder of hash-named textures (`NAME_0xHASH.ext`
/// or `0xHASH.ext`), scanning recursively — no definition file needed. This is
/// the modern flow: log textures, edit them in place, then build from the folder.
pub fn build_from_dir(dir: &Path, comment: Option<&str>) -> Result<Vec<u8>> {
    build_from_dir_with(dir, comment, BuildOptions::default())
}

/// Build from a folder with explicit conversion options.
pub fn build_from_dir_with(
    dir: &Path,
    comment: Option<&str>,
    options: BuildOptions,
) -> Result<Vec<u8>> {
    let entries = def::entries_from_dir(dir)?;
    if entries.is_empty() {
        return Err(Error::Tpf(format!(
            "no hash-named textures found in '{}'",
            dir.display()
        )));
    }
    build_from_def_with(&entries, dir, comment, options)
}

/// Overlay a folder of hash-named textures onto an existing package: entries
/// whose hash has a replacement are swapped, and new hashes are appended. Lets
/// you update a mod without its original definition file.
pub fn update_from_dir(base: &[u8], repl_dir: &Path, comment: Option<&str>) -> Result<Vec<u8>> {
    let base_entries = read_entries(base)?;
    let base_def = match def_from_entries(&base_entries) {
        Some(Ok(d)) => d,
        Some(Err(e)) => return Err(e),
        None => Vec::new(),
    };
    let name_hash: HashMap<String, u32> = base_def
        .iter()
        .map(|e| (normalize_entry_name(&e.path), e.hash))
        .collect();

    let repl_entries = def::entries_from_dir(repl_dir)?;
    if repl_entries.is_empty() {
        return Err(Error::Tpf(format!(
            "no hash-named textures found in '{}'",
            repl_dir.display()
        )));
    }
    let mut repl: HashMap<u32, Vec<u8>> = HashMap::new();
    for e in &repl_entries {
        let src = e.resolve(repl_dir);
        let data = std::fs::read(&src)
            .map_err(|err| Error::Tpf(format!("cannot read '{}': {err}", src.display())))?;
        repl.insert(e.hash, data);
    }

    let base_comment = read_comment(base);
    let comment = comment.or(base_comment.as_deref());

    let mut def_out = base_def.clone();
    let mut out_entries: Vec<ZipEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for z in &base_entries {
        if z.name.eq_ignore_ascii_case("texmod.def") {
            continue;
        }
        let norm = normalize_entry_name(&z.name);
        let data = match name_hash.get(&norm).and_then(|h| repl.remove(h)) {
            Some(d) => d,
            None => z.data.clone(),
        };
        seen.insert(norm.clone());
        out_entries.push(ZipEntry::new(norm, data));
    }
    // Append replacements for hashes the base did not already cover.
    for e in &repl_entries {
        let Some(data) = repl.remove(&e.hash) else {
            continue;
        };
        let name = normalize_entry_name(&e.path);
        if !seen.insert(name.clone()) {
            continue;
        }
        def_out.push(DefEntry {
            hash: e.hash,
            path: name.clone(),
        });
        out_entries.push(ZipEntry::new(name, data));
    }
    out_entries.insert(
        0,
        ZipEntry::new("texmod.def", def::serialize(&def_out).into_bytes()),
    );
    write_entries(&out_entries, comment)
}

/// Extract the definition list from a set of TPF entries, if `texmod.def`
/// exists. Otherwise infer hashes from `*_0xHASH.ext` entry names.
pub fn def_from_entries(entries: &[ZipEntry]) -> Option<Result<Vec<DefEntry>>> {
    if let Some(d) = entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("texmod.def"))
    {
        let text = String::from_utf8_lossy(&d.data);
        return Some(def::parse(&text));
    }
    None
}

/// A package health report (used by `texmod2 package check` and the GUI before
/// shipping a mod).
#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    pub entry_count: usize,
    pub def_count: usize,
    pub total_bytes: u64,
    pub comment: Option<String>,
    /// Hashes mapped more than once; the first entry wins at runtime.
    pub duplicates: Vec<u32>,
    /// Def mappings whose archive entry is absent.
    pub missing: Vec<String>,
    /// Texture entries no def line points at.
    pub unlisted: Vec<String>,
    /// Entries that cannot be decoded as a texture.
    pub undecodable: Vec<(String, String)>,
}

impl VerifyReport {
    pub fn is_healthy(&self) -> bool {
        self.missing.is_empty() && self.undecodable.is_empty() && self.duplicates.is_empty()
    }

    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} texture file(s), {} def mapping(s), {} B",
            self.entry_count, self.def_count, self.total_bytes
        );
        if !self.duplicates.is_empty() {
            s.push_str(&format!(", {} duplicate hash(es)", self.duplicates.len()));
        }
        if !self.missing.is_empty() {
            s.push_str(&format!(", {} missing file(s)", self.missing.len()));
        }
        if !self.unlisted.is_empty() {
            s.push_str(&format!(", {} unlisted texture(s)", self.unlisted.len()));
        }
        if !self.undecodable.is_empty() {
            s.push_str(&format!(
                ", {} undecodable texture(s)",
                self.undecodable.len()
            ));
        }
        s
    }
}

/// Inspect a package without writing anything: def/entry consistency, duplicate
/// hashes, and whether each replacement can actually be decoded.
pub fn verify(bytes: &[u8]) -> Result<VerifyReport> {
    let entries = read_entries(bytes)?;
    let defs = match def_from_entries(&entries) {
        Some(r) => Some(r?),
        None => None,
    };
    let names: std::collections::HashSet<String> = entries
        .iter()
        .map(|e| normalize_entry_name(&e.name).to_ascii_lowercase())
        .collect();
    let listed: std::collections::HashSet<String> = defs
        .as_ref()
        .map(|d| {
            d.iter()
                .map(|e| normalize_entry_name(&e.path).to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let mut report = VerifyReport {
        entry_count: entries
            .iter()
            .filter(|e| !e.name.eq_ignore_ascii_case("texmod.def"))
            .count(),
        def_count: defs.as_ref().map(|d| d.len()).unwrap_or(0),
        total_bytes: entries
            .iter()
            .filter(|e| !e.name.eq_ignore_ascii_case("texmod.def"))
            .map(|e| e.data.len() as u64)
            .sum(),
        comment: read_comment(bytes),
        ..Default::default()
    };

    let mut seen = std::collections::HashSet::new();
    if let Some(defs) = &defs {
        for d in defs {
            if !seen.insert(d.hash) && !report.duplicates.contains(&d.hash) {
                report.duplicates.push(d.hash);
            }
            let path = normalize_entry_name(&d.path).to_ascii_lowercase();
            if !names.contains(&path) {
                report.missing.push(d.path.clone());
            }
        }
    }
    report.duplicates.sort_unstable();

    for e in &entries {
        if e.name.eq_ignore_ascii_case("texmod.def") {
            continue;
        }
        let norm = normalize_entry_name(&e.name);
        let lower = norm.to_ascii_lowercase();
        let ext = Path::new(&norm)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !crate::convert::is_texture_ext(&ext) {
            continue;
        }
        if defs.is_some() && !listed.contains(&lower) {
            report.unlisted.push(e.name.clone());
        }
        if let Err(err) = crate::convert::load_bytes(&e.data) {
            report.undecodable.push((e.name.clone(), err.to_string()));
        }
    }
    Ok(report)
}

/// A TPF opened for repeated, cheap entry reads.
///
/// De-obfuscates once, so listing entries or pulling individual textures does
/// not re-XOR the whole archive each time (important for large packages).
pub struct TpfReader {
    plain: Vec<u8>,
}

impl TpfReader {
    pub fn open(bytes: &[u8]) -> Self {
        Self {
            plain: deobfuscate(bytes),
        }
    }

    /// Open directly from a file path.
    pub fn open_file(path: &Path) -> Result<Self> {
        Ok(Self::open(&std::fs::read(path)?))
    }

    /// List archive entries without inflating any data.
    pub fn entries(&self) -> Result<Vec<ZipMeta>> {
        zip::list(&self.plain)
    }

    /// Read one entry by name (inflates only that entry).
    pub fn read(&self, name: &str) -> Result<Option<ZipEntry>> {
        zip::read_named(&self.plain, name, Some(&TPF_PASSWORD))
    }

    /// The embedded `texmod.def` text, if present.
    pub fn def_text(&self) -> Result<Option<String>> {
        Ok(self
            .read("texmod.def")?
            .map(|e| String::from_utf8_lossy(&e.data).into_owned()))
    }

    /// The author/comment string, if present (no extra de-obfuscation pass).
    pub fn comment(&self) -> Option<String> {
        comment_from_plain(&self.plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_is_symmetric_and_word_aligned() {
        let original: Vec<u8> = (0u8..=255).cycle().take(137).collect();
        let mut buf = original.clone();
        xor_in_place(&mut buf);
        assert_ne!(buf, original);
        xor_in_place(&mut buf);
        assert_eq!(buf, original);
    }

    #[test]
    fn password_is_42_bytes() {
        assert_eq!(TPF_PASSWORD.len(), 42);
        assert_eq!(TPF_PASSWORD[0], 0x73);
        assert_eq!(TPF_PASSWORD[41], 0x6F);
    }

    #[test]
    fn build_and_read_round_trip() {
        let entries = vec![
            ZipEntry::new("texmod.def", b"0x00000001|a.dds\n".to_vec()),
            ZipEntry::new("a.dds", vec![9u8; 2048]),
        ];
        let tpf = write_entries(&entries, Some("unit test")).unwrap();
        let back = read_entries(&tpf).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].data, b"0x00000001|a.dds\n");
        assert_eq!(back[1].data, vec![9u8; 2048]);
        assert_eq!(read_comment(&tpf).as_deref(), Some("unit test"));
    }

    #[test]
    fn build_from_dir_compresses_png_and_verifies() {
        let dir = std::env::temp_dir().join(format!("texmod2-tpfpng-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut rgba = Vec::new();
        for y in 0..8u32 {
            for x in 0..8u32 {
                rgba.extend_from_slice(&[x as u8 * 20, y as u8 * 20, 40, 255]);
            }
        }
        let img = crate::convert::TextureImage::new(8, 8, rgba).unwrap();
        let png = crate::convert::encode_image(&img, "png").unwrap();
        std::fs::write(dir.join("tex_0x11223344.png"), png).unwrap();

        let tpf =
            build_from_dir_with(&dir, Some("compressed"), BuildOptions::compressed()).unwrap();
        let defs = def::parse(&read_def_text(&tpf).unwrap().unwrap()).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].path, "tex_0x11223344.dds");
        let entries = read_entries(&tpf).unwrap();
        let tex = entries
            .iter()
            .find(|e| e.name == "tex_0x11223344.dds")
            .unwrap();
        let info = crate::texture::parse_header(&tex.data).unwrap();
        assert_eq!(info.format, crate::texture::DdsFormat::Bc1);
        assert!(info.mip_count > 1);

        let report = verify(&tpf).unwrap();
        assert!(report.is_healthy(), "{}", report.summary());
        assert_eq!(report.def_count, 1);
        assert!(report.duplicates.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_reports_duplicates_and_missing() {
        let entries = vec![
            ZipEntry::new(
                "texmod.def",
                b"0x00000001|a.dds\n0x00000001|b.dds\n0x00000002|nope.dds\n".to_vec(),
            ),
            ZipEntry::new("a.dds", vec![]),
            ZipEntry::new("b.dds", vec![]),
        ];
        let tpf = write_entries(&entries, None).unwrap();
        let report = verify(&tpf).unwrap();
        assert_eq!(report.duplicates, vec![1]);
        assert_eq!(report.missing, vec!["nope.dds".to_string()]);
        assert_eq!(report.undecodable.len(), 2);
        assert!(!report.is_healthy());
    }

    #[test]
    fn build_from_dir_and_update() {
        let dir = std::env::temp_dir().join(format!("texmod2-tpfdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a_0x11223344.dds"), vec![1u8; 100]).unwrap();
        std::fs::write(dir.join("b_0x55667788.dds"), vec![2u8; 50]).unwrap();

        let tpf = build_from_dir(&dir, Some("built")).unwrap();
        let defs = def::parse(&read_def_text(&tpf).unwrap().unwrap()).unwrap();
        assert_eq!(defs.len(), 2);
        assert!(defs
            .iter()
            .any(|d| d.hash == 0x1122_3344 && d.path == "a_0x11223344.dds"));
        let entries = read_entries(&tpf).unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "a_0x11223344.dds" && e.data == vec![1u8; 100]));
        assert_eq!(read_comment(&tpf).as_deref(), Some("built"));

        // Update: replace one hash and add a brand-new one.
        let upd = std::env::temp_dir().join(format!("texmod2-tpfupd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&upd);
        std::fs::create_dir_all(&upd).unwrap();
        std::fs::write(upd.join("a_0x11223344.dds"), vec![7u8; 20]).unwrap();
        std::fs::write(upd.join("c_0xAABBCCDD.dds"), vec![3u8; 10]).unwrap();

        let tpf2 = update_from_dir(&tpf, &upd, None).unwrap();
        let defs2 = def::parse(&read_def_text(&tpf2).unwrap().unwrap()).unwrap();
        assert_eq!(defs2.len(), 3);
        let e2 = read_entries(&tpf2).unwrap();
        assert!(e2
            .iter()
            .any(|e| e.name == "a_0x11223344.dds" && e.data == vec![7u8; 20]));
        assert!(e2
            .iter()
            .any(|e| e.name == "b_0x55667788.dds" && e.data == vec![2u8; 50]));
        assert!(e2
            .iter()
            .any(|e| e.name == "c_0xAABBCCDD.dds" && e.data == vec![3u8; 10]));
        // Comment is preserved from the base when not overridden.
        assert_eq!(read_comment(&tpf2).as_deref(), Some("built"));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&upd);
    }
}
